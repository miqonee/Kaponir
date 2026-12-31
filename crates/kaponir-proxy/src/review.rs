//! Model review and decisions for saved findings.
mod actions;
mod automatic;
mod compact;
use crate::rule_policy::{active_rules, coverage, random_id, supported_kinds};
mod index;
mod inference;
mod jobs;
mod listing;
pub(crate) mod paths;
mod projection;
mod read_page;
pub(crate) mod remember;

pub(crate) use actions::journal_error;
pub(crate) use automatic::{apply_session_mask, review_question};
pub(crate) use index::Cache;
pub(crate) use listing::{Filters, Selection};

use crate::{
    Shared, learning,
    server::{ApiError, authorized, error, internal},
    traffic::now_ms,
};
use actions::apply_effect;
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use coverage::ActiveRules;
use futures_util::{StreamExt, stream};
use inference::{run, run_packets};
use jobs::{Target, full_job, learning_job_source, model_id, store_queued_job};
use kaponir_core::Scope;
use listing::{
    SavedSelection, display_group_key, finding_domain, finding_group_key, saved_selection,
    selection_record,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

type ResultJson = Result<Json<Value>, ApiError>;
fn bad(code: &str) -> ApiError {
    error(StatusCode::BAD_REQUEST, code)
}

fn finding_excerpt(item: &Value) -> Value {
    json!({"value":item["value"], "context":item["context"], "context_span":item["context_span"]})
}

// Only the rule address and actions belong in an error response. Do not copy
// the original, surrounding text, pattern, path prefix or domain here.
fn action_conflict_details(active: &Value, requested: &str) -> Value {
    json!({
        "requested_action":requested,
        "active_rule":{
            "action":active["action"],
            "scope":active["scope"],
            "id":active["id"],
            "index":active["index"],
        }
    })
}

fn unmatched_rule_error(item: &Value) -> ApiError {
    bad("rule_misses_occurrence").with_details(json!({
        "rule":item["unmatched_rule"], "finding":finding_excerpt(item)
    }))
}

fn read(st: &Shared, id: &str) -> anyhow::Result<Option<Value>> {
    st.with_vault(|_, v| {
        v.app_record(id)?
            .map(|b| Ok(serde_json::from_slice(&b)?))
            .transpose()
    })
}
fn write(st: &Shared, id: &str, kind: &str, value: &Value) -> anyhow::Result<()> {
    st.with_vault(|_, v| {
        v.put_app_record(id, kind, &serde_json::to_vec(value)?)?;
        Ok(())
    })
}
fn fingerprint(item: &Value) -> String {
    fingerprint_fields(item, &item["context"], &item["protected"])
}

fn fingerprint_fields(fields: &Value, context: &Value, protected: &Value) -> String {
    blake3::hash(
        serde_json::to_string(&json!([
            fields["value"],
            fields["kind"],
            context,
            protected
        ]))
        .unwrap()
        .as_bytes(),
    )
    .to_hex()
    .to_string()
}

fn recommendation_revision(rec: &Value) -> Option<u64> {
    rec["valid_revision"]
        .as_u64()
        .or_else(|| rec["revision"].as_u64())
}

/// Keep saved decisions from a partially completed job actionable across an explicit queue change.
/// The inference revision, model and immutable packet remain available for the job history.
pub(crate) fn retain_completed(
    v: &kaponir_vault::SqliteVault,
    job: &Value,
    revision: u64,
) -> anyhow::Result<()> {
    if job["processed"].as_u64().unwrap_or(0) == 0 {
        return Ok(());
    }
    let id = job["id"].as_str().unwrap_or_default();
    for (_, bytes) in v.app_records(&format!("review-results:{id}"), i64::MAX as usize)? {
        let packet: HashMap<String, Value> = serde_json::from_slice(&bytes)?;
        for key in packet.keys() {
            let record_id = format!("review-rec:{key}");
            if let Some(data) = v.app_record(&record_id)? {
                let mut record: Value = serde_json::from_slice(&data)?;
                if record["job_id"] == id
                    && recommendation_revision(&record) == job["revision"].as_u64()
                {
                    record["valid_revision"] = json!(revision);
                    v.put_app_record(
                        &record_id,
                        "review-recommendation",
                        &serde_json::to_vec(&record)?,
                    )?;
                }
            }
        }
    }
    Ok(())
}

// The persisted record and its recommendation determine the risk of a repeat.
// Neither the current display state nor retrospective coverage is evidence of delivery.
struct ProposalSource<'a> {
    fields: &'a Value,
    learning: bool,
    key: &'a Value,
    fingerprint: String,
    prefix: Option<&'a str>,
}

impl<'a> ProposalSource<'a> {
    fn from_item(item: &'a Value) -> Self {
        Self {
            fields: item,
            learning: item["origin"] == "learning",
            key: &item["key"],
            fingerprint: fingerprint(item),
            prefix: paths::account_directory(item),
        }
    }

