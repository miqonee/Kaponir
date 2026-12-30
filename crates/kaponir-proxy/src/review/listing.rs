//! Query, group and paginate findings and resolve saved selections.
use super::*;

pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/v1/ui/review", get(list))
        .route("/api/v1/ui/review/selection", post(selection))
        .route("/api/v1/ui/review/compare", post(compare_occurrences))
}

#[derive(Default, Deserialize, Serialize)]
pub(crate) struct Filters {
    pub(super) compact: Option<bool>,
    pub(super) status: Option<String>,
    pub(super) source: Option<String>,
    pub(super) q: Option<String>,
    pub(super) kind: Option<String>,
    pub(super) action: Option<String>,
    pub(super) sort: Option<String>,
    pub(super) keys: Option<String>,
    pub(super) snapshot: Option<String>,
    pub(super) selection_snapshot: Option<String>,
    pub(super) job_id: Option<String>,
    pub(super) learning_job: Option<String>,
    pub(super) rule_id: Option<String>,
    pub(super) rule_scope: Option<String>,
    pub(super) family: Option<String>,
    pub(super) id: Option<String>,
    pub(super) outcome: Option<String>,
    pub(super) stable: Option<bool>,
    pub(super) offset: Option<usize>,
    pub(super) limit: Option<usize>,
}
fn filtered(st: &Shared, q: &Filters) -> anyhow::Result<(usize, Vec<Value>)> {
    let index::Projection {
        rows: mut all,
        originals,
    } = projection(
        st,
        !matches!(q.status.as_deref(), Some("all" | "history" | "selection")),
    )?;
    let saved = q
        .snapshot
        .as_deref()
        .map(|id| saved_selection(st, id))
        .transpose()?;
    let snapshot = saved
        .as_ref()
        .map(|selection| selection.expanded(&HashSet::new()));
    let allowed = snapshot
        .as_ref()
        .map(|keys| keys.iter().map(String::as_str).collect::<HashSet<_>>());
    let mut historical = Value::Null;
    let job_keys = if let Some(id) = &q.job_id {
        let job = full_job(st, id)?.ok_or_else(|| anyhow::anyhow!("job_not_found"))?;
        historical = job["recommendations"].clone();
        Some(
            job["targets"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|target| {
                    let key = target["key"].as_str()?;
                    let outcome = job["results"][key].as_str().unwrap_or("unfinished");
                    q.outcome
                        .as_ref()
                        .is_none_or(|s| s.is_empty() || s == outcome)
                        .then(|| key.to_owned())
                })
                .collect::<HashSet<_>>(),
        )
    } else {
        None
    };
    let keys = q
        .keys
        .as_ref()
        .map(|s| s.split(',').collect::<HashSet<_>>());
    let pending = all
        .iter()
        .filter(|i| matches!(i["state"].as_str(), Some("open" | "pending")))
        .map(|item| {
            paths::pending_id(
                item["kind"].as_str().unwrap_or_default(),
                paths::scope(item),
                item["value"].as_str().unwrap_or_default(),
            )
        })
        .collect::<HashSet<_>>()
        .len();
    // Count each proposal once. A request pinned to specific records must
    // still open the selected evidence, never silently widen a saved action.
    if keys.is_some() || allowed.is_some() || job_keys.is_some() {
        all.extend(originals);
    }
    let question_keys = match &q.learning_job {
        Some(id) => st.with_vault(|_, v| learning::question_detector_keys(v, id))?,
        None => BTreeSet::new(),
    };
    let query =
        q.q.as_deref()
            .filter(|term| !term.is_empty())
            .map(str::to_lowercase);
    let mut selected: Vec<_> = all
        .into_iter()
        .filter(|item| {
            let is_pending = needs_decision(item);
            let key = item["key"].as_str().unwrap_or_default();
            allowed.as_ref().is_none_or(|set| set.contains(key))
                && q.rule_id.as_ref().is_none_or(|id| {
                    [
                        (&item["rule_id"], &item["scope"]),
                        (&item["decision"]["rule_id"], &item["decision"]["scope"]),
                        (
                            &item["document_rule"]["id"],
                            &item["document_rule"]["scope"],
                        ),
                    ]
                    .iter()
                    .any(|(rule, scope)| {
                        **rule == *id && q.rule_scope.as_ref().is_none_or(|s| **scope == *s)
                    })
                })
                && q.learning_job
                    .as_ref()
                    .is_none_or(|id| item["job_id"] == *id || question_keys.contains(key))
                && job_keys.as_ref().is_none_or(|set| set.contains(key))
                && match q.status.as_deref() {
                    Some("all" | "selection") => true,
                    Some("history") => !is_pending,
                    Some("proposals") => is_pending && item["proposal"]["declined"] == false,
                    Some("without_proposals") => {
                        is_pending && item["proposal"]["declined"] != false
                    }
                    _ => is_pending,
                }
                && q.source.as_deref().is_none_or(|s| {
                    s == "all"
                        || item["origin"] == s
                        || item["source_type"] == s
                        || s == "detector" && item["detector_match"].is_object()
                })
                && q.kind
                    .as_deref()
                    .is_none_or(|s| s.is_empty() || item["kind"] == s)
                && q.action
                    .as_deref()
                    .is_none_or(|s| s.is_empty() || item["applied"] == s)
                && keys.as_ref().is_none_or(|set| set.contains(key))
                && query.as_ref().is_none_or(|s| {
                    format!(
                        "{} {} {}",
                        item["source"].as_str().unwrap_or_default(),
                        item["value"].as_str().unwrap_or_default(),
                        item["context"].as_str().unwrap_or_default()
                    )
                    .to_lowercase()
                    .contains(s)
                })
        })
        .collect();
    selected.sort_by(|a, b| {
        let field = match q.sort.as_deref() {
            Some("frequency") => "count",
            Some("detector_score") => "probability",
            Some("review_score") => "recommendation",
            _ => "updated",
        };
        let score = |i: &Value| {
            if field == "recommendation" {
                if i["recommendation"]["state"] == "succeeded" {
                    i["recommendation"]["confidence"].as_f64().unwrap_or(-1.0)
                } else {
                    -1.0
                }
            } else {
                i[field].as_f64().unwrap_or(-1.0)
            }
        };
        score(b)
            .total_cmp(&score(a))
            .then_with(|| b["key"].as_str().cmp(&a["key"].as_str()))
    });
    if !historical.is_null() {
        for item in &mut selected {
            let key = item["key"].as_str().unwrap_or_default();
            if let Some(recommendation) = historical.get(key) {
                item["job_recommendation"] = recommendation.clone();
            }
        }
    }
    if q.status.as_deref() == Some("selection") {
        let saved = saved.ok_or_else(|| anyhow::anyhow!("selection_expired"))?;
        return Ok((pending, saved.for_masking(selected)));
    }
    if let Some(keys) = snapshot {
        let order: HashMap<_, _> = keys.into_iter().enumerate().map(|(i, k)| (k, i)).collect();
        selected.sort_by_cached_key(|item| order.get(item["key"].as_str().unwrap()).copied());
    }
    let compact = q.compact == Some(true)
        && q.keys.is_none()
        && q.job_id.is_none()
        && q.learning_job.is_none()
        && !matches!(q.status.as_deref(), Some("all" | "proposals"));
    if compact {
        selected = compact::group(selected, q.status.as_deref() == Some("history"));
    }
    if !matches!(q.status.as_deref(), Some("all" | "history")) {
        if q.status.as_deref() != Some("proposals")
            && q.keys.is_none()
            && q.job_id.is_none()
            && q.learning_job.is_none()
        {
            selected = paths::group(selected);
        }
        selected = group_values(selected);
        selected.sort_by_key(|item| (item["deferred_at"].is_u64(), item["deferred_at"].as_u64()));
    }
    Ok((pending, selected))
}

