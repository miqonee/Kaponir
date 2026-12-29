//! Journal queries, decisions, automatic categorization and templates.
use super::*;
use crate::decisions::journal::{
    Action, Decision, Journal,
    automatic::{Policy, Report},
};

pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/v1/journal", get(journal))
        .route("/api/v1/journal/decide", post(decide))
        .route("/api/v1/journal/auto-review", post(auto_review))
        .route("/api/v1/ui/journal/auto-review", post(auto_review))
        .route("/api/v1/journal/template", post(template))
}

// ---------- journal ----------

#[derive(Deserialize)]
struct JournalQuery {
    /// open | masked | kept | dismissed | all
    status: Option<String>,
    limit: Option<usize>,
}

async fn journal(
    State(st): State<Shared>,
    headers: HeaderMap,
    Query(q): Query<JournalQuery>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    let status = q.status.unwrap_or_else(|| "open".into());
    let filter = (status != "all").then_some(status.as_str());
    let rows = st
        .with_vault(|_, v| Ok(v.journal(filter, q.limit.unwrap_or(500))?))
        .map_err(internal)?;
    Ok(Json(rows).into_response())
}

#[derive(Deserialize)]
struct DecideReq {
    action: Action,
    #[serde(default)]
    ids: Vec<i64>,
    /// Все открытые записи с этой формой (и типом, если задан `of_kind`).
    shape: Option<String>,
    of_kind: Option<String>,
    /// Тип токена для «маскировать» (по умолчанию — найденный детектором).
    kind: Option<String>,
    #[serde(default)]
    scope: Scope,
}

async fn decide(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<DecideReq>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    let _rules = st.rule_changes.lock().await;
    st.recover_decisions().map_err(internal)?;
    if req.ids.is_empty() && req.shape.is_none() {
        return Err(bad("specify journal ids or shape"));
    }
    let journal = Journal::locked(&st);
    let rows = journal
        .select(&req.ids, req.shape.as_deref(), req.of_kind.as_deref())
        .map_err(rule_edit_error)?;
    // Keep partial success for the API, but account for every explicit ID.
    let mut seen: std::collections::HashSet<_> = rows.iter().map(|r| r.id).collect();
    let missing: Vec<_> = req.ids.into_iter().filter(|id| seen.insert(*id)).collect();
    if rows.is_empty() {
        return Err(error(StatusCode::NOT_FOUND, "no matching journal entries")
            .with_details(json!({"missing_ids":missing})));
    }
    let result = journal
        .decide(
            rows,
            Decision {
                action: req.action,
                scope: req.scope,
                kind: req.kind.as_deref().filter(|_| req.action == Action::Mask),
            },
        )
        .map_err(crate::review::journal_error)?;
    if req.action != Action::Dismiss && !result.changed.is_empty() {
        st.train_after_rules();
    }
    let mut response = json!({"closed":result.closed,"status":result.status});
    if !missing.is_empty() {
        response["missing_ids"] = json!(missing);
    }
    if result.already_covered {
        response["already_covered"] = json!(true);
    }
    Ok(Json(response).into_response())
}

#[derive(Deserialize, Default)]
struct AutoReviewReq {
    #[serde(default)]
    ids: Vec<i64>,
    #[serde(default)]
    auto_save: bool,
    #[serde(default = "default_auto_save_threshold")]
    auto_save_threshold: f32,
}

fn default_auto_save_threshold() -> f32 {
    0.85
}

// External edits may not have replaced the running engine yet. Check every
// scope, because a rule in another scope can change the effective decision.
fn revisions(st: &Shared) -> anyhow::Result<Vec<(Scope, String)>> {
    let Some(ctl) = st.control.as_deref() else {
        return Ok(Vec::new());
    };
    ctl.rules()?
        .iter()
        .map(|set| Ok((set.scope, set.revision()?)))
        .collect()
}

async fn auto_review(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<AutoReviewReq>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    let (rows, engine, before) = {
        let _rules = st.rule_changes.lock().await;
        if req.auto_save {
            st.recover_decisions().map_err(internal)?;
        }
        let rows = Journal::locked(&st)
            .candidates(&req.ids)
            .map_err(rule_edit_error)?;
        let before = req
            .auto_save
            .then(|| revisions(&st))
            .transpose()
            .map_err(internal)?;
        (rows, st.engine(), before)
    };
    let mut seen: std::collections::HashSet<_> = rows.iter().map(|r| r.id).collect();
    let skipped: Vec<_> = req.ids.into_iter().filter(|id| seen.insert(*id)).collect();
    if rows.is_empty() {
        let mut response = json!({"items": [], "auto_saved": 0, "total": 0});
        if !skipped.is_empty() {
            response["skipped_ids"] = json!(skipped);
        }
        return Ok(Json(response).into_response());
    }
    // Never hold rule_changes across provider I/O.
    let (engine, rows, results) = tokio::task::spawn_blocking(move || {
        Policy::Api
            .classify(&engine, &rows)
            .map(|results| (engine, rows, results))
    })
    .await
    .map_err(|e| internal(e.into()))?
    .map_err(bad)?;
    // Planning, compilation and the SQLite commit are synchronous. Keep them
    // off the async executor, with no writer held during provider I/O.
    tokio::task::spawn_blocking(move || {
        let report = if let Some(before) = before {
            let _rules = st.rule_changes.blocking_lock();
            st.recover_decisions().map_err(internal)?;
            if !std::sync::Arc::ptr_eq(&engine, &st.engine())
                || before != revisions(&st).map_err(internal)?
            {
                return Err(error(StatusCode::CONFLICT, "rule_list_changed"));
            }
            // Effect::current also verifies each affected row inside its write transaction.
            let report = Journal::locked(&st)
                .classified(&rows, &results, Policy::Api, true, req.auto_save_threshold)
                .map_err(rule_edit_error)?;
            if report.auto_saved > 0 {
                st.train_after_rules();
            }
            report
        } else {
            Report::preview(&rows, &results, Policy::Api).map_err(rule_edit_error)?
        };
        let mut response = json!({"items":report.items,"auto_saved":report.auto_saved,
        "total":rows.len(),"reviewed":rows.len()});
        if !skipped.is_empty() {
            response["skipped_ids"] = json!(skipped);
        }
        Ok(Json(response).into_response())
    })
    .await
    .map_err(|e| internal(e.into()))?
}

#[derive(Deserialize)]
struct TemplateReq {
    template: String,
    #[serde(default)]
    scope: Scope,
}

async fn template(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<TemplateReq>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    let _rules = st.rule_changes.lock().await;
    st.recover_decisions().map_err(internal)?;
    let (closed, _) = Journal::locked(&st)
        .template(req.scope, &req.template, "kaponir ui template")
        .map_err(rule_edit_error)?;
    Ok(Json(json!({"closed": closed})).into_response())
}