    // A detected value or a type prediction alone does not imply a masking decision.
    fn proposal(&self, rec: &Value) -> Option<Value> {
        let item = self.fields;
        if item["validation_reason"] == "git_id_corrected" {
            return None;
        }
        let mut proposal = if !rec.is_null() {
            if rec["state"] != "succeeded" {
                return None;
            }
            json!({"source":"review","job":rec["job_id"],"action":rec["action"],"kind":rec["kind"],"scope":rec["scope"],
               "model":rec["model"],"reason":rec["reason"],"confidence":rec["confidence"],"verdict_only":rec["verdict_only"]})
        } else {
            let scenario = &item["scenario_result"];
            if !self.learning || item["categorization_state"] == "failed" {
                return None;
            }
            let action = if !scenario.is_null() {
                scenario["verdict"].as_str()?
            } else if item["categorization_state"] == "succeeded" {
                item["classification_action"].as_str()?
            } else {
                return None;
            };
            json!({"source":"categorization","job":item["job_id"],"action":action,"kind":item["kind"],"scope":item["scope"],
               "model":item["classifier"],"reason":scenario["reason"],"confidence":item["classification_confidence"],
               "verdict_only":!scenario.is_null() && scenario["kind"].is_null()})
        };
        if !matches!(proposal["action"].as_str(), Some("mask" | "keep")) {
            return None;
        }
        let signature = json!([self.key, self.fingerprint, proposal]);
        proposal["id"] = json!(
            blake3::hash(signature.to_string().as_bytes())
                .to_hex()
                .to_string()
        );
        Some(proposal)
    }

    fn resolve(
        &self,
        revision: u64,
        mut rec: Option<Value>,
        declined: Option<Value>,
    ) -> (Option<Value>, Option<Value>) {
        if let Some(record) = rec.as_mut()
            && (recommendation_revision(record) != Some(revision)
                || record["fingerprint"] != self.fingerprint)
        {
            record["state"] = json!("stale");
        }
        let mut proposal = self.proposal(rec.as_ref().unwrap_or(&Value::Null));
        if let Some(proposal) = proposal.as_mut() {
            let previously_declined = declined.as_ref() == Some(&proposal["id"]);
            if proposal["action"] == "mask"
                && proposal["kind"] == "PATH"
                && let Some(prefix) = self.prefix
            {
                // A tab showing the old whole-path action must refresh before it can accept.
                let target = json!([proposal["id"], prefix]);
                proposal["id"] = json!(
                    blake3::hash(target.to_string().as_bytes())
                        .to_hex()
                        .to_string()
                );
            }
            proposal["declined"] =
                json!(previously_declined || declined.as_ref() == Some(&proposal["id"]));
        }
        (rec, proposal)
    }
}

#[cfg(test)]
fn model_proposal(item: &Value) -> Option<Value> {
    ProposalSource::from_item(item).proposal(&item["recommendation"])
}

pub(crate) fn pending_count(
    st: &Shared,
    rules: &std::sync::Arc<ActiveRules>,
) -> anyhow::Result<usize> {
    Ok(index::catalog(st, rules, index::View::Count)?.pending)
}

pub(crate) fn learning_pending(
    st: &Shared,
    rules: &std::sync::Arc<ActiveRules>,
) -> anyhow::Result<usize> {
    Ok(index::catalog(st, rules, index::View::LearningCount)?.pending)
}

pub(crate) fn detector_item(row: &kaponir_vault::JournalRow) -> anyhow::Result<Value> {
    let mut item = serde_json::to_value(row)?;
    item["key"] = json!(format!("detector:{}", row.id));
    item["origin"] = json!("detector");
    item["journal_count"] = json!(row.count);
    item["id"] = json!(row.id.to_string());
    item["state"] = json!(row.status);
    item["updated"] = json!(row.last_seen.saturating_mul(1000));
    item["protected"] = json!(row.category == "credential");
    Ok(item)
}

fn learning_source(entry: &Value) -> (bool, Option<u64>) {
    let job_id = entry["job_id"].as_str().unwrap_or_default();
    let session = job_id.starts_with("learning:job:question:")
        || job_id.starts_with("learning:job:turn:")
        || job_id.starts_with("learning:job:session:")
        || (job_id.starts_with("document/")
            && entry["source"]
                .as_str()
                .unwrap_or_default()
                .starts_with("session-"));
    let event = job_id
        .strip_prefix("learning:job:turn:")
        .and_then(|s| s.parse::<u64>().ok());
    (session, event.or_else(|| entry["event_id"].as_u64()))
}

pub(crate) fn learning_item(mut entry: Value) -> Value {
    entry["key"] = json!(format!(
        "learning:{}",
        entry["id"].as_str().unwrap_or_default()
    ));
    entry["origin"] = json!("learning");
    let (session, event) = learning_source(&entry);
    if let Some(event) = event {
        entry["event_id"] = json!(event);
    }
    entry["source_type"] = json!(if session { "session" } else { "document" });
    entry["context"] = entry["quote"].clone();
    entry["protected"] = json!(entry["kind"] == "SECRET");
    entry
}

fn attach_proposal(
    item: &mut Value,
    revision: u64,
    recommendation: Option<Value>,
    declined: Option<Value>,
) {
    if !item["structure"].is_null() || item["validation_reason"] == "email_component" {
        return;
    }
    if let Some(domain) = finding_domain(item) {
        item["domain_target"] = json!(domain.to_ascii_lowercase());
    }
    let (rec, proposal) =
        ProposalSource::from_item(item).resolve(revision, recommendation, declined);
    if let Some(rec) = rec {
        item["recommendation"] = rec;
    }
    if let Some(proposal) = proposal {
        item["proposal"] = proposal;
    }
    if needs_decision(item)
        && item["unmatched_rule"].is_null()
        && let Some(prefix) = paths::account_directory(item)
    {
        item["account_directory"] = json!(prefix);
    }
}