pub(super) fn finding_domain(item: &Value) -> Option<&str> {
    let context = item["context"].as_str().unwrap_or_default();
    let span = serde_json::from_value(item["context_span"].clone()).ok();
    let (context, span) = if item["origin"] == "detector" {
        coverage::detector_context(item["count"].as_i64(), context, span)
    } else {
        (context, span)
    };
    kaponir_core::rules::domain_target(item["value"].as_str()?, context, span)
}

// Compare only the requested members, even if a new rule moved them out of
// the pending queue. No whole-vault search, saved selection or new decision.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Comparison {
    key: String,
    expected_excerpt: String,
    keys: Vec<String>,
}

async fn compare_occurrences(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(q): Json<Comparison>,
) -> ResultJson {
    authorized(&st, &headers, true)?;
    let anchor = q.key.as_str();
    let keys = || q.keys.iter().map(String::as_str);
    if !(1..=10).contains(&q.keys.len())
        || keys().collect::<HashSet<_>>().len() != q.keys.len()
        || q.expected_excerpt.len() != 64
        || keys().chain([anchor]).any(|key| {
            key.len() > 160
                || !(key.starts_with("detector:") || key.starts_with("learning:learning:entry:"))
        })
    {
        return Err(bad("invalid_selection"));
    }
    let members = items_by_keys(&st, keys().chain([anchor])).map_err(internal)?;
    let original = members.get(anchor).ok_or_else(|| bad("review_stale"))?;
    if original["excerpt_id"].as_str() != Some(q.expected_excerpt.as_str()) {
        return Err(bad("review_stale"));
    }
    let group = display_group_key(original);
    let mut items = Vec::with_capacity(q.keys.len());
    for key in keys() {
        let row = members.get(key).ok_or_else(|| bad("review_stale"))?;
        if display_group_key(row) != group {
            return Err(bad("review_stale"));
        }
        let proposal = &row["proposal"];
        let rec = &row["recommendation"];
        // No excerpts, values, prompts, free-text reasons or rule bodies.
        items.push(json!({
            "state": row["state"],
            "human_keep": row["reason"] == "human_keep",
            "detector": row["probability"],
            "detection": row["extraction_confidence"],
            "classification": row["classification_confidence"],
            "review": (rec["state"] == "succeeded").then_some(&rec["confidence"]),
            "review_state": rec["state"],
            "rule": row["document_rule"]["action"],
            "proposal": (needs_decision(row) && proposal["declined"] == false).then(|| json!({
                "action":proposal["action"], "kind":proposal["kind"], "scope":proposal["scope"]
            }))
        }));
    }
    Ok(Json(json!({"items":items})))
}

