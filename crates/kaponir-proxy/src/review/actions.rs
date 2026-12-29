//! Apply explicit and automatic decisions, including ownership checks for rollback.
use super::*;
use crate::decisions::journal::{Action, CoverageError, Decision, Journal};

pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/v1/ui/review/skip", post(skip_selected))
        .route("/api/v1/ui/review/{origin}/{id}/{action}", post(apply))
}

#[derive(Deserialize)]
struct Apply {
    kind: Option<String>,
    scope: Option<Scope>,
    #[serde(default)]
    use_recommendation: bool,
    #[serde(default)]
    whole_path: bool,
    expected_job: Option<String>,
    proposal_id: Option<String>,
    seen_excerpt: Option<String>,
    expected_excerpt: Option<String>,
    #[serde(default)]
    occurrences: Vec<String>,
}
async fn apply(
    State(st): State<Shared>,
    headers: HeaderMap,
    Path((origin, id, mut action)): Path<(String, String, String)>,
    Json(req): Json<Apply>,
) -> ResultJson {
    authorized(&st, &headers, true)?;
    if st.control.is_none() {
        return Err(bad("read_only"));
    }
    let _guard = st.rule_changes.lock().await;
    st.recover_decisions().map_err(internal)?;
    let key = format!("{origin}:{id}");
    let item = operator_action_item(&st, &origin, &id)
        .map_err(internal)?
        .ok_or_else(|| bad("entry_not_found"))?;
    if !item["structure"].is_null() && action != "defer" {
        return Err(bad("review_stale"));
    }
    let seen = req.seen_excerpt.is_some();
    if req
        .seen_excerpt
        .iter()
        .chain(req.expected_excerpt.iter())
        .any(|id| *id != excerpt_signature(&item))
    {
        return Err(bad("review_stale"));
    }
    if action == "defer" {
        if !needs_decision(&item) {
            return Err(bad("entry_not_pending"));
        }
        let rules = active_rules(&st).map_err(internal)?;
        let revision = st.learning.snapshot().revision;
        let created =
            serde_json::to_vec(&json!({"created":now_ms()})).map_err(|e| internal(e.into()))?;
        st.with_vault(|_, v| {
            learning::transaction(v, || {
                let defer = |row: &Value| -> anyhow::Result<()> {
                    if needs_decision(row) {
                        v.put_app_record(
                            &format!("review-deferred:{}", row["key"].as_str().unwrap()),
                            "review-deferred",
                            &created,
                        )?;
                    }
                    Ok(())
                };
                defer(&item)?;
                related_occurrences(v, &item, &req.occurrences, |other| {
                    let mut other = other.clone();
                    project_for_listing(v, &mut other, &rules, revision)?;
                    if display_group_key(&item) == display_group_key(&other) {
                        defer(&other)?;
                    }
                    Ok(())
                })
            })
        })
        .map_err(internal)?;
        return Ok(Json(json!({"ok":true,"state":"deferred"})));
    }
    if !req.occurrences.is_empty()
        && matches!(
            (origin.as_str(), action.as_str()),
            ("detector", "dismiss") | ("learning", "reject")
        )
    {
        return close_group(&st, &item, &req.occurrences);
    }
    let manual_whole_path = req.whole_path && action == "mask" && !req.use_recommendation;
    let mut kind = req
        .kind
        .unwrap_or_else(|| item["kind"].as_str().unwrap_or("CUSTOM").into());
    let mut scope = req
        .scope
        .unwrap_or_else(|| kaponir_core::s1::default_scope_for_kind(&kind));
    if matches!(action.as_str(), "accept-proposal" | "decline-proposal") {
        let proposal = &item["proposal"];
        if req.proposal_id.is_none() || proposal["id"].as_str() != req.proposal_id.as_deref() {
            return Err(bad("review_stale"));
        }
        if !matches!(item["state"].as_str(), Some("open" | "pending"))
            && (action == "decline-proposal" || item["document_rule"].is_null())
        {
            return Err(bad("entry_not_pending"));
        }
        if action == "decline-proposal" {
            write(
                &st,
                &format!("review-declined:{key}"),
                "review-declined",
                &proposal["id"],
            )
            .map_err(internal)?;
            return Ok(Json(json!({"ok":true,"state":"proposal_declined"})));
        }
        if proposal["declined"] == true
            || proposal["source"] == "review"
                && recommendation_revision(&item["recommendation"])
                    != Some(st.learning.snapshot().revision)
        {
            return Err(bad("review_stale"));
        }
        kind = proposal["kind"]
            .as_str()
            .ok_or_else(|| bad("invalid_kind"))?
            .to_owned();
        scope =
            serde_json::from_value(proposal["scope"].clone()).map_err(|_| bad("invalid_scope"))?;
        action = proposal["action"]
            .as_str()
            .ok_or_else(|| bad("invalid_action"))?
            .to_owned();
    } else if req.use_recommendation {
        let rec = &item["recommendation"];
        if rec["state"] == "needs_review" {
            return Err(bad("review_inconclusive"));
        }
        if rec["state"] != "succeeded"
            || item["proposal"]["declined"] == true
            || req
                .expected_job
                .as_ref()
                .is_some_and(|id| rec["job_id"] != *id)
        {
            return Err(bad("review_stale"));
        }
        kind = rec["kind"].as_str().unwrap().into();
        scope = serde_json::from_value(rec["scope"].clone()).map_err(|_| bad("invalid_scope"))?;
        action = rec["action"].as_str().unwrap().into();
    }
    if matches!(action.as_str(), "mask" | "keep") && !item["unmatched_rule"].is_null() {
        return Err(unmatched_rule_error(&item));
    }
    if action == "mask"
        && kind == "PATH"
        && !manual_whole_path
        && let Some(prefix) = paths::account_directory(&item)
        && (needs_decision(&item) || item["document_rule"]["path_prefix"] == prefix)
    {
        let mut sources = vec![item.clone()];
        st.with_vault(|_, v| {
            related_occurrences(v, &item, &req.occurrences, |other| {
                if paths::scope(other) == paths::scope(&item)
                    && paths::account_directory(other) == Some(prefix)
                    && needs_decision(other)
                {
                    sources.push(other.clone());
                }
                Ok(())
            })
        })
        .map_err(internal)?;
        return paths::apply_directory(&st, sources, prefix, scope, seen.then_some(key.as_str()));
    }
    let single = !req.occurrences.iter().any(|member| member != &key);
    let active = &item["document_rule"];
    if single
        && matches!(action.as_str(), "mask" | "keep")
        && !active.is_null()
        && active["action"] != action
    {
        let (remembered, details) = remember::conflict(&st, &item, &action, &kind, scope)
            .unwrap_or_else(|_| (false, action_conflict_details(active, &action)));
        if remembered {
            return Ok(Json(
                json!({"ok":true,"state":"remembered_conflict","closed_keys":[key]}),
            ));
        }
        return Err(bad("rule_action_conflict").with_details(details));
    }
    let mut result = apply_effect(
        &st,
        &item,
        &action,
        &kind,
        scope,
        req.use_recommendation,
        false,
    )?;
    if !matches!(
        result["state"].as_str(),
        Some("conflict" | "remembered_conflict")
    ) && matches!(action.as_str(), "mask" | "keep" | "dismiss" | "reject")
    {
        let rule = &result["rule"];
        let applied_kind = if action == "mask" {
            rule["kind"].as_str().unwrap_or(&kind)
        } else {
            &kind
        }
        .to_owned();
        let confirmed = seen
            && (result["already_covered"] != true
                || (applied_kind == kind && rule["scope"] == json!(scope)));
        let label = matches!(action.as_str(), "mask" | "keep")
            .then_some((action.as_str(), applied_kind.as_str()));
        crate::dataset::record_review(&st, &mut result, |v| {
            if !crate::dataset::capture_enabled(v)? {
                return Ok(Value::Null);
            }
            let mut checked = 0;
            let mut drafts = 0;
            let mut record = |row: &Value, label, seen| -> anyhow::Result<()> {
                use crate::dataset::Capture;
                match crate::dataset::capture_finding(v, row, label, seen)? {
                    Capture::Checked => checked += 1,
                    Capture::Draft => drafts += 1,
                    Capture::Unchanged => {}
                }
                Ok(())
            };
            record(&item, label, confirmed)?;
            related_occurrences(v, &item, &req.occurrences, |row| record(row, None, false))?;
            Ok(json!({"checked":checked,"drafts":drafts}))
        });
    }
    Ok(result)
}