pub(crate) fn needs_decision(item: &Value) -> bool {
    matches!(item["state"].as_str(), Some("open" | "pending"))
}

/// Link a session mask to the detector journal only if its source is
/// unambiguous. Silence, partial results and repeated values never imply "keep".
pub(crate) fn session_recommendations(
    v: &kaponir_vault::SqliteVault,
    ids: &BTreeSet<i64>,
    events: &crate::harness::Events,
    masks: &[crate::harness::Hit],
    job_id: &str,
    model: &str,
    revision: u64,
) -> anyhow::Result<()> {
    if ids.is_empty() || masks.is_empty() {
        return Ok(());
    }
    let mut candidates = HashMap::new();
    for h in masks {
        let text = h.text(events)?;
        candidates
            .entry(text)
            .and_modify(|slot| *slot = None)
            .or_insert(Some(h));
    }
    let rows = v.journal_rows_by_id(&ids.iter().copied().collect::<Vec<_>>())?;
    for row in rows {
        if row.count != 1 || row.status != "open" || row.category == "credential" {
            continue;
        }
        let Some(Some(hit)) = candidates.get(row.value.as_str()) else {
            continue;
        };
        let Some([a, b]) = row.context_span else {
            continue;
        };
        let text = &events[hit.e - 1].1;
        let Some(offset) = hit.a.checked_sub(a) else {
            continue;
        };
        if row.context.get(a..b) != Some(row.value.as_str())
            || text.get(offset..offset + row.context.len()) != Some(row.context.as_str())
        {
            continue;
        }
        let item = detector_item(&row)?;
        let key = format!("review-rec:detector:{}", row.id);
        if v.app_record(&key)?.is_some() {
            continue;
        }
        let rec = json!({"job_id":job_id,"revision":revision,"fingerprint":fingerprint(&item),
            "model":model,"created":now_ms(),"harness":"126.3","kind":hit.k,
            "state":"succeeded","action":"mask","reason":"scenario_mask","verdict_only":true});
        v.put_app_record(&key, "review-recommendation", &serde_json::to_vec(&rec)?)?;
    }
    Ok(())
}

fn raw_finding(
    v: &kaponir_vault::SqliteVault,
    origin: &str,
    id: &str,
) -> anyhow::Result<Option<Value>> {
    match origin {
        "detector" => match id.parse::<i64>() {
            Ok(row) => v.journal_row(row)?.as_ref().map(detector_item).transpose(),
            Err(_) => Ok(None),
        },
        "learning" if id.starts_with("learning:entry:") => v
            .app_record(id)?
            .map(|bytes| Ok(learning_item(serde_json::from_slice(&bytes)?)))
            .transpose(),
        _ => Ok(None),
    }
}

fn excerpt_signature(item: &Value) -> String {
    blake3::hash(
        json!([
            item["key"],
            item["context"],
            item["context_span"],
            item["value"],
            item["kind"]
        ])
        .to_string()
        .as_bytes(),
    )
    .to_hex()
    .to_string()
}

/// Only a tracked pending item needs extra read-time evidence. Keep the
/// optimized sparse listing path for every ordinary row without a receipt.
pub(crate) fn project_for_listing(
    v: &kaponir_vault::SqliteVault,
    item: &mut Value,
    rules: &ActiveRules,
    revision: u64,
) -> anyhow::Result<()> {
    project_listing_batch(v, std::slice::from_mut(item), rules, revision)
}

pub(crate) fn project_listing_batch(
    v: &kaponir_vault::SqliteVault,
    rows: &mut [Value],
    rules: &ActiveRules,
    revision: u64,
) -> anyhow::Result<()> {
    let tracked: HashSet<_> = rows
        .iter()
        .filter(|row| remember::observes_finding(row))
        .filter_map(|row| row["key"].as_str())
        .collect();
    let load = |kind: &str, prefix: &str| -> anyhow::Result<HashMap<String, Value>> {
        if tracked.is_empty() {
            return Ok(HashMap::new());
        }
        let data = if tracked.len() > 32 && v.app_record_count(kind)? <= tracked.len() {
            v.app_records_matching(kind, |id| {
                id.strip_prefix(prefix)
                    .is_some_and(|key| tracked.contains(key))
            })?
        } else {
            let mut data = Vec::new();
            for key in &tracked {
                let id = format!("{prefix}{key}");
                if let Some(bytes) = v.app_record(&id)? {
                    data.push((id, bytes));
                }
            }
            data
        };
        data.into_iter()
            .map(|(id, bytes)| Ok((id, serde_json::from_slice(&bytes)?)))
            .collect()
    };
    let mut recs = load("review-recommendation", "review-rec:")?;
    let mut declined = load("review-declined", "review-declined:")?;
    for item in rows {
        let remembered = remember::observes_finding(item);
        rules.project(item);
        if remembered {
            let key = item["key"].as_str().unwrap_or_default().to_owned();
            attach_proposal(
                item,
                revision,
                recs.remove(&format!("review-rec:{key}")),
                declined.remove(&format!("review-declined:{key}")),
            );
            remember::project_finding(v, item)?;
        }
    }
    Ok(())
}