// A group shares the same target, scope and closing action (dismiss vs reject).
pub(super) fn finding_group_key(item: &Value) -> (&str, &str, &str, Scope, Option<&str>) {
    let kind = item["kind"].as_str().unwrap_or_default();
    let scope = item["scope"]
        .as_str()
        .or_else(|| item["recommended_scope"].as_str())
        .and_then(|scope| scope.parse().ok())
        .unwrap_or_else(|| kaponir_core::s1::default_scope_for_kind(kind));
    (
        item["value"].as_str().unwrap_or_default(),
        item["origin"].as_str().unwrap_or_default(),
        kind,
        scope,
        finding_domain(item),
    )
}

// Share the list's identity with the read-only comparison. The value is exact;
// only the resolved DNS host is case-insensitive. Write validation is separate.
pub(super) fn display_group_key(item: &Value) -> (&str, &str, &str, Scope, Option<String>, bool) {
    let (value, origin, kind, scope, domain) = finding_group_key(item);
    (
        value,
        origin,
        kind,
        scope,
        domain.map(str::to_ascii_lowercase),
        item["repeat_review"] == "requires_review",
    )
}

// Keep a deterministic representative and the exact records matched by the current filters.
pub(super) fn group_values(rows: Vec<Value>) -> Vec<Value> {
    let mut positions = HashMap::<_, usize>::new();
    let mut groups: Vec<Value> = Vec::new();
    for row in rows {
        if row["path_group"].is_object() || row["folder_group"].is_object() {
            groups.push(row);
            continue;
        }
        let (value, origin, kind, scope, domain, repeat_risk) = display_group_key(&row);
        let group_key = (
            value.to_owned(),
            origin.to_owned(),
            kind.to_owned(),
            scope,
            domain,
            repeat_risk,
        );
        if let Some(index) = positions.get(&group_key) {
            let first = &mut groups[*index];
            let mut keys = match first["occurrence_keys"].take() {
                Value::Array(keys) => keys,
                _ => vec![first["key"].clone()],
            };
            keys.push(row["key"].clone());
            let proposed = |i: &Value| i["proposal"]["declined"] == false;
            let both_deferred = first["deferred_at"].is_u64() && row["deferred_at"].is_u64();
            let conflict = first["proposal_conflict"] == true
                || proposed(first)
                    && proposed(&row)
                    && ["action", "kind", "scope"]
                        .iter()
                        .any(|f| first["proposal"][*f] != row["proposal"][*f]);
            if first["structure"] == "email_component" && row["structure"].is_null()
                || row["protected"] == true && first["protected"] != true
                || row["protected"] == first["protected"] && !proposed(first) && proposed(&row)
            {
                *first = row;
            }
            if !both_deferred {
                first.as_object_mut().unwrap().remove("deferred_at");
            }
            if conflict {
                first["proposal_conflict"] = json!(true);
                first["proposal"] = Value::Null;
            }
            first["occurrence_keys"] = Value::Array(keys);
        } else {
            positions.insert(group_key, groups.len());
            groups.push(row);
        }
    }
    groups
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct SavedSelection {
    pub(super) keys: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) occurrences: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) path_targets: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) prefixes: BTreeMap<String, String>,
}

