//! One matcher and a bounded set of projections per proxy. Membership is read
//! from SQLite each time: external edits, deletions, status-only changes and
//! repeated observations in the same second must all be visible.
use super::*;
use kaponir_vault::SqliteVault;
use std::sync::{Arc, Mutex, Weak};

pub(super) const MAX_ROWS: usize = 32_768;

#[derive(Default)]
pub(crate) struct Cache {
    rules: Mutex<Option<Compiled>>,
    index: Mutex<Index>,
    pub(super) history: Mutex<compact::History>,
    jobs: Mutex<HashMap<String, JobStamp>>,
}

struct Compiled {
    revisions: Vec<(Scope, String)>,
    rules: Arc<ActiveRules>,
}

#[derive(Default)]
struct Index {
    rules: Weak<ActiveRules>,
    rows: HashMap<String, Row>,
}

#[derive(Clone, Copy)]
struct Row {
    version: [u8; 12],
    updated: u64,
    // pending_id may itself be the sensitive value. Keep only a digest.
    pending: Option<blake3::Hash>,
}

fn pending_key(value: &Value) -> Option<blake3::Hash> {
    needs_decision(value).then(|| {
        let id = paths::pending_id(
            value["kind"].as_str().unwrap_or_default(),
            paths::scope(value),
            value["value"].as_str().unwrap_or_default(),
        );
        blake3::hash(id.as_bytes())
    })
}