// Automatic policies keep the pre-existing classification. Only manual
// actions opt into the new per-event read projection for that one finding.
fn operator_action_item(st: &Shared, origin: &str, id: &str) -> anyhow::Result<Option<Value>> {
    action_item_with_receipt(st, origin, id, true)
}

fn action_item(st: &Shared, origin: &str, id: &str) -> anyhow::Result<Option<Value>> {
    action_item_with_receipt(st, origin, id, false)
}

fn action_item_with_receipt(
    st: &Shared,
    origin: &str,
    id: &str,
    show_repeat: bool,
) -> anyhow::Result<Option<Value>> {
    let item = st.with_vault(|_, v| raw_finding(v, origin, id))?;
    let Some(mut item) = item else {
        return Ok(None);
    };
    let remembered = show_repeat && remember::observes_finding(&item);
    active_rules(st)?.project(&mut item);
    let key = format!("{origin}:{id}");
    attach_proposal(
        &mut item,
        st.learning.snapshot().revision,
        read(st, &format!("review-rec:{key}"))?,
        read(st, &format!("review-declined:{key}"))?,
    );
    if remembered {
        st.with_vault(|_, v| remember::project_finding(v, &mut item))?;
    }
    Ok(Some(item))
}

pub(crate) fn items(st: &Shared) -> anyhow::Result<Vec<Value>> {
    let mut rows = projection(st, false)?.rows;
    page_details(st, &mut rows)?;
    Ok(rows)
}

/// Don't prune by projected status or LIMIT: open rows may become covered (and return if a rule is edited).
/// Lost rule coverage is reconciled before selection. Include reopened detector rows and
/// learning conflicts with existing rules so grouping reflects the current rules.
fn projection(st: &Shared, candidates_only: bool) -> anyhow::Result<index::Projection> {
    let rules = active_rules(st)?;
    if candidates_only {
        let index::Catalog {
            queue: mut rows,
            links,
            ..
        } = index::catalog(st, &rules, index::View::Queue)?;
        enrich(st, &mut rows, true, &rules)?;
        return Ok(links.fold(rows));
    }
    let (detectors, entries) = st.with_vault(|_, v| {
        let mut entries = Vec::new();
        for state in learning::ENTRY_STATES {
            entries.extend(
                v.app_records_recent(&format!("learning-entry-{state}"), i64::MAX as usize)?,
            );
        }
        Ok((v.journal(None, i64::MAX as usize)?, entries))
    })?;
    let mut all = detectors
        .iter()
        .map(detector_item)
        .collect::<anyhow::Result<Vec<_>>>()?;
    for (_, bytes) in entries {
        all.push(learning_item(serde_json::to_value(
            serde_json::from_slice::<learning::Entry>(&bytes)?,
        )?));
    }
    if !all.is_empty() {
        enrich(st, &mut all, false, &rules)?;
    }
    Ok(index::Links::default().fold(all))
}
fn items_by_keys<'a>(
    st: &Shared,
    keys: impl IntoIterator<Item = &'a str>,
) -> anyhow::Result<HashMap<String, Value>> {
    let keys: HashSet<_> = keys.into_iter().collect();
    if keys.is_empty() {
        return Ok(HashMap::new());
    }
    let ids: Vec<i64> = keys
        .iter()
        .filter_map(|key| key.strip_prefix("detector:")?.parse().ok())
        .collect();
    let mut rows = st.with_vault(|_, v| {
        let mut rows = v
            .journal_rows_by_id(&ids)?
            .iter()
            .map(detector_item)
            .collect::<anyhow::Result<Vec<_>>>()?;
        for key in keys {
            if let Some(id) = key
                .strip_prefix("learning:")
                .filter(|id| id.starts_with("learning:entry:"))
                && let Some(data) = v.app_record(id)?
            {
                let item = learning_item(serde_json::to_value(serde_json::from_slice::<
                    learning::Entry,
                >(&data)?)?);
                if item["key"] == key {
                    rows.push(item);
                }
            }
        }
        Ok(rows)
    })?;
    enrich(st, &mut rows, true, active_rules(st)?.as_ref())?;
    page_details(st, &mut rows)?;
    Ok(rows
        .into_iter()
        .map(|item| (item["key"].as_str().unwrap().to_owned(), item))
        .collect())
}
fn enrich(st: &Shared, all: &mut [Value], subset: bool, rules: &ActiveRules) -> anyhow::Result<()> {
    if all.is_empty() {
        return Ok(());
    }
    let mut events = HashMap::new();
    for event in st.traffic.summary_snapshot().events {
        for id in event.usage.review_ids {
            events
                .entry(id)
                .or_insert((event.id, event.session_id.clone()));
        }
    }
    for item in &mut *all {
        if item["origin"] == "detector"
            && let Some((event, session)) = item["id"]
                .as_str()
                .and_then(|id| id.parse::<i64>().ok())
                .and_then(|id| events.get(&id))
        {
            item["event_id"] = json!(event);
            item["session"] = json!(session);
            item["source_type"] = json!("session");
        }
    }
    let revision = st.learning.snapshot().revision;
    let (mut recommendations, mut decisions, mut declined, mut deferred) =
        st.with_vault(|_, v| {
            let wanted = std::cell::OnceCell::new();
            let records = |kind: &str, prefix: &str| -> anyhow::Result<HashMap<String, Value>> {
                let matching = if subset {
                    let n = v.app_record_count(kind)?;
                    if n == 0 {
                        return Ok(HashMap::new());
                    }
                    if n > all.len() {
                        let mut rows = HashMap::new();
                        for row in &*all {
                            let id = format!("{prefix}:{}", row["key"].as_str().unwrap());
                            if let Some(bytes) = v.app_record(&id)? {
                                rows.insert(id, serde_json::from_slice(&bytes)?);
                            }
                        }
                        return Ok(rows);
                    }
                    // A sparse set of old decisions need not overlap this queue at all.
                    // Match metadata before decrypting, reusing the same keys for all kinds.
                    let keys = wanted.get_or_init(|| {
                        all.iter()
                            .filter_map(|row| row["key"].as_str())
                            .collect::<HashSet<_>>()
                    });
                    v.app_records_matching(kind, |id| {
                        id.strip_prefix(prefix)
                            .and_then(|s| s.strip_prefix(':'))
                            .is_some_and(|key| keys.contains(key))
                    })?
                } else {
                    v.app_records(kind, i64::MAX as usize)?
                };
                matching
                    .into_iter()
                    .map(|(id, bytes)| Ok((id, serde_json::from_slice(&bytes)?)))
                    .collect()
            };
            Ok((
                records("review-recommendation", "review-rec")?,
                records("review-decision", "review-decision")?,
                records("review-declined", "review-declined")?,
                records("review-deferred", "review-deferred")?,
            ))
        })?;
    let mut tracked = Vec::new();
    for item in &mut *all {
        let remembered = remember::observes_finding(item);
        rules.project(item);
        let key = item["key"].as_str().unwrap().to_owned();
        attach_proposal(
            item,
            revision,
            recommendations.remove(&format!("review-rec:{key}")),
            declined.remove(&format!("review-declined:{key}")),
        );
        if let Some(decision) = decisions.remove(&format!("review-decision:{key}")) {
            item["decision"] = decision;
        }
        if remembered {
            tracked.push(item);
        } else if needs_decision(item)
            && let Some(record) = deferred.remove(&format!("review-deferred:{key}"))
        {
            item["deferred_at"] = record["created"].clone();
        }
    }
    if !tracked.is_empty() {
        st.with_vault(|_, v| {
            for row in &mut tracked {
                remember::project_finding(v, row)?;
                if needs_decision(row)
                    && let Some(record) = deferred
                        .remove(&format!("review-deferred:{}", row["key"].as_str().unwrap()))
                {
                    row["deferred_at"] = record["created"].clone();
                }
            }
            Ok(())
        })?;
    }
    Ok(())
}

