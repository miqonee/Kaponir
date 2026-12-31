//! Model settings, validation and queue transitions when switching models.
use super::*;

pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/v1/ui/analysis", get(get_analysis).put(put_analysis))
        .route(
            "/api/v1/ui/workspace/model",
            get(workspace_model).put(set_workspace_model),
        )
        .route("/api/v1/ui/model-queue", get(model_queue))
        .route(
            "/api/v1/ui/categorization",
            get(get_categorization).put(put_categorization),
        )
}

#[derive(Deserialize)]
pub(super) struct Update<T> {
    #[serde(default)]
    use_for_categorization: bool,
    queue_change: Option<QueueChange>,
    pub(super) settings: T,
    pub(super) key: Option<String>,
    pub(super) post_review_key: Option<String>,
    #[serde(default)]
    pub(super) clear_key: bool,
}
fn validate_model(model: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        kaponir_core::models::valid_local_id(model),
        "unsupported_local_model"
    );
    Ok(())
}
pub(super) fn model_url(url: &str) -> anyhow::Result<reqwest::Url> {
    let u = reqwest::Url::parse(url).map_err(|_| anyhow::anyhow!("invalid_model_url"))?;
    anyhow::ensure!(
        matches!(u.scheme(), "http" | "https")
            && u.host_str().is_some()
            && u.username().is_empty()
            && u.password().is_none()
            && u.fragment().is_none(),
        "invalid_model_url"
    );
    Ok(u)
}