impl SavedSelection {
    pub(super) fn from_items(items: &[Value]) -> Self {
        let mut saved = Self::default();
        for item in items {
            let key = item["key"].as_str().unwrap().to_owned();
            if let Some(records) = item["occurrence_keys"].as_array() {
                saved.occurrences.insert(
                    key.clone(),
                    records
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect(),
                );
            }
            // One target per file for re-analysis. A folder summary never
            // authorizes a directory action, even when selected across pages.
            if let Some(files) = item["folder_group"]["targets"].as_array() {
                saved.path_targets.insert(
                    key.clone(),
                    files
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect(),
                );
            }
            if let Some(paths) = item["path_group"]["paths"].as_array() {
                saved.prefixes.insert(
                    key.clone(),
                    item["path_group"]["prefix"].as_str().unwrap().to_owned(),
                );
                saved.path_targets.insert(
                    key.clone(),
                    paths
                        .iter()
                        .filter_map(|p| p["keys"][0].as_str().map(str::to_owned))
                        .collect(),
                );
            }
            if let Some(prefix) = item["account_directory"].as_str()
                && !matches!(item["proposal"]["action"].as_str(), Some("keep"))
                && item["proposal"]["kind"]
                    .as_str()
                    .is_none_or(|k| k == "PATH")
            {
                saved.prefixes.insert(key.clone(), prefix.to_owned());
            }
            saved.keys.push(key);
        }
        saved
    }

    // Expose only the displayed occurrences' snapshot metadata. The client must
    // use the original group key regardless of the latest representative.
    fn mark_page_membership(&self, page: &mut [Value]) {
        let mut owners = HashMap::new();
        for key in &self.keys {
            let size = self.occurrences.get(key).map_or(1, Vec::len);
            owners.insert(key.as_str(), (key.as_str(), size));
            if let Some(keys) = self.occurrences.get(key) {
                owners.extend(keys.iter().map(|id| (id.as_str(), (key.as_str(), size))));
            }
        }
        for row in page {
            let mut groups = BTreeMap::<&str, (usize, Vec<String>)>::new();
            let mut attach = |id: &str| {
                if let Some(&(key, size)) = owners.get(id) {
                    groups
                        .entry(key)
                        .or_insert_with(|| (size, Vec::new()))
                        .1
                        .push(id.to_owned());
                }
            };
            if let Some(members) = row["occurrence_keys"].as_array() {
                for id in members.iter().filter_map(Value::as_str) {
                    attach(id);
                }
            } else if let Some(key) = row["key"].as_str() {
                attach(key);
            }
            let info: BTreeMap<_, _> = groups
                .into_iter()
                .map(|(key, (size, ids))| (key, json!({"size":size,"ids":ids})))
                .collect();
            row["selection_groups"] = json!(info);
        }
    }

