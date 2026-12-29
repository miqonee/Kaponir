//! Journal queries, decisions, automatic categorization and templates.
use super::*;
use crate::decisions::journal::{Action, Decision, Journal, automatic::Policy};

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

async fn auto_review(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<AutoReviewReq>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    let _rules = st.rule_changes.lock().await;
    st.recover_decisions().map_err(internal)?;
    let rows = Journal::locked(&st)
        .candidates(&req.ids)
        .map_err(rule_edit_error)?;
    if rows.is_empty() {
        return Ok(Json(json!({"items": [], "auto_saved": 0, "total": 0})).into_response());
    }
    let engine = st.engine();
    let (rows, results) = tokio::task::spawn_blocking(move || {
        Policy::Api
            .classify(&engine, &rows)
            .map(|results| (rows, results))
    })
    .await
    .map_err(|e| internal(e.into()))?
    .map_err(bad)?;
    let report = Journal::locked(&st)
        .classified(
            &rows,
            &results,
            Policy::Api,
            req.auto_save,
            req.auto_save_threshold,
        )
        .map_err(rule_edit_error)?;
    if report.auto_saved > 0 {
        st.train_after_rules();
    }
    Ok(
        Json(json!({"items":report.items,"auto_saved":report.auto_saved,
        "total":rows.len(),"reviewed":rows.len()}))
        .into_response(),
    )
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