fn page_details(st: &Shared, rows: &mut [Value]) -> anyhow::Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    st.with_vault(|_, v| {
        let enabled = crate::dataset::enabled(v)?;
        for item in rows {
            if let Some(object) = item.as_object_mut() {
                object.remove("review_ingress");
                object.remove("review_evidence");
            }
            // Display-only path groups already carry the original representative signature.
            if item["path_group"].is_object() || item["folder_group"].is_object() {
                continue;
            }
            item["excerpt_id"] = json!(excerpt_signature(item));
            if enabled {
                let id = crate::dataset::finding_id(item);
                let example = v
                    .app_record(&id)?
                    .map(|bytes| serde_json::from_slice::<Value>(&bytes))
                    .transpose()?;
                item["in_dataset"] = json!(example.is_some());
                if let Some(row) = example {
                    item["dataset_id"] = json!(id);
                    item["dataset_status"] = row["status"].clone();
                }
            }
        }
        Ok(())
    })
}
pub(crate) fn routes() -> Router<Shared> {
    Router::new()
        .merge(listing::routes())
        .merge(actions::routes())
        .route("/api/v1/ui/review/path-prefix", post(paths::apply))
        .merge(jobs::routes())
        .route("/api/v1/ui/review/from-event", post(from_event))
        .route("/api/v1/ui/review/remembered", get(remember::list))
        .route(
            "/api/v1/ui/review/remembered/{id}/forget",
            post(remember::forget),
        )
        .route(
            "/api/v1/ui/review/{origin}/{id}/resolve-conflict",
            post(remember::resolve),
        )
}