// A versioned API base, the chat route and the catalog route identify the same connection.
pub(super) fn chat_base(path: &str) -> Option<&str> {
    let path = path.trim_end_matches('/');
    path.strip_suffix("/chat/completions")
        .or_else(|| path.strip_suffix("/models"))
        .or_else(|| path.ends_with("/v1").then_some(path))
}
pub(super) fn validate_analysis(s: &AnalysisSettings) -> anyhow::Result<()> {
    s.inference.validate()?;
    if let Some(profile) = &s.post_review {
        profile.validate()?;
    }
    anyhow::ensure!(
        matches!(s.chunking.discovery_mode.as_str(), "typed" | "values")
            && matches!(s.chunking.strategy.as_str(), "auto" | "paragraph")
            && s.chunking.target_input_tokens < s.inference.context_tokens
            && s.chunking.context_hint_tokens < s.inference.context_tokens
            && (1..=256).contains(&s.chunking.max_candidates)
            && (1..=1000).contains(&s.chunking.max_fragments),
        "invalid_chunk_settings"
    );
    anyhow::ensure!(
        matches!(s.provider.as_str(), "none" | "local" | "api"),
        "invalid_analysis_provider"
    );
    anyhow::ensure!(
        !s.enabled || s.provider != "none",
        "analysis_provider_required"
    );
    anyhow::ensure!((1..=10).contains(&s.parallelism), "invalid_parallelism");
    anyhow::ensure!(
        s.threshold.is_finite() && (0.0..=1.0).contains(&s.threshold),
        "invalid_threshold"
    );
    let max_timeout = if s.provider == "local" { 1800 } else { 300 };
    anyhow::ensure!(
        (1..=max_timeout).contains(&s.timeout_seconds),
        "invalid_timeout"
    );
    if s.provider == "local" {
        validate_model(&s.model)?;
    } else if s.provider == "api" {
        model_url(&s.url)?;
        anyhow::ensure!(!s.model.trim().is_empty(), "model_required");
    }
    Ok(())
}
// Older configurations stored chat models under the S1 provider.
pub(super) fn normalize_categorization(s: &mut CategorizationSettings) {
    if s.provider == "s1" && s.http.protocol == kaponir_s1::http::HttpProtocol::Openai {
        s.provider = "api".into();
    }
    if s.provider == "api" {
        s.http.protocol = kaponir_s1::http::HttpProtocol::Openai;
    }
    // Old clients may still send a research variant. New jobs always use
    // the provider's fixed field contract. A saved job retains its own metadata.
    s.scenario = Scenario::Standard.for_provider(&s.provider);
}
pub(super) fn validate_categorization(s: &CategorizationSettings) -> anyhow::Result<()> {
    anyhow::ensure!(
        s.scenario == Scenario::Standard || uses_llm(s),
        "scenario_requires_llm"
    );

    s.inference.validate()?;
    anyhow::ensure!(
        matches!(s.provider.as_str(), "none" | "local" | "api" | "s1"),
        "invalid_categorization_provider"
    );
    if s.provider == "local" {
        anyhow::ensure!(
            (1..=1_800_000).contains(&s.http.timeout_ms),
            "invalid_timeout"
        );
        validate_model(&s.model)?;
    }
    if matches!(s.provider.as_str(), "s1" | "api") {
        model_url(&s.http.url)?;
        let maximum = if s.http.protocol == kaponir_s1::http::HttpProtocol::Openai {
            300000
        } else {
            60000
        };
        anyhow::ensure!(
            (1..=maximum).contains(&s.http.timeout_ms),
            "invalid_timeout"
        );
        if s.http.protocol != kaponir_s1::http::HttpProtocol::Probabilities {
            anyhow::ensure!(
                s.http.model.as_ref().is_some_and(|m| !m.trim().is_empty()),
                "model_required"
            );
        }
    }
    Ok(())
}
pub(super) fn bad(e: anyhow::Error) -> ApiError {
    if let Some(&code) = e.downcast_ref::<DecisionError>() {
        return crate::server::decision_error(code);
    }
    if e.is::<crate::RuleEditError>() {
        return crate::server::rule_edit_error(e.downcast().expect("checked typed rule error"));
    }
    if e.is::<kaponir_core::vault::VaultError>() || e.is::<std::io::Error>() {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "learning_storage_failed");
    }
    error(StatusCode::BAD_REQUEST, safe_error(&e))
}
#[derive(Deserialize)]
struct WorkspaceModel {
    gliner_helper: Option<bool>,
    queue_change: Option<QueueChange>,
    #[serde(default)]
    use_analysis_api: bool,
    analysis_timeout: Option<u64>,
    categorization_timeout_ms: Option<u64>,
    chunking: Option<ChunkSettings>,
    model: Option<String>,
    slots: Option<usize>,
    analysis_inference: Option<InferenceSettings>,
    categorization_inference: Option<InferenceSettings>,
}
async fn workspace_model(
    AxumState(st): AxumState<Shared>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    authorized(&st, &headers, true)?;
    let settings = st.learning.snapshot();
    let previous = st
        .with_vault(|_, v| {
            Ok(v.private_setting("workspace:previous-slots")?
                .and_then(|b| serde_json::from_slice::<usize>(&b).ok()))
        })
        .map_err(internal)?;
    Ok(Json(
        json!({"analysis":source_for(&settings,"analysis").ok(),"categorization":source_for(&settings,"categorization").ok(),
        "gliner_helper":settings.analysis.gliner_helper,"slots":settings.analysis.parallelism,"analysis_enabled":settings.analysis.enabled,"previous_slots":previous}),
    ))
}
async fn set_workspace_model(
    AxumState(st): AxumState<Shared>,
    headers: HeaderMap,
    Json(change): Json<WorkspaceModel>,
) -> Result<Json<Value>, ApiError> {
    authorized(&st, &headers, true)?;
    let _guard = st.learning_changes.lock().await;
    let _rules = st.rule_changes.lock().await;
    let mut settings = st.learning.saved_settings();
    if change.use_analysis_api {
        if change.model.is_some() || settings.analysis.provider != "api" {
            return Err(bad(anyhow::anyhow!("invalid_review_source")));
        }
        settings.reset_s1_override();
    }
    if let Some(model) = change.model {
        if settings.analysis.provider == "none" && !settings.analysis.enabled {
            settings.analysis.enabled = true;
            settings.analysis.background = false;
            settings.analysis.auto_apply = false;
        }
        validate_model(&model).map_err(bad)?;
        settings.analysis.provider = "local".into();
        settings.analysis.model = model.clone();
        settings.categorization.provider = "local".into();
        settings.categorization.model = model;
        if let Some(v) = change.chunking {
            settings.analysis.chunking = v;
        }
        if let Some(v) = change.analysis_timeout {
            settings.analysis.timeout_seconds = v;
        }
        if let Some(v) = change.categorization_timeout_ms {
            settings.categorization.http.timeout_ms = v;
        }
        if let Some(v) = change.analysis_inference {
            settings.analysis.inference = v;
        }
        if let Some(v) = change.categorization_inference {
            settings.categorization.inference = v;
        }
    }
    if let Some(enabled) = change.gliner_helper {
        settings.analysis.gliner_helper = enabled;
    }
    normalize_categorization(&mut settings.categorization);
    if let Some(slots) = change.slots {
        settings.analysis.parallelism = slots;
    }
    validate_analysis(&settings.analysis).map_err(bad)?;
    validate_categorization(&settings.categorization).map_err(bad)?;
    save_settings(
        &st,
        "workspace",
        settings,
        None,
        false,
        change.queue_change.as_ref(),
        None,
    )
    .map_err(bad)?;
    workspace_model(AxumState(st.clone()), headers).await
}