impl Cache {
    pub(crate) fn rules(
        &self,
        sets: Vec<crate::RuleSet>,
        codec: &kaponir_core::TokenCodec,
    ) -> anyhow::Result<Arc<ActiveRules>> {
        let revisions = sets
            .iter()
            .map(|set| Ok((set.scope, set.revision()?)))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let mut current = self.rules.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = &*current
            && revisions == hit.revisions
            && codec.prefix() == hit.rules.prefix()
        {
            return Ok(hit.rules.clone());
        }
        let rules = Arc::new(ActiveRules::with_codec(sets, codec)?);
        *current = Some(Compiled {
            revisions,
            rules: rules.clone(),
        });
        Ok(rules)
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum View {
    Count,
    LearningCount,
    Queue,
    History,
}

#[derive(Default)]
pub(super) struct Catalog {
    pub pending: usize,
    pub ordered: Vec<(String, u64)>,
    pub queue: Vec<Value>,
}

enum Evidence {
    Detector(Box<kaponir_vault::JournalRow>),
    Learning(Vec<u8>),
}

impl Evidence {
    fn item(self) -> anyhow::Result<Value> {
        match self {
            Self::Detector(row) => detector_item(&row),
            Self::Learning(bytes) => Ok(learning_item(serde_json::to_value(
                serde_json::from_slice::<learning::Entry>(&bytes)?,
            )?)),
        }
    }
}

fn fetch<'a>(
    v: &SqliteVault,
    keys: impl Iterator<Item = &'a str>,
) -> anyhow::Result<HashMap<String, Evidence>> {
    let mut ids = Vec::new();
    let mut entries = Vec::new();
    for key in keys {
        if let Some(id) = key.strip_prefix("detector:") {
            ids.push(id.parse()?);
        } else if let Some(id) = key.strip_prefix("learning:") {
            entries.push(id);
        }
    }
    let mut rows = HashMap::new();
    for row in v.journal_rows_by_id(&ids)? {
        rows.insert(
            format!("detector:{}", row.id),
            Evidence::Detector(Box::new(row)),
        );
    }
    for (id, bytes) in v.app_records_by_id(&entries)? {
        rows.insert(format!("learning:{id}"), Evidence::Learning(bytes));
    }
    Ok(rows)
}

pub(super) fn page(st: &Shared, keys: &[(String, u64)]) -> anyhow::Result<Vec<Value>> {
    let mut rows = st.with_vault(|_, v| fetch(v, keys.iter().map(|(key, _)| key.as_str())))?;
    keys.iter()
        .map(|(key, _)| {
            rows.remove(key)
                .ok_or_else(|| anyhow::anyhow!("review_stale"))?
                .item()
        })
        .collect()
}

// Only entered by read endpoints, outside with_vault. Serialize cold fills so
// simultaneous info and list requests do not classify the same records twice.
pub(super) fn catalog(
    st: &Shared,
    rules: &Arc<ActiveRules>,
    view: View,
) -> anyhow::Result<Catalog> {
    let mut cache = st
        .review_cache
        .index
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if !cache.rules.ptr_eq(&Arc::downgrade(rules)) {
        cache.rows.clear();
        cache.rules = Arc::downgrade(rules);
    }
    let mut result = Catalog::default();
    let (versions, mut raw) = st.with_vault(|_, v| {
        if view == View::History {
            for (id, t) in v.decided_journal_clocks()? {
                result
                    .ordered
                    .push((format!("detector:{id}"), t.saturating_mul(1000) as u64));
            }
        }
        let mut versions = Vec::new();
        if view != View::LearningCount {
            versions.extend(
                v.open_journal_versions()?
                    .into_iter()
                    .map(|(id, nonce)| (format!("detector:{id}"), nonce)),
            );
        }
        for &state in learning::ENTRY_STATES {
            if view != View::History
                && !matches!(
                    state,
                    learning::EntryState::Pending | learning::EntryState::Conflict
                )
            {
                continue;
            }
            versions.extend(
                v.app_record_versions(&format!("learning-entry-{state}"))?
                    .into_iter()
                    .map(|(id, nonce)| (format!("learning:{id}"), nonce)),
            );
        }
        let raw = fetch(
            v,
            versions.iter().filter_map(|(key, version)| {
                let hit = cache.rows.get(key).filter(|r| r.version == *version);
                (hit.is_none() || view == View::Queue && hit.is_some_and(|r| r.pending.is_some()))
                    .then_some(key.as_str())
            }),
        )?;
        Ok((versions, raw))
    })?;

    // Parsing and matching run outside the shared vault lock.
    let mut pending = HashSet::new();
    let mut tracked = Vec::new();
    if cache.rows.len() >= MAX_ROWS && view == View::History {
        let current: HashSet<_> = versions.iter().map(|(key, _)| key.as_str()).collect();
        cache.rows.retain(|key, _| current.contains(key.as_str()));
    }
    for (key, version) in versions {
        let mut item = raw.remove(&key).map(Evidence::item).transpose()?;
        // A session receipt depends on recommendations, declines and the
        // learning revision. These can change without rewriting the entry.
        // Let enrich handle queue candidates in their original order.
        if item.as_ref().is_some_and(remember::observes_finding) {
            let item = item.expect("observed finding");
            if view == View::Queue {
                result.queue.push(item);
            } else {
                tracked.push(item);
            }
            continue;
        }
        let row = if let Some(hit) = cache.rows.get(&key).filter(|r| r.version == version) {
            *hit
        } else {
            let value = item
                .as_mut()
                .ok_or_else(|| anyhow::anyhow!("review_stale"))?;
            if needs_decision(value)
                || value["state"] == "conflict" && value["reason"] == "existing_rule"
            {
                rules.project(value);
            }
            let row = Row {
                version,
                pending: pending_key(value),
                updated: value["updated"].as_u64().unwrap_or(0),
            };
            if cache.rows.len() < MAX_ROWS {
                cache.rows.insert(key.clone(), row);
            }
            row
        };
        if let Some(id) = row.pending {
            pending.insert(id);
            if view == View::Queue {
                result
                    .queue
                    .push(item.ok_or_else(|| anyhow::anyhow!("review_stale"))?);
            }
        } else if view == View::History {
            result.ordered.push((key, row.updated));
        }
    }
    if !tracked.is_empty() {
        let revision = st.learning.snapshot().revision;
        st.with_vault(|_, v| project_listing_batch(v, &mut tracked, rules, revision))?;
        for item in tracked {
            if let Some(id) = pending_key(&item) {
                pending.insert(id);
            } else if view == View::History {
                result.ordered.push((
                    item["key"].as_str().unwrap().to_owned(),
                    item["updated"].as_u64().unwrap_or(0),
                ));
            }
        }
    }
    result.pending = pending.len();
    Ok(result)
}

// A two-second indicator poll needs ordering, totals and the first few rows.
// Cache only terminal sorting metadata, never questions, names or targets.
struct JobStamp {
    version: [u8; 12],
    order: Value,
}

fn job_row(
    bytes: &[u8],
    learning: bool,
    queue_wait: Option<learning::QueueWait>,
) -> anyhow::Result<Value> {
    let j: Value = serde_json::from_slice(bytes)?;
    let mut row = json!({
        "family": if learning { "learning" } else { "review" }, "id":j["id"],"kind":j["kind"],
        "name":j["name"],"question":j["question"],"state":j["state"],"created":j["created"],"updated":j["updated"],
        "started":j["started"],"progress":j["progress"],"last_call":j["last_call"],"source":j["source"],"model":j["model"],"scenario":j["scenario"],
        "total":j["total"].as_u64().or_else(||j["targets"].as_array().map(|x|x.len() as u64)),
        "completed":j.get("processed").unwrap_or(&j["completed"]),"extracted":j["extracted"],
        "active":j["active"],"failed":j["failed"],"manual":j["manual"],"retryable":j["retryable"],"error":j["error"],
        "automatic":j["automatic"],"applied":j["applied"]
    });
    if learning {
        learning_job_source(&mut row, queue_wait);
    }

    Ok(row)
}

pub(super) fn jobs(
    st: &Shared,
    queue_wait: Option<learning::QueueWait>,
) -> anyhow::Result<Vec<Value>> {
    let mut cache = st
        .review_cache
        .jobs
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (records, mut raw) = st.with_vault(|_, v| {
        let mut records = Vec::new();
        for kind in [
            "review-job-running",
            "review-job-queued",
            "review-job-failed",
            "review-job-succeeded",
            "review-job-cancelled",
            "learning-job-meta",
        ] {
            records.extend(
                v.app_record_versions(kind)?
                    .into_iter()
                    .map(|(id, nonce)| (id, nonce, kind == "learning-job-meta")),
            );
        }
        let missing: Vec<_> = records
            .iter()
            .filter(|(id, nonce, _)| cache.get(id).is_none_or(|stamp| stamp.version != *nonce))
            .map(|(id, _, _)| id.as_str())
            .collect();
        let data: HashMap<_, _> = v.app_records_by_id(&missing)?.into_iter().collect();
        Ok((records, data))
    })?;
    let mut rows = Vec::with_capacity(records.len());
    let mut next = HashMap::new();
    for (id, version, learning) in records {
        if let Some(hit) = cache.remove(&id).filter(|stamp| stamp.version == version) {
            rows.push(hit.order.clone());
            if next.len() < 4096 {
                next.insert(id, hit);
            }
            continue;
        }
        let Some(bytes) = raw.remove(&id) else {
            continue;
        };
        let row = job_row(&bytes, learning, queue_wait)?;
        if next.len() < 4096
            && matches!(
                row["state"].as_str(),
                Some("succeeded" | "completed" | "failed" | "cancelled" | "expired" | "evicted")
            )
        {
            let order = json!({"record":id,"id":row["id"],"family":row["family"],"state":row["state"],
                "created":row["created"],"updated":row["updated"]});
            next.insert(id, JobStamp { version, order });
        }
        rows.push(row);
    }
    *cache = next;
    Ok(rows)
}

pub(super) fn hydrate_jobs(
    st: &Shared,
    rows: &mut [Value],
    offset: usize,
    limit: usize,
    queue_wait: Option<learning::QueueWait>,
) -> anyhow::Result<()> {
    let visible: Vec<_> = rows
        .iter_mut()
        .enumerate()
        .filter(|(i, row)| {
            (*i < 4 || (*i >= offset && i - offset < limit)) && row["record"].is_string()
        })
        .map(|(_, row)| row)
        .collect();
    if visible.is_empty() {
        return Ok(());
    }
    let ids: Vec<_> = visible
        .iter()
        .filter_map(|row| row["record"].as_str())
        .collect();
    let records: HashMap<_, _> = st
        .with_vault(|_, v| Ok(v.app_records_by_id(&ids)?))?
        .into_iter()
        .collect();
    for row in visible {
        let bytes = records
            .get(row["record"].as_str().unwrap())
            .ok_or_else(|| anyhow::anyhow!("job_not_found"))?;
        *row = job_row(bytes, row["family"] == "learning", queue_wait)?;
    }
    Ok(())
}