#[derive(Deserialize)]
struct FromEvent {
    event_id: u64,
    indexes: Vec<usize>,
}
async fn from_event(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<FromEvent>,
) -> ResultJson {
    use kaponir_core::Vault;
    authorized(&st, &headers, true)?;
    if st.control.is_none() {
        return Err(bad("read_only"));
    }
    if req.indexes.is_empty() || req.indexes.len() > 64 {
        return Err(bad("select_up_to_64"));
    }
    let event = st
        .traffic
        .event_by_id(req.event_id)
        .or_else(|| {
            st.with_vault(|_, v| {
                Ok(v.load_traffic_events(200)?
                    .into_iter()
                    .filter_map(|raw| serde_json::from_slice::<crate::traffic::Event>(&raw).ok())
                    .find(|event| event.id == req.event_id))
            })
            .ok()
            .flatten()
        })
        .ok_or_else(|| bad("event_not_found"))?;
    let mut selected = Vec::new();
    for index in req.indexes {
        let item = event
            .usage
            .masked_items
            .get(index)
            .ok_or_else(|| bad("entry_not_found"))?;
        if item.protected {
            return Err(bad("protected_credential"));
        }
        if item.from_cache || !matches!(item.origin, Some(kaponir_core::Origin::Builtin)) {
            return Err(bad("existing_rule"));
        }
        let source = event
            .inspector
            .as_ref()
            .map(|i| i.original_request.as_str())
            .unwrap_or_default();
        let mut context = if let Some(reference) = event
            .usage
            .review_items
            .iter()
            .find(|r| r.entry.value == item.original)
        {
            reference.entry.context.clone()
        } else if let Some(position) = source.find(&item.original) {
            let lo = kaponir_core::engine::floor_boundary(source, position.saturating_sub(100));
            let hi = kaponir_core::engine::ceil_boundary(
                source,
                (position + item.original.len() + 100).min(source.len()),
            );
            source[lo..hi].to_string()
        } else {
            String::new()
        };
        for other in &event.usage.masked_items {
            if other.original != item.original && !other.original.is_empty() {
                context = context.replace(&other.original, "[REDACTED]");
            }
        }
        let context = redacted_context(&st, &context, &item.original);
        let mut matches = context.match_indices(&item.original);
        let context_span = matches.next().and_then(|(at, value)| {
            (matches.next().is_none() && !value.is_empty()).then_some([at, at + value.len()])
        });
        selected.push(kaponir_core::journal::JournalEntry {
            kind: item.kind.clone(),
            category: serde_json::from_value(json!(item.category))
                .map_err(|_| bad("invalid_kind"))?,
            recognizer: item.recognizer.clone().unwrap_or_default(),
            value: item.original.clone(),
            shape: kaponir_core::journal::shape(&item.original),
            context,
            context_span,
            probability: item.probability.unwrap_or(0.5),
            applied: kaponir_core::score::Verdict::Mask,
            evidence: item.evidence.clone(),
        });
    }
    let keys = st
        .with_vault(|_, v| {
            let mut keys = Vec::new();
            for entry in selected {
                v.record(&entry)?;
                if let Some(id) = v.journal_id(&entry.kind, &entry.value)? {
                    let status = v.journal_states_by_id(&[id])?.get(&id).cloned();
                    if status.as_deref() == Some("dismissed") {
                        v.set_journal_status(id, "open")?;
                    }
                    keys.push(format!("detector:{id}"));
                }
            }
            Ok(keys)
        })
        .map_err(internal)?;
    Ok(Json(json!({"keys":keys})))
}