    // A snapshot fixes both the selected rows and what each proposed rule would mask.
    pub(super) fn for_masking(&self, rows: Vec<Value>) -> Vec<Value> {
        let mut by_key: HashMap<_, _> = rows
            .into_iter()
            .map(|r| (r["key"].as_str().unwrap().to_owned(), r))
            .collect();
        let mut selected = Vec::new();
        for key in &self.keys {
            let Some(first) = by_key.remove(key) else {
                continue;
            };
            let mut members = vec![first];
            if let Some(others) = self.occurrences.get(key) {
                members.extend(others.iter().filter_map(|k| by_key.remove(k)));
            }
            let mark = |mut row: Value| {
                row["snapshot_key"] = json!(key);
                row
            };
            if let Some(prefix) = self
                .prefixes
                .get(key)
                .filter(|_| self.path_targets.contains_key(key))
            {
                if members.iter().all(needs_decision) {
                    selected.extend(
                        paths::group(members)
                            .into_iter()
                            .filter(|r| r["path_group"]["prefix"] == *prefix)
                            .map(mark),
                    );
                }
            } else if !self.path_targets.contains_key(key) {
                selected.extend(
                    group_values(members)
                        .into_iter()
                        .filter(|row| row["structure"].is_null())
                        .map(mark),
                );
            }
        }
        selected
    }

    pub(super) fn expanded(&self, excluded: &HashSet<&String>) -> Vec<String> {
        let mut keys = Vec::new();
        for key in &self.keys {
            if !excluded.contains(key) {
                keys.push(key.clone());
                if let Some(others) = self.occurrences.get(key) {
                    keys.extend(
                        others
                            .iter()
                            .filter(|k| *k != key && !excluded.contains(k))
                            .cloned(),
                    );
                }
            }
        }
        keys
    }
}
async fn list(
    State(st): State<Shared>,
    headers: HeaderMap,
    Query(q): Query<Filters>,
) -> ResultJson {
    authorized(&st, &headers, true)?;
    tokio::task::spawn_blocking(move || list_sync(st, q))
        .await
        .map_err(|e| internal(e.into()))?
}