async fn get_analysis(
    AxumState(st): AxumState<Shared>,
    h: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    authorized(&st, &h, true)?;
    let (saved, post_saved) = st
        .with_vault(|_, v| {
            Ok((
                key(v, "analysis")?.is_some(),
                key(v, "post-review")?.is_some(),
            ))
        })
        .map_err(internal)?;
    let snapshot = st.learning.snapshot();
    Ok(Json(
        json!({"settings":snapshot.analysis,"post_review_key_saved":post_saved,"revision":snapshot.revision,"key_saved":saved,"editable":st.control.is_some()}),
    ))
}
async fn get_categorization(
    AxumState(st): AxumState<Shared>,
    h: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    authorized(&st, &h, true)?;
    let (snapshot, saved) = st
        .with_vault(|_, v| {
            let snapshot = st.learning.snapshot();
            let saved = key(v, snapshot.key_role("categorization"))?.is_some();
            Ok((snapshot, saved))
        })
        .map_err(internal)?;
    Ok(Json(
        json!({"settings":snapshot.categorization,"revision":snapshot.revision,"key_saved":saved,
            "uses_analysis_api":snapshot.uses_analysis_api(),"editable":st.control.is_some()}),
    ))
}
#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(super) enum QueueAction {
    Transfer,
    Discard,
}
#[derive(Deserialize)]
pub(super) struct QueueChange {
    action: QueueAction,
    revision: u64,
}

pub(super) fn queue_counts(v: &SqliteVault) -> anyhow::Result<(usize, usize)> {
    Ok((
        v.app_record_count("learning-job-collecting")?
            + v.app_record_count("learning-job-queued")?
            + v.app_record_count("learning-job-running")?,
        v.app_record_count("review-job-queued")?
            + v.app_record_count("review-job-running")?
            + usize::from(!v.pending_finding_reviews(1)?.is_empty()),
    ))
}
async fn model_queue(
    AxumState(st): AxumState<Shared>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    authorized(&st, &headers, true)?;
    let (learning, review, revision) = st
        .with_vault(|_, v| {
            let (learning, review) = queue_counts(v)?;
            Ok((learning, review, st.learning.snapshot().revision))
        })
        .map_err(internal)?;
    Ok(Json(
        json!({"learning":learning,"review":review,"revision":revision}),
    ))
}
pub(super) fn switch_queue(
    v: &SqliteVault,
    settings: &Settings,
    action: QueueAction,
    review_role: Option<&str>,
    engine: &kaponir_core::Engine,
) -> anyhow::Result<()> {
    if action == QueueAction::Discard {
        v.clear_finding_reviews()?;
    } else if settings.analysis.auto_review && !v.pending_finding_reviews(1)?.is_empty() {
        automatic_review_source(settings)
            .map_err(|_| anyhow::anyhow!("transfer_model_required"))?;
    }
    for state in [JobState::Collecting, JobState::Queued, JobState::Running] {
        for mut job in list::<Job>(v, &format!("learning-job-{state}"), MAX_JOBS)? {
            if job.revision == settings.revision {
                continue;
            }
            if action == QueueAction::Transfer {
                anyhow::ensure!(
                    settings.analysis.provider != "none",
                    "transfer_model_required"
                );
                job.requeue();
                if state == JobState::Collecting {
                    job.state = JobState::Collecting;
                }
                if matches!(job.kind.as_str(), "session" | "document") {
                    let key = document_key(
                        &job.kind,
                        &job.name,
                        &job.source,
                        &settings.analysis,
                        &settings.categorization,
                        engine,
                    );
                    bind_document(v, &mut job, key)?;
                }
                job.model.clone_from(&settings.analysis.model);
                job.scenario = (job.kind == "document"
                    || !settings.analysis.background && job.kind == "turn")
                    .then_some(settings.categorization.scenario);
                job.revision = settings.revision;
                job.error.clear();
            } else {
                job.state = JobState::Cancelled;
                job.updated = now_ms();
                job.clear_input();
                job.progress = None;
                job.extracted = job_entry_count(v, &job.id)?;
            }
            store_job(v, &job)?;
        }
        for (id, bytes) in v.app_records(&format!("review-job-{state}"), i64::MAX as usize)? {
            let mut j: Value = serde_json::from_slice(&bytes)?;
            if j["revision"] == settings.revision {
                continue;
            }
            crate::review::retain_completed(v, &j, settings.revision)?;
            let next = if action == QueueAction::Transfer {
                let role = review_role
                    .or_else(|| j["source"]["role"].as_str())
                    .unwrap_or("auto");
                let source = if j["automatic"] == true {
                    automatic_review_source(settings)
                } else {
                    source_for(settings, role).or_else(|_| source_for(settings, "auto"))
                }
                .map_err(|_| anyhow::anyhow!("transfer_model_required"))?;
                j["source"] = source;
                j["revision"] = json!(settings.revision);
                j["started"] = Value::Null;
                j["last_packet_seconds"] = Value::Null;
                "queued"
            } else {
                "cancelled"
            };
            j["state"] = json!(next);
            j["active"] = json!(0);
            j["updated"] = json!(now_ms());
            put(v, &id, &format!("review-job-{next}"), &j)?;
        }
    }
    Ok(())
}