fn close_group(st: &Shared, item: &Value, keys: &[String]) -> ResultJson {
    let (origin, id) = (
        item["origin"].as_str().unwrap(),
        item["id"].as_str().unwrap(),
    );
    let rules = active_rules(st).map_err(internal)?;
    let revision = st.learning.snapshot().revision;
    let closed = st
        .with_vault(|_, v| {
            learning::transaction(v, || {
                let mut current = raw_finding(v, origin, id)?
                    .ok_or_else(|| anyhow::anyhow!("entry_not_found"))?;
                project_for_listing(v, &mut current, &rules, revision)?;
                anyhow::ensure!(needs_decision(&current), "entry_not_pending");
                anyhow::ensure!(
                    excerpt_signature(&current) == excerpt_signature(item),
                    "review_stale"
                );

                let mut closed = vec![current];
                related_occurrences(v, item, keys, |other| {
                    if finding_group_key(other) == finding_group_key(item) {
                        let mut other = other.clone();
                        project_for_listing(v, &mut other, &rules, revision)?;
                        if needs_decision(&other) {
                            closed.push(other);
                        }
                    }
                    Ok(())
                })?;
                anyhow::ensure!(
                    closed
                        .iter()
                        .all(|r| r["repeat_review"] != "requires_review"),
                    "review_repeat_inspect"
                );
                for row in &closed {
                    let id = row["id"].as_str().unwrap();
                    if origin == "detector" {
                        crate::decisions::set_status(v, id.parse()?, "dismissed")?;
                    } else {
                        learning::reject_pending(v, id)?;
                    }
                }
                Ok(closed)
            })
        })
        .map_err(|error| match error.to_string().as_str() {
            "entry_not_found" => bad("entry_not_found"),
            "entry_not_pending" => bad("entry_not_pending"),
            "review_stale" => bad("review_stale"),
            "review_repeat_inspect" => bad("review_repeat_inspect"),
            _ => internal(error),
        })?;
    let state = if origin == "detector" {
        "dismissed"
    } else {
        "rejected"
    };
    let resolved: Vec<_> = closed
        .iter()
        .filter_map(|row| row["key"].as_str())
        .collect();
    let mut result = json!({"ok":true,"state":state,"updated":closed.len(),"closed_keys":resolved});
    crate::dataset::record_review(st, &mut result, |v| {
        if !crate::dataset::capture_enabled(v)? {
            return Ok(Value::Null);
        }
        let mut drafts = 0;
        for row in &closed {
            if matches!(
                crate::dataset::capture_finding(v, row, None, false)?,
                crate::dataset::Capture::Draft
            ) {
                drafts += 1;
            }
        }
        Ok(json!({"checked":0,"drafts":drafts}))
    });
    Ok(Json(result))
}

