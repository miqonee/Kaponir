//! Journal queries, decisions, automatic categorization and templates.
use super::*;
use crate::decisions::{self, Effect};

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

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Decision {
    Mask,
    Keep,
    Dismiss,
}

#[derive(Deserialize)]
struct DecideReq {
    action: Decision,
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

fn selected(rows: Vec<JournalRow>, req: &DecideReq) -> Vec<JournalRow> {
    rows.into_iter()
        .filter(|r| {
            req.ids.contains(&r.id)
                || (r.status == "open"
                    && req.shape.as_ref().is_some_and(|s| *s == r.shape)
                    && req.of_kind.as_ref().is_none_or(|k| *k == r.kind))
        })
        .collect()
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
    let rows = st
        .with_vault(|_, v| Ok(v.journal(None, usize::MAX >> 1)?))
        .map_err(internal)?;
    let rows = selected(rows, &req);
    if rows.is_empty() {
        return Err(error(StatusCode::NOT_FOUND, "no matching journal entries"));
    }
    if req.action == Decision::Mask
        && rows.iter().any(|r| {
            req.kind
                .as_deref()
                .unwrap_or(&r.kind)
                .eq_ignore_ascii_case("DOM")
                && r.domain_target().is_none()
        })
    {
        return Err(bad("use_domain_rules"));
    }
    let (status, action) = match req.action {
        Decision::Mask => ("masked", Some(RuleAction::Mask)),
        Decision::Keep => ("kept", Some(RuleAction::Keep)),
        Decision::Dismiss => ("dismissed", None),
    };
    let closed = rows.len();
    let mut rows = rows;
    if let Some(action) = action {
        let ctl = control(&st)?;
        decisions::pending_rules(&mut rows, action, req.kind.as_deref(), || {
            decisions::scope_file(ctl, req.scope)
        })
        .map_err(rule_edit_error)?;
    } else {
        decisions::only_open(&mut rows, status).map_err(rule_edit_error)?;
    }
    if rows.is_empty() {
        return Ok(Json(json!({"closed":closed,"status":status})).into_response());
    }
    if req.action == Decision::Dismiss {
        let effect = Effect::journal(&rows, status).map_err(internal)?;
        st.with_vault(|_, v| effect.save(v)).map_err(internal)?;
    } else {
        let mut rules = Vec::new();
        let mut ordinary = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for row in rows {
            if req.action == Decision::Mask
                && req
                    .kind
                    .as_deref()
                    .unwrap_or(&row.kind)
                    .eq_ignore_ascii_case("DOM")
            {
                // A managed domain has its own rollback identity and decision.
                let _ = crate::review::apply_journal_domain(&st, row.id, req.scope, false)?;
            } else {
                if seen.insert(row.value.clone()) {
                    rules.push(if req.action == Decision::Mask {
                        row.mask_rule(req.kind.as_deref())
                    } else {
                        row.keep_rule()
                    });
                }
                ordinary.push(row);
            }
        }
        if !rules.is_empty() {
            let effect = Effect::journal(&ordinary, status).map_err(internal)?;
            st.decide_locked(
                req.scope,
                None,
                RuleChange::Extend {
                    rules,
                    domains: &[],
                },
                effect,
            )
            .map_err(rule_edit_error)?;
        }
        st.train_after_rules();
    }
    Ok(Json(json!({"closed": closed, "status": status})).into_response())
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
    let rows = st
        .with_vault(|_, v| Ok(v.journal(Some("open"), 500)?))
        .map_err(internal)?;
    let rows: Vec<JournalRow> = if req.ids.is_empty() {
        rows
    } else {
        rows.into_iter()
            .filter(|r| req.ids.contains(&r.id))
            .collect()
    };
    if rows.is_empty() {
        return Ok(Json(json!({"items": [], "auto_saved": 0, "total": 0})).into_response());
    }
    let engine = st.engine();
    let rows_for_cls = rows.clone();
    let classifications = tokio::task::spawn_blocking(move || {
        use kaponir_core::s1::{CandidateView, Disclosure, features};
        let lex = engine.lexicon();
        let views: Vec<CandidateView> = rows_for_cls
            .iter()
            .map(|r| {
                let cat = serde_json::from_value(json!(r.category))
                    .unwrap_or(kaponir_core::Category::Custom);
                let disc = engine
                    .s1_config()
                    .map_or(Disclosure::L0, |s| s.provider.max_disclosure());
                let disc = if cat == kaponir_core::Category::Credential {
                    Disclosure::L0
                } else {
                    disc
                };
                CandidateView {
                    features: features(&r.value, lex.is_word(&r.value)),
                    kind: r.kind.clone(),
                    category: cat,
                    recognizer: r.recognizer.clone(),
                    surface: (disc >= Disclosure::L1).then(|| r.value.clone()),
                    context: (disc >= Disclosure::L2).then(|| r.context.clone()),
                }
            })
            .collect();
        let s1 = engine
            .s1_config()
            .ok_or_else(|| anyhow::anyhow!("categorization_disabled"))?;
        let result = s1
            .provider
            .classify(&views, &kaponir_core::s1::disclosure_profile(&s1.profile))
            .map_err(|_| anyhow::anyhow!("categorization_failed"))?;
        anyhow::ensure!(
            result.len() == rows_for_cls.len(),
            "invalid_classification_response"
        );
        Ok::<_, anyhow::Error>(result)
    })
    .await
    .map_err(|e| internal(e.into()))?
    .map_err(bad)?;

    let mut items = Vec::with_capacity(rows.len());
    let mut auto_saved = 0usize;
    let mut seen_values = std::collections::HashSet::new();
    let threshold = req.auto_save_threshold.clamp(0.5, 0.99);
    let writable = st.control.is_some();

    for (r, cls) in rows.iter().zip(classifications) {
        let mut saved_this = false;
        let status = if cls.action == RuleAction::Mask {
            "masked"
        } else {
            "kept"
        };
        if req.auto_save
            && cls.source != "heuristic"
            && cls.confidence.is_finite()
            && cls.confidence > threshold
            && writable
        {
            if cls.action == RuleAction::Mask && cls.kind.eq_ignore_ascii_case("DOM") {
                saved_this =
                    crate::review::apply_journal_domain(&st, r.id, cls.scope, true).is_ok();
            } else if !seen_values.contains(&(cls.scope, r.value.clone())) {
                let rule = if cls.action == RuleAction::Mask {
                    r.mask_rule(Some(&cls.kind))
                } else {
                    r.keep_rule()
                };
                let effect = Effect::journal(std::slice::from_ref(r), status).map_err(internal)?;
                if st
                    .decide_locked(cls.scope, None, RuleChange::add(rule), effect)
                    .is_ok()
                {
                    seen_values.insert((cls.scope, r.value.clone()));
                    saved_this = true;
                }
            } else {
                let effect = Effect::journal(std::slice::from_ref(r), status).map_err(internal)?;
                saved_this = st.with_vault(|_, v| effect.save(v)).is_ok();
            }
            if saved_this {
                auto_saved += 1;
            }
        }
        items.push(json!({
            "id": r.id,
            "value": r.value,
            "sensitive": (cls.action == RuleAction::Mask),
            "action": if cls.action == RuleAction::Mask { "mask" } else { "keep" },
            "kind": cls.kind,
            "scope": cls.scope,
            "confidence": cls.confidence,
            "auto_saved": saved_this,
        }));
    }
    if auto_saved > 0 {
        st.train_after_rules();
    }
    Ok(Json(json!({
        "items": items,
        "auto_saved": auto_saved,
        "total": rows.len(),
        "reviewed": rows.len(),
    }))
    .into_response())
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
    let (re, _) = kaponir_recognizers::rules::compile_template(&req.template)
        .map_err(|e| bad(format!("template: {e}")))?;
    let re = regex::RegexBuilder::new(&format!("^(?:{re})$"))
        .case_insensitive(true)
        .build()
        .map_err(bad)?;
    let rule = Rule {
        template: Some(req.template.clone()),
        note: "kaponir ui template".into(),
        ..Rule::default()
    };
    let mut rows = st
        .with_vault(|_, v| Ok(v.journal(Some("open"), usize::MAX >> 1)?))
        .map_err(internal)?;
    rows.retain(|r| r.covered_by(|w| re.is_match(w)));
    let closed = rows.len();
    let effect = Effect::journal(&rows, "masked").map_err(internal)?;
    let file = decisions::scope_file(control(&st)?, req.scope).map_err(internal)?;
    if decisions::has_template(&file, &rule) {
        st.with_vault(|_, v| effect.save(v)).map_err(internal)?;
    } else {
        let revision = crate::RuleSet::file_revision(&file).map_err(internal)?;
        st.decide_locked(req.scope, Some(&revision), RuleChange::add(rule), effect)
            .map_err(rule_edit_error)?;
    }
    Ok(Json(json!({"closed": closed})).into_response())
}