fn list_sync(st: Shared, q: Filters) -> ResultJson {
    let limit = q.limit.unwrap_or(100).clamp(1, 1000);
    let read_page::Page {
        pending,
        total,
        model_count,
        record_count,
        snapshot,
        offset,
        mut page,
    } = if read_page::recent_history(&q) {
        read_page::history(&st, &q, limit).map_err(internal)?
    } else {
        let (pending, selected) = filtered(&st, &q).map_err(internal)?;
        let total = selected.len();
        let record_count = selected
            .iter()
            .map(|r| r["occurrence_keys"].as_array().map_or(1, Vec::len))
            .sum();
        let model_count = total
            + selected
                .iter()
                .filter_map(|r| r["folder_group"]["files"].as_u64())
                .map(|n| n as usize - 1)
                .sum::<usize>()
            + selected
                .iter()
                .filter_map(|row| row["path_group"]["paths"].as_array())
                .map(|paths| paths.len() - 1)
                .sum::<usize>();
        let snapshot = read_page::pin(&st, &q, total, limit, || {
            SavedSelection::from_items(&selected)
        })
        .map_err(internal)?;
        let offset = q.offset.unwrap_or(0).min(total);
        let page = selected
            .into_iter()
            .skip(offset)
            .take(limit)
            .collect::<Vec<_>>();

        read_page::Page {
            pending,
            total,
            model_count,
            record_count,
            snapshot,
            offset,
            page,
        }
    };
    let displayed_receipts = page
        .iter()
        .filter_map(remember::projected_receipt)
        .collect();
    page_details(&st, &mut page).map_err(internal)?;
    if let Some(id) = q.selection_snapshot.as_ref().or_else(|| {
        q.snapshot
            .as_ref()
            .filter(|_| q.status.as_deref() == Some("selection"))
    }) {
        saved_selection(&st, id)
            .map_err(|e| bad(&learning::safe_error(&e)))?
            .mark_page_membership(&mut page);
    }
    let sources = ["categorization", "analysis"].map(|role| {
        learning::review_source(&st, role)
            .unwrap_or(json!({"role":role,"provider":"none","model":""}))
    });
    let mut page_keys = HashMap::new();
    for row in &page {
        let key = row["key"].as_str().unwrap();
        page_keys.insert(key, key);
        for occurrence in row["occurrence_keys"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            page_keys.insert(occurrence, key);
        }
    }
    let jobs = st
        .with_vault(|_, v| {
            v.app_records_recent("review-job-running", i64::MAX as usize)?
                .into_iter()
                .chain(v.app_records_recent("review-job-queued", i64::MAX as usize)?)
                .map(|(_, bytes)| {
                    let mut job: Value = serde_json::from_slice(&bytes)?;
                    let id = job["id"].as_str().unwrap_or_default().to_owned();
                    let targets = if job["targets"].is_array() {
                        job["targets"].take()
                    } else if let Some(bytes) = v.app_record(&format!("review-targets:{id}"))? {
                        serde_json::from_slice(&bytes)?
                    } else {
                        Value::Null
                    };
                    let mut waiting = BTreeSet::new();
                    for target in targets.as_array().into_iter().flatten() {
                        let key = target["key"].as_str().unwrap_or_default();
                        if let Some(representative) = page_keys.get(key) {
                            if job["processed"].as_u64().unwrap_or(0) > 0
                                && let Some(bytes) = v.app_record(&format!("review-rec:{key}"))?
                                && serde_json::from_slice::<Value>(&bytes)?["job_id"] == id
                            {
                                continue;
                            }
                            waiting.insert(representative);
                        }
                    }
                    job["page_keys"] = json!(waiting);
                    Ok(job)
                })
                .collect::<anyhow::Result<Vec<_>>>()
        })
        .map_err(internal)?;
    let capture_review = st
        .with_vault(|_, v| Ok(crate::dataset::status(v)?.capture_review))
        .map_err(internal)?;
    let engine = st.engine();
    let sample_id = if engine.policy().strategy("PATH") == kaponir_core::Strategy::Hmac {
        kaponir_core::TokenId::Hash("a1b2c3".into())
    } else {
        kaponir_core::TokenId::Num(1)
    };
    let sample = engine
        .codec()
        .format("PATH", &sample_id, kaponir_core::TokenForm::Snake);
    // Fresh wire results are independent of retrospective rule coverage or
    // any conflicting recommendation inferred later. They never delete findings.
    let conflict_activity = if offset == 0
        && q.keys.is_none()
        && q.source
            .as_deref()
            .is_none_or(|source| matches!(source, "" | "all" | "session"))
        && q.q.as_deref().is_none_or(|query| query.trim().is_empty())
        && q.job_id.is_none()
        && q.learning_job.is_none()
        && q.selection_snapshot.is_none()
    {
        let kind = q.kind.as_deref().filter(|k| !k.is_empty());
        match q.status.as_deref() {
            Some("history") => {
                st.traffic
                    .recent_conflict_activity(Some(true), kind, &displayed_receipts)
            }
            Some("pending" | "proposals" | "without_proposals") | None => st
                .traffic
                .recent_conflict_activity(Some(false), kind, &displayed_receipts),
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    };
    Ok(Json(
        json!({"path_token_example":sample,"record_count":record_count,"model_count":model_count,"capture_review":capture_review,"snapshot":snapshot,"items":page,"total":total,"pending":pending,"offset":offset,"limit":limit,"sources":sources,"jobs":jobs,"editable":st.control.is_some(),"conflict_activity":conflict_activity}),
    ))
}

pub(super) fn selection_record(saved: &SavedSelection) -> Value {
    let mut record = json!(saved);
    record["created"] = json!(now_ms());
    record
}

pub(super) fn saved_selection(st: &Shared, id: &str) -> anyhow::Result<SavedSelection> {
    let saved = read(st, &format!("selection:{id}"))?
        .ok_or_else(|| anyhow::anyhow!("selection_expired"))?;
    Ok(serde_json::from_value(saved)?)
}

async fn selection(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(q): Json<Filters>,
) -> ResultJson {
    authorized(&st, &headers, true)?;
    tokio::task::spawn_blocking(move || selection_sync(st, q))
        .await
        .map_err(|e| internal(e.into()))?
}

fn selection_sync(st: Shared, q: Filters) -> ResultJson {
    let (_, items) = filtered(&st, &q).map_err(internal)?;
    let saved = SavedSelection::from_items(&items);
    let id = random_id().map_err(internal)?;
    write(
        &st,
        &format!("selection:{id}"),
        "review-selection",
        &selection_record(&saved),
    )
    .map_err(internal)?;
    let inspect: Vec<_> = items
        .iter()
        .filter(|item| item["folder_group"].is_object() || !item["structure"].is_null())
        .map(|item| &item["key"])
        .collect();
    let path_sizes: BTreeMap<_, _> = saved
        .path_targets
        .iter()
        .map(|(key, paths)| (key, paths.len()))
        .collect();
    Ok(Json(
        json!({"snapshot":id,"total":saved.keys.len(),"grouped":!saved.occurrences.is_empty(),"path_sizes":path_sizes,"inspect":inspect}),
    ))
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Selection {
    #[serde(default)]
    keys: Vec<String>,
    snapshot: Option<String>,
    #[serde(default)]
    excluded: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    prefixes: BTreeMap<String, String>,
}

impl Selection {
    pub(super) fn by_keys(keys: Vec<String>) -> Self {
        Self {
            keys,
            ..Default::default()
        }
    }

    pub(crate) fn has_explicit_selection(&self) -> bool {
        !self.keys.is_empty() || self.snapshot.is_some() || !self.excluded.is_empty()
    }

    pub(crate) fn resolve(
        &self,
        st: &Shared,
        include_occurrences: bool,
    ) -> anyhow::Result<Vec<Value>> {
        let excluded: HashSet<_> = self.excluded.iter().collect();
        let mut prefixes = self.prefixes.clone();
        let keys = match self.snapshot.as_deref() {
            Some(id) => {
                let saved = saved_selection(st, id)?;
                if include_occurrences {
                    for (key, prefix) in &saved.prefixes {
                        if !excluded.contains(key)
                            && let Some(records) = saved.occurrences.get(key)
                        {
                            for record in records {
                                prefixes.insert(record.clone(), prefix.clone());
                            }
                        }
                    }
                    saved.expanded(&excluded)
                } else {
                    saved
                        .keys
                        .into_iter()
                        .filter(|key| !excluded.contains(key))
                        .flat_map(|key| {
                            saved
                                .path_targets
                                .get(&key)
                                .cloned()
                                .unwrap_or_else(|| vec![key])
                        })
                        .collect()
                }
            }
            None => self.keys.clone(),
        };
        let mut all = items_by_keys(
            st,
            keys.iter()
                .filter(|key| !excluded.contains(key))
                .map(String::as_str),
        )?;
        let mut seen = HashSet::new();
        keys.into_iter()
            .filter(|key| !excluded.contains(key) && seen.insert(key.clone()))
            .map(|key| {
                let mut row = all
                    .remove(&key)
                    .ok_or_else(|| anyhow::anyhow!("entry_not_found"))?;
                if include_occurrences
                    && let Some(prefix) = prefixes
                        .get(&key)
                        .and_then(|p| paths::selected_prefix(&row, p))
                {
                    row["dataset_prefix"] = json!(prefix);
                }
                Ok(row)
            })
            .collect()
    }
}