fn decorate_event(event: &mut Value, states: &std::collections::HashMap<i64, String>) {
    let usage = &event["usage"];
    let mut reasons = Vec::new();
    for (field, code) in [
        ("unknown", "unknown_restore_token"),
        ("denied", "restore_access_denied"),
    ] {
        if let Some(count) = usage[field].as_u64().filter(|n| *n > 0) {
            reasons.push(json!({"code":code,"count":count,"state":"open","keys":[]}));
        }
    }
    let ids = usage["review_ids"].as_array().cloned().unwrap_or_default();
    if usage["uncertain"].as_u64().unwrap_or(0) > 0 {
        if ids.is_empty() {
            reasons.push(json!({"code":"legacy_uncertain","count":usage["uncertain"],"state":"unlinked","keys":[]}));
        } else {
            for state in ["open", "resolved", "unlinked"] {
                let keys: Vec<_> = ids
                    .iter()
                    .filter_map(Value::as_i64)
                    .filter(|id| {
                        let actual = match states.get(id) {
                            Some(status) if status == "open" => "open",
                            Some(_) => "resolved",
                            None => "unlinked",
                        };
                        actual == state
                    })
                    .map(|id| format!("detector:{id}"))
                    .collect();
                if !keys.is_empty() {
                    reasons.push(json!({"code":"detector_uncertain","count":keys.len(),"state":state,"keys":keys}));
                }
            }
        }
    }
    event["review_reasons"] = json!(reasons);
}
pub(crate) fn traffic_summary(st: &Shared) -> Value {
    let traffic = st.traffic.summary_snapshot();
    let sessions: Vec<_> = traffic
        .events
        .iter()
        .chain(&traffic.active)
        .filter_map(|e| e.session_id.as_deref())
        .collect();
    let titles = st
        .with_vault(|_, v| Ok(v.session_titles(&sessions)?))
        .unwrap_or_default();
    let relations =
        crate::opencode::session_relations(traffic.events.iter().chain(&traffic.active));
    let ids: BTreeSet<_> = traffic
        .events
        .iter()
        .chain(&traffic.active)
        .flat_map(|event| event.usage.review_ids.iter().copied())
        .collect();
    let ids: Vec<_> = ids.into_iter().collect();
    let mut snapshot = json!(traffic);
    snapshot["session_titles"] = json!(titles);
    snapshot["session_relations"] = json!(relations);
    let states = st
        .with_vault(|_, v| Ok(v.journal_states_by_id(&ids)?))
        .unwrap_or_default();
    for field in ["events", "active"] {
        if let Some(events) = snapshot[field].as_array_mut() {
            for event in events {
                decorate_event(event, &states);
            }
        }
    }
    snapshot
}
pub(crate) fn event_detail(st: &Shared, mut event: crate::traffic::Event) -> Value {
    event.review_memory.clear();
    event.mark_legacy_images();
    if let Some(hit) = &mut event.stop_phrase {
        crate::stop_phrases::fill_legacy_name(st, hit);
    }
    let background = event
        .inspector
        .as_ref()
        .and_then(|insp| insp.question_background());
    let ids = &event.usage.review_ids;
    let mut value = json!(event);
    if let Some(background) = background {
        value["question_background"] = json!(background);
    }
    let states = st
        .with_vault(|_, v| Ok(v.journal_states_by_id(ids)?))
        .unwrap_or_default();
    decorate_event(&mut value, &states);
    value
}
fn cleanup(st: &Shared) {
    let _ = st.with_vault(|_, v| {
        for kind in [
            "review-job-succeeded",
            "review-job-failed",
            "review-job-cancelled",
            "review-recommendation",
            "review-selection",
            "review-deferred",
            // Collection receipts retain their existing TTL while collection is disabled.
            "dataset-collection",
        ] {
            for (id, bytes) in v.app_records(kind, 4000)? {
                let record: Value = serde_json::from_slice(&bytes)?;
                if now_ms().saturating_sub(record["created"].as_u64().unwrap_or(0))
                    > 30 * 24 * 60 * 60 * 1000
                {
                    if let Some(job) = id.strip_prefix("review-job:") {
                        for packet in v.app_record_ids(&format!("review-results:{job}"))? {
                            v.delete_app_record(&packet)?;
                        }
                        v.delete_app_record(&format!("review-targets:{job}"))?;
                    }
                    v.delete_app_record(&id)?;
                }
            }
        }
        Ok(())
    });
}
pub(crate) fn start(st: &Shared) {
    let _ = st.with_vault(|_, v| {
        v.transaction(|| {
            if v.private_setting("workspace:discovery-migrated")?.is_none() {
                learning::retain_findings(v, &crate::discovery::load(v)?.report(), false)?;
                v.set_private_setting("workspace:discovery-migrated", b"1")?;
            }
            Ok(())
        })
    });
    cleanup(st);
    // A restart must not silently send old work to another connection.
    let _ = st.with_vault(|_, v| {
        for state in ["queued", "running"] {
            for (id, bytes) in v.app_records(&format!("review-job-{state}"), i64::MAX as usize)? {
                let mut job: Value = serde_json::from_slice(&bytes)?;
                job["state"] = json!("failed");
                job["error"] = json!("interrupted_review");
                job["active"] = json!(0);
                job["updated"] = json!(now_ms());
                v.put_app_record(&id, "review-job-failed", &serde_json::to_vec(&job)?)?;
            }
        }
        Ok(())
    });
    let state = st.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
            cleanup(&state);
        }
    });
    automatic::start(st);
}

pub(crate) fn redacted_context(st: &Shared, context: &str, value: &str) -> String {
    let mut ranges: Vec<_> = st
        .engine()
        .analyze(&kaponir_core::Input::text(context))
        .into_iter()
        .filter(|c| c.category == kaponir_core::Category::Credential && c.surface(context) != value)
        .map(|c| (c.start, c.end))
        .collect();
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (start, end) in ranges {
        if let Some(last) = merged.last_mut()
            && start <= last.1
        {
            last.1 = last.1.max(end);
        } else {
            merged.push((start, end));
        }
    }
    let mut result = context.to_string();
    for (a, b) in merged.into_iter().rev() {
        result.replace_range(a..b, "[SECRET]");
    }
    result
}
#[cfg(test)]
mod proposal_tests {
    use super::inference::{git_revision_in_url, needs_type_check};
    use super::listing::group_values;
    use super::*;

    #[test]
    fn action_conflict_reports_the_rule_address_but_not_the_original() {
        let rule = json!({"id":"example","scope":"team","index":4,"action":"keep",
            "value":"private text","domain":"private.example","path_prefix":"private/path",
            "context":"private excerpt"});
        assert_eq!(
            action_conflict_details(&rule, "mask"),
            json!({"requested_action":"mask",
                   "active_rule":{"id":"example","scope":"team","index":4,"action":"keep"}})
        );
    }

    #[test]
    fn a_git_revision_requires_an_exact_file_url_before_redacted_review() {
        let digest = "a7acf7442f68a01bff5fbbb028ad357ac88dfb49";
        let value = format!("py?ref={digest}");
        let url = format!("https://code.example/repo/read.py?ref={digest}");
        assert_eq!(git_revision_in_url(&value, &url, None), Some(digest));
        assert_eq!(git_revision_in_url(&value, &value, None), None);
        assert_eq!(git_revision_in_url(&value, &format!("{url}f"), None), None);
        let two = format!("{url} {url}");
        assert_eq!(git_revision_in_url(&value, &two, None), None);
        let start = two.rfind(&value).unwrap();
        assert_eq!(
            git_revision_in_url(&value, &two, Some([start, start + value.len()])),
            Some(digest)
        );
        assert_eq!(git_revision_in_url(&value, &url, Some([1, 2])), None);
    }