pub(super) fn save_settings(
    st: &State,
    role: &str,
    settings: Settings,
    new_key: Option<&str>,
    clear: bool,
    queue: Option<&QueueChange>,
    post_key: Option<&str>,
) -> anyhow::Result<()> {
    anyhow::ensure!(st.control.is_some(), "read_only");
    anyhow::ensure!(!(clear && new_key.is_some()), "key_and_clear_conflict");
    let mut settings = settings;
    let previous = st.learning.saved_settings();
    let previous_effective = previous.clone().effective();
    let changed_url = match role {
        "analysis" => previous.analysis.url != settings.analysis.url,
        "categorization" => previous.categorization.http.url != settings.categorization.http.url,
        _ => false,
    };
    if role == "categorization" && changed_url {
        settings.categorization.http.token_env = None;
    }
    let mut effective = settings.clone().effective();
    let review_role = match role {
        "analysis"
            if effective.categorization.provider != "s1"
                && (
                    previous.analysis.provider.as_str(),
                    &previous.analysis.model,
                    &previous.analysis.url,
                ) != (
                    settings.analysis.provider.as_str(),
                    &settings.analysis.model,
                    &settings.analysis.url,
                ) =>
        {
            Some("analysis")
        }
        "categorization"
            if previous_effective.categorization.provider != effective.categorization.provider
                || previous_effective.categorization.model != effective.categorization.model
                || previous_effective.categorization.http.url
                    != effective.categorization.http.url
                || previous_effective.categorization.http.model
                    != effective.categorization.http.model =>
        {
            Some("categorization")
        }
        _ => None,
    };
    let binding = |s: &Settings| {
        json!([
            s.analysis.provider,
            s.analysis.session_context,
            s.analysis.post_review,
            s.analysis.post_review.as_ref().map(|_| (
                s.analysis.enabled,
                s.analysis.auto_apply,
                s.analysis.threshold
            )),
            s.analysis.url,
            s.analysis.model,
            s.categorization.provider,
            s.categorization.model,
            s.categorization.http.url,
            s.categorization.http.model,
            s.categorization.http.protocol,
            s.analysis.inference,
            s.analysis.chunking,
            s.categorization.inference
        ])
    };
    settings.revision = previous.revision
        + u64::from(
            binding(&previous_effective) != binding(&effective)
                || new_key.is_some()
                || clear
                || post_key.is_some(),
        );
    effective.revision = settings.revision;
    st.with_vault(|engine, v| {
        v.begin()?;
        let result = (|| {
            if let Some(choice) = queue {
                anyhow::ensure!(
                    choice.revision == previous.revision,
                    DecisionError::QueueChoice
                );
            }
            if settings.revision != previous.revision && queue_counts(v)? != (0, 0) {
                let choice = queue.ok_or(DecisionError::QueueChoice)?;
                switch_queue(v, &effective, choice.action, review_role, engine)?;
            }
            if clear || changed_url && new_key.is_none() {
                v.delete_private_setting(&format!("learning:{role}:key"))?;
            } else if let Some(k) = new_key {
                anyhow::ensure!(!k.contains(['\n', '\r']) && k.len() <= 8192, "invalid_key");
                v.set_private_setting(&format!("learning:{role}:key"), k.as_bytes())?;
            }
            if let Some(k) = post_key.filter(|k| !k.is_empty()) {
                anyhow::ensure!(
                    settings.analysis.post_review.is_some()
                        && k.len() <= 8192
                        && k.bytes().all(|b| b.is_ascii_graphic()),
                    "invalid_key"
                );
                v.set_private_setting("learning:post-review:key", k.as_bytes())?;
            } else if post_key.is_some()
                || previous.analysis.post_review != settings.analysis.post_review
            {
                v.delete_private_setting("learning:post-review:key")?;
            }
            if role == "workspace" && settings.analysis.parallelism != previous.analysis.parallelism
            {
                v.set_private_setting(
                    "workspace:previous-slots",
                    &serde_json::to_vec(&previous.analysis.parallelism)?,
                )?;
            }
            if settings.analysis.auto_review != previous.analysis.auto_review
                || settings.analysis.review_timing != previous.analysis.review_timing
                || settings.analysis.background != previous.analysis.background
            {
                effective.analysis.sync_review_queue(v)?;
            }
            v.set_private_setting(SETTINGS, &serde_json::to_vec(&settings)?)?;
            v.commit()?;
            let revision = settings.revision;
            let automatic_review = settings.analysis.enabled && settings.analysis.auto_review;
            *st.learning
                .settings
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = settings;
            if previous.revision != revision {
                st.learning.revision_signal.send_replace(revision);
            }
            st.learning
                .automatic_review_signal
                .send_if_modified(|enabled| {
                    let changed = *enabled != automatic_review;
                    *enabled = automatic_review;
                    changed
                });
            Ok(())
        })();
        if result.is_err() {
            let _ = v.rollback();
        }
        result
    })?;
    Ok(())
}
async fn put_analysis(
    AxumState(st): AxumState<Shared>,
    h: HeaderMap,
    Json(req): Json<Update<AnalysisSettings>>,
) -> Result<Json<Value>, ApiError> {
    authorized(&st, &h, true)?;
    let _guard = st.learning_changes.lock().await;
    let _rules = st.rule_changes.lock().await;
    validate_analysis(&req.settings).map_err(bad)?;
    let mut s = st.learning.saved_settings();
    let was_enabled = s.analysis.enabled;
    s.analysis = req.settings;
    if req.use_for_categorization {
        if s.analysis.provider != "api" {
            return Err(bad(anyhow::anyhow!("invalid_review_source")));
        }
        s.reset_s1_override();
    }
    save_settings(
        &st,
        "analysis",
        s,
        req.key.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        req.clear_key,
        req.queue_change.as_ref(),
        req.post_review_key.as_deref().map(str::trim),
    )
    .map_err(bad)?;
    if was_enabled && !st.learning.snapshot().analysis.enabled {
        let _ = crate::worker::forward(&st, "/disable", Some(json!({}))).await;
    }
    get_analysis(AxumState(st.clone()), h).await
}
async fn put_categorization(
    AxumState(st): AxumState<Shared>,
    h: HeaderMap,
    Json(mut req): Json<Update<CategorizationSettings>>,
) -> Result<Json<Value>, ApiError> {
    authorized(&st, &h, true)?;
    let _guard = st.learning_changes.lock().await;
    let _rules = st.rule_changes.lock().await;
    let mut s = st.learning.saved_settings();
    if req.settings.provider == "analysis" {
        if s.analysis.provider != "api" {
            return Err(bad(anyhow::anyhow!("invalid_review_source")));
        }
        s.reset_s1_override();
        req.key = None;
        req.clear_key = false;
    } else {
        normalize_categorization(&mut req.settings);
        validate_categorization(&req.settings).map_err(bad)?;
        s.categorization = req.settings;
    }
    save_settings(
        &st,
        "categorization",
        s,
        req.key.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        req.clear_key,
        req.queue_change.as_ref(),
        None,
    )
    .map_err(bad)?;
    get_categorization(AxumState(st.clone()), h).await
}