fn related_occurrences(
    v: &kaponir_vault::SqliteVault,
    item: &Value,
    keys: &[String],
    mut visit: impl FnMut(&Value) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let mut visited = HashSet::new();
    for key in keys {
        if item["key"] == *key || !visited.insert(key) {
            continue;
        }
        if let Some((origin, id)) = key.split_once(':')
            && let Some(other) = raw_finding(v, origin, id)?
            && other["value"] == item["value"]
        {
            visit(&other)?;
        }
    }
    Ok(())
}

async fn skip_selected(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(selection): Json<Selection>,
) -> ResultJson {
    authorized(&st, &headers, true)?;
    if st.control.is_none() {
        return Err(bad("read_only"));
    }
    let _guard = st.rule_changes.lock().await;
    st.recover_decisions().map_err(internal)?;
    let items = selection
        .resolve(&st, true)
        .map_err(|error| bad(&learning::safe_error(&error)))?;
    let mut closed = Vec::new();
    let mut failures = Vec::new();
    // A legacy reject writes a value-wide block. If this selection includes
    // an unresolved repeat, don't create that block indirectly via a sibling.
    let guarded: HashSet<_> = items
        .iter()
        .filter(|item| item["origin"] == "learning" && item["repeat_review"] == "requires_review")
        .filter_map(|item| item["value"].as_str())
        .map(learning::block_id)
        .collect();
    for item in items.into_iter().filter(needs_decision) {
        if item["origin"] == "learning"
            && item["value"]
                .as_str()
                .is_some_and(|value| guarded.contains(&learning::block_id(value)))
        {
            failures.push(json!({"value":item["value"],"error":"review_repeat_inspect"}));
            continue;
        }
        let action = if item["origin"] == "detector" {
            "dismiss"
        } else {
            "reject"
        };
        let kind = item["kind"].as_str().unwrap_or_default();
        match apply_effect(&st, &item, action, kind, paths::scope(&item), false, false) {
            Ok(_) => closed.push(item),
            Err(error) => failures.push(json!({"value":item["value"],"error":error.message()})),
        }
    }
    let mut result = json!({"skipped":closed.len(),"failures":failures});
    crate::dataset::record_review(&st, &mut result, |v| {
        let mut drafts = 0;
        if !closed.is_empty() && crate::dataset::capture_enabled(v)? {
            for item in &closed {
                if matches!(
                    crate::dataset::capture_finding(v, item, None, false)?,
                    crate::dataset::Capture::Draft
                ) {
                    drafts += 1;
                }
            }
        }
        Ok(json!({"drafts":drafts}))
    });
    Ok(Json(result))
}

pub(crate) fn journal_error(err: crate::RuleEditError) -> ApiError {
    if let crate::RuleEditError::Edit(source) = &err
        && let Some(coverage) = source.downcast_ref::<CoverageError>()
    {
        return match coverage {
            CoverageError::Unmatched {rule, occurrence} => bad("rule_misses_occurrence").with_details(json!({
                "rule":rule, "finding":{"value":occurrence.value, "context":occurrence.context, "context_span":occurrence.context_span}
            })),
            CoverageError::Conflict { rule, requested } => {
                bad("rule_action_conflict").with_details(action_conflict_details(&json!(rule), match requested { kaponir_core::rules::RuleAction::Mask=>"mask", kaponir_core::rules::RuleAction::Keep=>"keep" }))
            }
        };
    }
    crate::server::rule_edit_error(err)
}