    #[test]
    fn a_saved_path_proposal_gets_a_target_bound_action_and_preserves_old_declines() {
        let mut row = json!({"key":"learning:fixture","origin":"learning","state":"pending","value":"/home/alice/bin/tool",
            "kind":"PATH","scope":"team","categorization_state":"succeeded","classification_action":"mask"});
        let old_id = model_proposal(&row).unwrap()["id"].clone();
        attach_proposal(&mut row, 1, None, Some(old_id.clone()));
        assert_ne!(row["proposal"]["id"], old_id);
        assert_eq!(row["proposal"]["declined"], true);
        assert_eq!(row["account_directory"], "/home/alice/");
        let new_id = row["proposal"]["id"].clone();
        attach_proposal(&mut row, 1, None, Some(new_id.clone()));
        assert_eq!(row["proposal"]["declined"], true);
        assert_eq!(row["proposal"]["id"], new_id);
    }

    #[test]
    fn privacy_only_review_checks_incompatible_inherited_types_with_the_model() {
        let d = json!({"scenario":"D"});
        for (value, kind, recheck) in [
            ("40%", "PERSON", true),
            ("20 рабочих дней", "PERSON", true),
            ("1 317 079,97 ₽", "SVC", true),
            ("INC-2026-047", "ID", false),
            ("40%", "AMOUNT", false),
            ("opaque", "LEGACY_KIND", true),
        ] {
            let row = json!({"value":value,"kind":kind});
            assert_eq!(needs_type_check(&d, Some(&row)), recheck);
            assert!(!needs_type_check(
                &json!({"scenario":"standard"}),
                Some(&row)
            ));
        }
        let row = json!({"value":"project", "kind":"PROJ",
            "recommendation":{"state":"needs_review","reason":"type_format_conflict"}});
        assert!(needs_type_check(
            &json!({"provider":"api","scenario":"D"}),
            Some(&row)
        ));
    }

    #[test]
    fn comparison_folds_only_the_resolved_host_as_the_list_does() {
        let item = |value, host| {
            json!({
                "value":value, "context":host, "context_span":[0,5], "origin":"learning",
                "kind":"DOM", "scope":"team", "key":host
            })
        };
        let a = item("intra", "intra.Example.net/");
        let b = item("intra", "intra.example.net/");
        let other = item("intra", "intra.example.org/");
        let different_value = item("Intra", "Intra.example.net/");
        assert_eq!(display_group_key(&a), display_group_key(&b));
        assert_ne!(display_group_key(&a), display_group_key(&other));
        assert_ne!(display_group_key(&a), display_group_key(&different_value));
        assert_eq!(group_values(vec![a, b, other, different_value]).len(), 3);
    }

    #[test]
    fn grouping_preserves_disagreeing_proposals_and_protected_targets() {
        let item = |key, action, protected| {
            json!({"key":key, "value":"atlas","protected":protected,
            "proposal":{"action":action,"kind":"PROJ","scope":"team","declined":false}})
        };
        let rows = vec![
            item("a", "mask", false),
            item("b", "keep", true),
            item("c", "keep", false),
        ];
        let groups = group_values(rows);
        assert_eq!(groups.len(), 1);
        let group = &groups[0];
        assert_eq!(group["proposal_conflict"], true);
        assert!(group["proposal"].is_null());
        assert_eq!(group["key"], "b");
        let saved = SavedSelection::from_items(&groups);
        assert_eq!(saved.keys, ["b"]);
        assert_eq!(saved.expanded(&HashSet::new()), ["b", "a", "c"]);
        assert!(saved.expanded(&saved.keys.iter().collect()).is_empty());
    }
    #[test]
    fn only_explicit_current_verdicts_become_proposals() {
        let mut item = json!({"key":"learning:example", "origin":"learning", "value":"atlas",
            "kind":"PATH", "scope":"team", "job_id":"first", "classifier":"fixture",
            "categorization_state":"succeeded", "classification_confidence":0.95});
        assert!(model_proposal(&item).is_none());
        item["classification_action"] = json!("mask");
        let first = model_proposal(&item).unwrap();
        assert_eq!(first["action"], "mask");
        assert_eq!(first["source"], "categorization");
        item["scenario_result"] = json!({"verdict":"keep","reason":"public"});
        assert_eq!(model_proposal(&item).unwrap()["action"], "keep");
        item["scenario_result"]["verdict"] = json!("review");
        assert!(model_proposal(&item).is_none());
        item["recommendation"] = json!({"state":"succeeded","action":"mask","job_id":"second","kind":"PATH","scope":"team"});
        let second = model_proposal(&item).unwrap();
        assert_ne!(first["id"], second["id"]);
        assert_eq!(second["id"], model_proposal(&item).unwrap()["id"]);
        for state in ["stale", "needs_review", "failed"] {
            item["recommendation"]["state"] = json!(state);
            assert!(model_proposal(&item).is_none());
        }
    }
}