pub(super) fn apply_effect(
    st: &Shared,
    item: &Value,
    action: &str,
    kind: &str,
    scope: Scope,
    use_recommendation: bool,
    automatic: bool,
) -> ResultJson {
    if !item["structure"].is_null() && matches!(action, "mask" | "keep" | "reject" | "dismiss") {
        return Err(bad("review_stale"));
    }
    if automatic && action != "mask" {
        return Err(bad("automatic_mask_only"));
    }
    if matches!(action, "reject" | "keep") && item["repeat_review"] == "requires_review" {
        // These legacy learning actions create a value-wide disposition.
        // A fresh raw/unknown repeat instead stays available for exact review.
        return Err(bad("review_repeat_inspect"));
    }
    let origin = item["origin"].as_str().unwrap_or_default();
    let id = item["id"].as_str().unwrap_or_default();
    let journal_action = match action {
        "mask" => Some(Action::Mask),
        "keep" => Some(Action::Keep),
        "dismiss" => Some(Action::Dismiss),
        _ => None,
    };
    let covered = || {
        Json(
            json!({"ok":true,"state":"covered","already_covered":true,"rule":item["document_rule"]}),
        )
    };
    if matches!(action, "mask" | "keep") {
        if !item["unmatched_rule"].is_null() {
            return Err(unmatched_rule_error(item));
        }
        let rule = &item["document_rule"];
        if !rule.is_null() {
            if rule["action"] != action {
                return Err(
                    bad("rule_action_conflict").with_details(action_conflict_details(rule, action))
                );
            }
            if origin == "learning" || item["status"] != "open" {
                return Ok(covered());
            }
        }
    }
    if origin == "learning"
        && action == "mask"
        && kaponir_core::kinds::type_conflict(kind, item["value"].as_str().unwrap_or_default())
    {
        return Err(bad("type_format_conflict"));
    }
    if origin == "learning" {
        let mapped = match action {
            "mask" => "approve",
            "keep" => "keep",
            "reject" => "reject",
            "rollback" => "rollback",
            _ => return Err(bad("invalid_action")),
        };
        if item["state"] == "rejected"
            && (mapped == "reject" || mapped == "keep" && item["reason"] == "human_keep")
        {
            return Ok(Json(json!({"ok":true,"state":"rejected"})));
        }
        if matches!(mapped, "reject" | "keep") && item["state"] != "pending" {
            return Err(bad("entry_not_pending"));
        }
        return learning::change_entry(
            st,
            id,
            mapped,
            learning::Action {
                kind: Some(kind.to_owned()),
                scope: Some(scope),
            },
            automatic,
        );
    }
    st.control.as_ref().ok_or_else(|| bad("read_only"))?;
    let row_id = id.parse::<i64>().map_err(|_| bad("entry_not_found"))?;
    let row = st
        .with_vault(|_, v| Ok(v.journal_row(row_id)?))
        .map_err(internal)?
        .ok_or_else(|| bad("entry_not_found"))?;
    if row.value != item["value"].as_str().unwrap_or_default()
        || row.context != item["context"].as_str().unwrap_or_default()
        || row.kind != item["kind"].as_str().unwrap_or_default()
        || use_recommendation
            && recommendation_revision(&item["recommendation"])
                != Some(st.learning.snapshot().revision)
    {
        return Err(bad("review_stale"));
    }
    let journal = Journal::locked(st);
    let (status, already_covered) = match action {
        "reopen" => {
            journal.reopen(&row).map_err(journal_error)?;
            ("open", false)
        }
        "rollback" => {
            journal.rollback(&row).map_err(journal_error)?;
            ("open", false)
        }
        _ => {
            let action = journal_action
                .filter(|action| *action != Action::Dismiss || row.status == "open")
                .ok_or_else(|| bad("invalid_action"))?;
            if row.status != "open" {
                return Err(bad("entry_not_pending"));
            }
            if action != Action::Dismiss && kind.bytes().any(|c| c.is_ascii_lowercase()) {
                return Err(bad("type_format_conflict"));
            }
            let result = journal
                .review(
                    row,
                    Decision {
                        action,
                        kind: Some(kind),
                        scope,
                    },
                    automatic,
                )
                .map_err(journal_error)?;
            if result.already_covered && !item["document_rule"].is_null() {
                return Ok(covered());
            }
            (result.status, result.already_covered)
        }
    };
    Ok(Json(
        json!({"ok":true,"state":status,"already_covered":already_covered}),
    ))
}
