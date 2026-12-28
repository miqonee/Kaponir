//! Web UI: встроенная страница (без сборки фронтенда, файлы вшиты в бинарник) и её API.
//!
//! - `/ui/` — split view с click-to-mask, восстановление, разбор журнала, правила контуров;
//! - `/api/v1/ui/mask` — анализ без сохранения (живой предпросмотр) или с записью в vault;
//! - `/api/v1/journal*`, `/api/v1/rules*` — решения и правила; после изменения правил движок
//!   пересобирается без перезапуска сервера.
//!
//! Доступ тот же, что у sidecar REST: `Authorization: Bearer`, если задан `api_token`.

use axum::Router;
use axum::extract::{Json, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{delete, get, post, put};
use kaponir_core::rules::{Rule, RuleAction};
use kaponir_core::{Escape, Format, Input, Known, MaskOptions, Scope, Strategy, TokenForm};
use kaponir_vault::JournalRow;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::server::{ApiError, authorized, error, internal};
use crate::state::RuleEditError;
use crate::{RuleChange, RuleEditFields, RulePattern, Shared};

const INDEX: &str = include_str!("../assets/index.html");
static INDEX_WITHOUT_DATASET: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    let mut html = String::with_capacity(INDEX.len());
    let mut rest = INDEX;
    while let Some((before, section)) = rest.split_once("<!-- dataset -->") {
        html.push_str(before);
        rest = section
            .split_once("<!-- /dataset -->")
            .expect("dataset HTML section must close")
            .1;
    }
    html.push_str(rest);
    html
});
const APP_JS: &str = include_str!("../assets/app.js");
const APP_CSS: &str = include_str!("../assets/app.css");

pub(crate) fn routes() -> Router<Shared> {
    Router::new()
        .merge(crate::connect_packages::routes())
        .merge(crate::connect_local::routes())
        .route("/", get(|| async { Redirect::temporary("/ui/") }))
        .route("/ui", get(|| async { Redirect::permanent("/ui/") }))
        .route("/ui/", get(index))
        .route(
            "/ui/app.js",
            get(|| async { asset(APP_JS, "text/javascript; charset=utf-8") }),
        )
        .route(
            "/ui/connect-chrome.js",
            get(|| async {
                asset(
                    kaponir_connect_wizard::CHROME_SETUP_JS,
                    "text/javascript; charset=utf-8",
                )
            }),
        )
        .route(
            "/ui/kaponir-connect.js",
            get(|| async {
                asset(
                    include_str!("../assets/kaponir-connect.js"),
                    "text/javascript; charset=utf-8",
                )
            }),
        )
        .route(
            "/ui/tables.js",
            get(|| async {
                asset(
                    include_str!("../assets/tables.js"),
                    "text/javascript; charset=utf-8",
                )
            }),
        )
        .route(
            "/ui/app.css",
            get(|| async { asset(APP_CSS, "text/css; charset=utf-8") }),
        )
        .route(
            "/ui/favicon.svg",
            get(|| async { asset(include_str!("../assets/favicon.svg"), "image/svg+xml") }),
        )
        .route(
            "/ui/favicon-dark.svg",
            get(|| async { asset(include_str!("../assets/favicon-dark.svg"), "image/svg+xml") }),
        )
        .route(
            "/ui/i18n.js",
            get(|| async {
                asset(
                    include_str!("../assets/i18n.js"),
                    "text/javascript; charset=utf-8",
                )
            }),
        )
        .route(
            "/ui/charts.js",
            get(|| async {
                asset(
                    include_str!("../assets/charts.js"),
                    "text/javascript; charset=utf-8",
                )
            }),
        )
        .route(
            "/ui/panel.js",
            get(|| async {
                asset(
                    include_str!("../assets/panel.js"),
                    "text/javascript; charset=utf-8",
                )
            }),
        )
        .route(
            "/ui/s1.js",
            get(|| async {
                asset(
                    include_str!("../assets/s1.js"),
                    "text/javascript; charset=utf-8",
                )
            }),
        )
        .route(
            "/ui/locales/ru.json",
            get(|| async {
                asset(
                    include_str!("../assets/locales/ru.json"),
                    "application/json; charset=utf-8",
                )
            }),
        )
        .route(
            "/ui/locales/en.json",
            get(|| async {
                asset(
                    include_str!("../assets/locales/en.json"),
                    "application/json; charset=utf-8",
                )
            }),
        )
        .route(
            "/ui/providers.js",
            get(|| async {
                asset(
                    include_str!("../assets/providers.js"),
                    "text/javascript; charset=utf-8",
                )
            }),
        )
        .route(
            "/ui/worker.js",
            get(|| async {
                asset(
                    include_str!("../assets/worker.js"),
                    "text/javascript; charset=utf-8",
                )
            }),
        )
        .route(
            "/ui/stop-phrases.js",
            get(|| async {
                asset(
                    include_str!("../assets/stop-phrases.js"),
                    "text/javascript; charset=utf-8",
                )
            }),
        )
        .route(
            "/ui/sessions.js",
            get(|| async {
                asset(
                    include_str!("../assets/sessions.js"),
                    "text/javascript; charset=utf-8",
                )
            }),
        )
        .route(
            "/ui/updates.js",
            get(|| async {
                asset(
                    include_str!("../assets/updates.js"),
                    "text/javascript; charset=utf-8",
                )
            }),
        )
        .route("/api/v1/ui/info", get(info))
        .route(
            "/ui/help.js",
            get(|| async {
                asset(
                    include_str!("../assets/help.js"),
                    "text/javascript; charset=utf-8",
                )
            }),
        )
        .route(
            "/ui/workspace.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../assets/workspace.js"),
                )
            }),
        )
        .route(
            "/ui/review.js",
            get(|| async {
                asset(
                    include_str!("../assets/review.js"),
                    "text/javascript; charset=utf-8",
                )
            }),
        )
        .route(
            "/ui/ocr.js",
            get(|| async {
                asset(
                    include_str!("../assets/ocr.js"),
                    "text/javascript; charset=utf-8",
                )
            }),
        )
        .route(
            "/ui/documents.js",
            get(|| async {
                asset(
                    crate::documents::EDITOR_JS,
                    "text/javascript; charset=utf-8",
                )
            }),
        )
        .route(
            "/ui/documents.css",
            get(|| async { asset(crate::documents::EDITOR_CSS, "text/css; charset=utf-8") }),
        )
        .route("/api/v1/ui/events", get(ui_events))
        .route("/api/v1/ui/events/{id}", get(ui_event_by_id))
        .route(
            "/api/v1/ui/events/conversation",
            post(ui_conversation_steps),
        )
        .route(
            "/api/v1/ui/rules/audit",
            get(audit_rules).put(update_audit_rule),
        )
        .route(
            "/api/v1/ui/rules/audit/memory",
            put(update_memory_audit).delete(forget_memory_audit),
        )
        .route("/api/v1/ui/config/export", post(export_settings))
        .route("/api/v1/ui/config/import", post(import_settings))
        .route(
            "/api/v1/ui/system-prompt",
            get(get_system_prompt).put(put_system_prompt),
        )
        .route("/api/v1/ui/s1", get(get_s1).put(put_s1))
        .route("/api/v1/ui/setup", post(setup))
        .route("/api/v1/ui/setup/example", get(setup_example))
        .route("/api/v1/ui/mask", post(mask))
        .route("/api/v1/ui/restore", post(restore))
        .route("/api/v1/ui/discover", post(discover))
        .route("/api/v1/ui/discover/sessions", post(discover_sessions))
        .route("/api/v1/ui/analysis/session", post(analyze_session))
        .route("/api/v1/ui/analysis/sessions", post(analyze_sessions))
        .route("/api/v1/ui/sessions/export", get(export_sessions))
        .route("/api/v1/ui/discover/profile", get(discovery_profile))
        .route("/api/v1/ui/discover/apply", post(apply_discover))
        .route("/api/v1/journal", get(journal))
        .route("/api/v1/journal/decide", post(decide))
        .route("/api/v1/journal/auto-review", post(auto_review))
        .route("/api/v1/ui/journal/auto-review", post(auto_review))
        .route("/api/v1/journal/template", post(template))
        .route("/api/v1/ui/rule-packs", get(pack_catalog).put(toggle_pack))
        .route("/api/v1/ui/rules/preview", post(preview_rule))
        .route("/api/v1/rules", get(rules).post(add_rule))
        .route("/api/v1/ui/rules", get(rules).post(add_rule))
        .route(
            "/api/v1/ui/rules/{scope}/{index}",
            delete(remove_rule).patch(update_rule_pattern),
        )
        .route("/api/v1/ui/rules/{scope}/domains", put(set_domains))
        .route("/api/v1/ui/rules/{scope}/emails", post(email_rules))
        .route("/api/v1/rules/{scope}/emails", post(email_rules))
        .route(
            "/api/v1/rules/{scope}/{index}",
            delete(remove_rule).patch(update_rule_pattern),
        )
        .route("/api/v1/rules/{scope}/public-packs", put(set_public_packs))
        .route("/api/v1/rules/{scope}/domains", put(set_domains))
}

async fn index(State(st): State<Shared>) -> ApiResult {
    let enabled = st
        .with_vault(|_, v| crate::dataset::enabled(v))
        .map_err(internal)?;
    Ok(asset(
        if enabled {
            INDEX
        } else {
            &INDEX_WITHOUT_DATASET
        },
        "text/html; charset=utf-8",
    ))
}

pub(crate) async fn dataset_script() -> Response {
    asset(
        include_str!("../assets/dataset.js"),
        "text/javascript; charset=utf-8",
    )
}

fn asset(body: &'static str, content_type: &'static str) -> Response {
    let mut r = body.into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; \
             img-src 'self' data: blob:; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
        ),
    );
    r
}

type ApiResult = Result<Response, ApiError>;

fn control(st: &Shared) -> Result<&dyn crate::Control, ApiError> {
    st.control
        .as_deref()
        .ok_or_else(|| rule_edit_error(RuleEditError::ReadOnly))
}

fn rule_edit_error(err: RuleEditError) -> ApiError {
    match err {
        RuleEditError::ReadOnly => error(
            StatusCode::NOT_IMPLEMENTED,
            "rules are read-only on this server",
        ),
        RuleEditError::Conflict(err) => error(StatusCode::CONFLICT, err.to_string()),
        RuleEditError::Internal(err) => internal(err),
        RuleEditError::Edit(err) => bad(err),
    }
}

/// Пересобирает движок после изменения правил.
fn reload(st: &Shared) -> Result<(), ApiError> {
    st.reload_rules(control(st)?).map_err(internal)
}

fn bad(e: impl std::fmt::Display) -> ApiError {
    error(StatusCode::BAD_REQUEST, e.to_string())
}

#[derive(Deserialize)]
struct ExportSettings {
    #[serde(default)]
    include_secrets: bool,
}

async fn export_settings(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<ExportSettings>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    let bundle = control(&st)?
        .export_settings(req.include_secrets)
        .map_err(internal)?;
    let mut response = Json(bundle).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    let omitted = crate::stop_phrases::active_rule_count(&st);
    if omitted > 0 {
        response.headers_mut().insert(
            "x-kaponir-stop-phrases-omitted",
            HeaderValue::from_str(&omitted.to_string()).map_err(|e| internal(e.into()))?,
        );
    }
    Ok(response)
}

async fn import_settings(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(bundle): Json<serde_json::Value>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    let _rules = st.rule_changes.lock().await;
    // Serialize against model refresh and provider writes while replacing the registry.
    let _refresh = st.provider_refresh.lock().await;
    st.with_vault(|_, _| {
        control(&st)
            .map_err(|_| anyhow::anyhow!("settings unavailable"))?
            .import_settings(bundle)
    })
    .map_err(bad)?;
    reload(&st)?;
    st.provider_affinity
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
    Ok(Json(json!({"imported": true, "restart_required": true})).into_response())
}

#[derive(Deserialize)]
struct SystemPrompt {
    prompt: String,
}

async fn get_system_prompt(State(st): State<Shared>, headers: HeaderMap) -> ApiResult {
    authorized(&st, &headers, true)?;
    let prompt = st
        .with_vault(|_, vault| crate::system_prompt::load(vault))
        .map_err(internal)?
        .unwrap_or_default();
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"prompt": prompt})),
    )
        .into_response())
}

async fn put_system_prompt(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<SystemPrompt>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    st.with_vault(|_, vault| crate::system_prompt::save(vault, &req.prompt))
        .map_err(internal)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

// ---------- info ----------

async fn info(State(st): State<Shared>, headers: HeaderMap) -> ApiResult {
    authorized(&st, &headers, true)?;
    tokio::task::spawn_blocking(move || info_sync(st))
        .await
        .map_err(|e| internal(e.into()))?
}

fn info_sync(st: Shared) -> ApiResult {
    let engine = st.engine();
    let openai = crate::providers::saved(&st, "openai")?;
    let anthropic = crate::providers::saved(&st, "anthropic")?;
    let registry = crate::providers::registry(&st)?;
    let provider_configured = registry.connections.iter().any(|p| p.enabled)
        || (registry.managed.is_empty()
            && (st.cfg.openai_upstream != crate::ProxyConfig::default().openai_upstream
                || st.cfg.anthropic_upstream != crate::ProxyConfig::default().anthropic_upstream
                || st
                    .traffic
                    .summary_snapshot()
                    .events
                    .iter()
                    .any(|e| e.sent && e.status < 400 && e.status >= 200)));
    let stats = st.with_vault(|_, v| Ok(v.stats()?)).map_err(internal)?;
    let sets = st
        .control
        .as_ref()
        .map(|ctl| ctl.rules())
        .transpose()
        .map_err(internal)?
        .unwrap_or_default();
    let rules_count: usize = sets
        .iter()
        .map(|s| {
            s.file
                .rules
                .iter()
                .filter(|r| !r.disabled && !r.is_domain_rule())
                .count()
        })
        .sum();
    let corp_domains_count: usize = sets
        .iter()
        .map(|s| {
            s.file.corp.domains.len() + s.file.rules.iter().filter(|r| r.is_domain_rule()).count()
        })
        .sum();
    let rules = st
        .review_cache
        .rules(sets, engine.codec())
        .map_err(internal)?;
    let review_pending = crate::review::pending_count(&st, &rules).map_err(internal)?;
    let uncertain_policy = match engine.policy().uncertain {
        kaponir_core::UncertainAction::Mask => "mask",
        kaponir_core::UncertainAction::Keep => "keep",
    };
    let packs: Vec<_> = engine
        .packs()
        .iter()
        .map(|p| {
            let i = p.info();
            json!({"id": i.id, "kind": i.kind, "version": i.version, "description": i.description})
        })
        .collect();
    let m = engine.metrics();
    Ok(Json(json!({
        "version": kaponir_core::PRODUCT_VERSION,
        "official": kaponir_core::OFFICIAL_RELEASE_VERSION.is_some(),
        "update_instance": std::env::var("KAPONIR_UPDATE_INSTANCE").ok(),
        "owner": st.owner(),
        "prefix": engine.codec().prefix(),
        "packs": packs,
        "editable": st.control.is_some(),
        "modules": {"dataset": st.with_vault(|_, v| crate::dataset::enabled(v)).map_err(internal)?},
        "s1_mode": engine.s1_mode(),
        "uncertain_policy": uncertain_policy,
        "rules_count": rules_count,
        "provider_configured": provider_configured,
        "corp_domains_count": corp_domains_count,
        "unique_entities": stats.entries,
        "review_pending": review_pending,
        "api_token_required": st.cfg.api_token.is_some(),
        "ui_token_required": st.cfg.ui_token_required && st.cfg.api_token.is_some(),
        "upstreams": {
            "openai": reqwest::Url::parse(openai.as_ref().map_or(st.cfg.openai_upstream.as_str(), |p| p.base_url.as_str())).ok().and_then(|u| u.host_str().map(str::to_owned)),
            "anthropic": reqwest::Url::parse(anthropic.as_ref().map_or(st.cfg.anthropic_upstream.as_str(), |p| p.base_url.as_str())).ok().and_then(|u| u.host_str().map(str::to_owned)),
        },
        "stats": stats,
        "latency": {
            "mask": m.mask.snapshot(),
            "restore": m.restore.snapshot(),
            "s1": m.s1.snapshot(),
            "http": st.requests.snapshot(),
        },
    }))
    .into_response())
}

// ---------- events & request inspector ----------

async fn ui_events(State(st): State<Shared>, headers: HeaderMap) -> ApiResult {
    authorized(&st, &headers, true)?;
    Ok(Json(crate::review::traffic_summary(&st)).into_response())
}

#[derive(Deserialize)]
struct ConversationRequest {
    ids: Vec<u64>,
    #[serde(default)]
    previews_only: bool,
}

/// Read only the new/changed calls in the open turn. Full request histories
/// stay in the inspector. Retained detector decisions belong to their own call.
async fn ui_conversation_steps(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<ConversationRequest>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    if req.ids.len() > 32 {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "at most 32 requests per batch",
        ));
    }
    let mut steps = Vec::new();
    for id in req.ids {
        let Some(e) = st.traffic.event_by_id(id) else {
            continue;
        };
        let insp = e.inspector.unwrap_or_default();
        if req.previews_only {
            let background = insp.question_background().filter(|item| item.standalone);
            steps.push(json!({"id":id, "preview":if background.is_none() { insp.question_preview() } else { None },
                "background":background.is_some(), "background_exit":background.and_then(|item| item.blocks[0].exit_code),
                "outcome":e.outcome}));
            continue;
        }
        let mut marks = e.usage.restore_marks;
        if marks.is_empty() && insp.reply.is_none() {
            // Earlier versions recorded some restorations only as replacement items.
            marks.extend(
                e.usage
                    .masked_items
                    .iter()
                    .map(|m| kaponir_core::engine::RestoreMark {
                        token: m.token.clone(),
                        restored_utf16: m.original.encode_utf16().count(),
                    }),
            );
        }
        let reply = insp.reply.unwrap_or_else(|| {
            let mut legacy = crate::conversation::Reply::default();
            legacy.text([0, 0], &insp.raw_response, &insp.restored_response);
            legacy
        });
        steps.push(
            json!({"id":id, "outcome":e.outcome, "reply":reply, "tools":insp.tool_results,
            "restore_marks":marks, "review_items":e.usage.review_items, "images":insp.images}),
        );
    }
    Ok(Json(steps).into_response())
}

async fn ui_event_by_id(
    State(st): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    if let Some(ev) = st.traffic.event_by_id(id) {
        return Ok(Json(crate::review::event_detail(&st, ev)).into_response());
    }
    let from_vault: Option<crate::traffic::Event> = st
        .with_vault(|_, v| {
            for raw in v.load_traffic_events(200)? {
                if let Ok(ev) = serde_json::from_slice::<crate::traffic::Event>(&raw)
                    && ev.id == id
                {
                    return Ok(Some(ev));
                }
            }
            Ok(None)
        })
        .map_err(internal)?;
    match from_vault {
        Some(ev) => Ok(Json(crate::review::event_detail(&st, ev)).into_response()),
        None => Err(error(
            StatusCode::NOT_FOUND,
            format!("event #{id} not found"),
        )),
    }
}

// ---------- S1 ----------

const S1_TOKEN_SETTING: &str = "s1:http-token";

#[derive(Deserialize)]
struct S1Update {
    settings: kaponir_s1::Settings,
    /// Новый ключ. Пустое значение оставляет сохранённый ключ без изменений.
    key: Option<String>,
    #[serde(default)]
    clear_key: bool,
}

fn saved_s1_key(st: &Shared) -> Result<Option<String>, ApiError> {
    st.with_vault(|_, vault| {
        vault
            .private_setting(S1_TOKEN_SETTING)?
            .map(String::from_utf8)
            .transpose()
            .map_err(|_| anyhow::anyhow!("S1 token is not UTF-8"))
    })
    .map_err(internal)
}

fn store_s1_key(st: &Shared, key: Option<&str>) -> Result<(), ApiError> {
    st.with_vault(|_, vault| {
        if let Some(key) = key {
            vault.set_private_setting(S1_TOKEN_SETTING, key.as_bytes())?;
        } else {
            vault.delete_private_setting(S1_TOKEN_SETTING)?;
        }
        Ok(())
    })
    .map_err(internal)
}

async fn get_s1(State(st): State<Shared>, headers: HeaderMap) -> ApiResult {
    authorized(&st, &headers, true)?;
    let settings = control(&st)?.s1_settings().map_err(internal)?;
    let local_model_available = control(&st)?.s1_local_model_available().map_err(internal)?;
    let key_saved = saved_s1_key(&st)?.is_some();
    Ok(Json(json!({
        "settings": settings,
        "key_saved": key_saved,
        "local_model_available": local_model_available,
        "editable": st.control.is_some(),
        "mode": st.engine().s1_mode(),
    }))
    .into_response())
}

async fn put_s1(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<S1Update>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    let previous = control(&st)?.s1_settings().map_err(internal)?;
    let previous_key = saved_s1_key(&st)?;
    let new_key = req
        .key
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty());
    if req.clear_key && new_key.is_some() {
        return Err(bad("provide either a new S1 key or clear_key, not both"));
    }
    let validation_key = if req.clear_key {
        None
    } else {
        new_key.map(str::to_owned).or(previous_key.clone())
    };
    control(&st)?
        .set_s1(&req.settings, validation_key.as_deref())
        .map_err(bad)?;
    let effective_key = if req.clear_key {
        None
    } else {
        new_key.or(previous_key.as_deref())
    };
    if let Err(err) = store_s1_key(&st, effective_key) {
        let _ = control(&st)?.set_s1(&previous, previous_key.as_deref());
        return Err(err);
    }
    if let Err(err) = reload(&st) {
        let _ = control(&st)?.set_s1(&previous, previous_key.as_deref());
        let _ = store_s1_key(&st, previous_key.as_deref());
        let _ = reload(&st);
        return Err(err);
    }
    get_s1(State(st), headers).await
}

// ---------- mask / restore ----------

#[derive(Deserialize)]
struct AdHoc {
    value: String,
    kind: String,
}

#[derive(Deserialize)]
struct MaskReq {
    text: String,
    #[serde(default)]
    format: Format,
    #[serde(default)]
    scope: Scope,
    strategy: Option<Strategy>,
    /// «Только в этом тексте»: значения, выделенные мышкой, без правила.
    #[serde(default)]
    adhoc: Vec<AdHoc>,
    /// Записать токены в vault и спорные решения в журнал. Без него — предпросмотр,
    /// транзакция откатывается.
    #[serde(default)]
    commit: bool,
}

/// Значение «только в этом тексте» маскируется как значение из памяти сессии (форма токена
/// выбирается ядром по месту вхождения).
fn adhoc_known(a: &AdHoc, scope: Scope, strategy: Option<Strategy>) -> Option<Known> {
    let value = a.value.trim();
    let kind: String = a
        .kind
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_uppercase();
    if value.is_empty() || kind.is_empty() {
        return None;
    }
    Some(Known {
        text: value.to_string(),
        kind,
        canonical: value.to_string(),
        scope,
        strategy: strategy.unwrap_or(Strategy::Variable),
        form: TokenForm::Snake,
    })
}

async fn mask(State(st): State<Shared>, headers: HeaderMap, Json(req): Json<MaskReq>) -> ApiResult {
    authorized(&st, &headers, true)?;
    let known: Vec<Known> = req
        .adhoc
        .iter()
        .filter_map(|a| adhoc_known(a, req.scope, req.strategy))
        .collect();
    let opts = MaskOptions {
        scope: req.scope,
        owner: st.owner().to_string(),
        irreversible: false,
        strategy: req.strategy,
        journal: req.commit,
        explain: true,
        known,
    };
    let m = st
        .with_vault(|engine, vault| {
            vault.begin()?;
            match engine.mask_selected(
                &Input {
                    text: &req.text,
                    format: req.format,
                },
                &opts,
                vault,
            ) {
                Ok(m) => {
                    if req.commit {
                        vault.commit()?
                    } else {
                        vault.rollback()?
                    }
                    Ok(m)
                }
                Err(e) => {
                    let _ = vault.rollback();
                    Err(e.into())
                }
            }
        })
        .map_err(internal)?;
    Ok(Json(json!({
        "text": m.text,
        "replacements": m.replacements,
        "explain": m.explain,
        "uncertain": m.uncertain,
        "literals": m.literals,
        "committed": req.commit,
    }))
    .into_response())
}

#[derive(Deserialize)]
struct RestoreReq {
    text: String,
    #[serde(default)]
    json_escape: bool,
}

async fn restore(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<RestoreReq>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    let escape = if req.json_escape {
        Escape::Json
    } else {
        Escape::None
    };
    let r = st
        .with_vault(|engine, vault| {
            Ok(engine.restore(&req.text, &st.principal, &*vault, escape)?)
        })
        .map_err(internal)?;
    Ok(Json(
        json!({"text": r.text, "restored": r.restored, "unknown": r.unknown, "denied": r.denied}),
    )
    .into_response())
}

// ---------- discover ----------

#[derive(Deserialize)]
struct DiscoverReq {
    #[serde(default)]
    documents: Vec<kaponir_core::discover::Document>,
    #[serde(default)]
    use_s1: bool,
    #[serde(default)]
    remember: bool,
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum DiscoverAction {
    #[default]
    Mask,
    NotSensitive,
}

#[derive(Deserialize)]
struct ApplyDiscoverReq {
    #[serde(default)]
    documents: Vec<kaponir_core::discover::Document>,
    #[serde(default)]
    ids: Vec<String>,
    #[serde(default)]
    scope: Scope,
    #[serde(default)]
    saved: bool,
    #[serde(default)]
    action: DiscoverAction,
}

async fn discovery_profile(State(st): State<Shared>, headers: HeaderMap) -> ApiResult {
    authorized(&st, &headers, true)?;
    let profile = st
        .with_vault(|_, v| crate::discovery::load(v))
        .map_err(internal)?;
    let report = profile.report();
    let keys = crate::learning::document_keys(&report);
    let mut result = serde_json::to_value(report).map_err(|e| internal(e.into()))?;
    result["finding_keys"] = json!(keys);
    Ok(Json(json!({"report":result, "labels":profile.feedback.len()})).into_response())
}

async fn discover(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<DiscoverReq>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    kaponir_core::discover::validate_documents(&req.documents).map_err(bad)?;
    let engine = st.engine();
    let report = tokio::task::spawn_blocking(move || {
        kaponir_core::discover::analyze_with_options(
            &engine,
            &req.documents,
            &kaponir_core::discover::Options { use_s1: req.use_s1 },
        )
    })
    .await
    .map_err(|e| internal(e.into()))?;
    Ok(Json(discovery_result(&st, report, req.remember)?).into_response())
}

fn discovery_result(
    st: &Shared,
    report: kaponir_core::discover::Report,
    remember: bool,
) -> Result<Value, ApiError> {
    let keys = if remember {
        st.with_vault(|_, v| {
            crate::discovery::update(v, |profile| {
                profile.merge(&report).map_err(anyhow::Error::msg)?;
                crate::learning::retain_findings(v, &report, true)
            })
        })
        .map_err(bad)?
    } else {
        Vec::new()
    };
    let mut result = serde_json::to_value(report).map_err(|e| internal(e.into()))?;
    result["finding_keys"] = json!(keys);
    Ok(result)
}

async fn apply_discover(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<ApplyDiscoverReq>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    kaponir_core::discover::validate_documents(&req.documents).map_err(bad)?;
    // Client supplies IDs, never values, scores or training labels. Applying does not call S1.
    let fresh = (!req.saved).then(|| kaponir_core::discover::analyze(&st.engine(), &req.documents));
    let _guard = st.rule_changes.lock().await;
    // The profile is saved under the vault lock. Defer the engine swap until
    // after that lock is released, even if the subsequent profile save failed.
    let mut committed = None;
    let applied = st.with_vault(|_, v| {
        crate::discovery::update(v, |profile| {
            let report = fresh.as_ref().cloned().unwrap_or_else(|| profile.report());
            profile
                .decide(&report, &req.ids, req.action == DiscoverAction::Mask)
                .map_err(anyhow::Error::msg)?;
            if req.action == DiscoverAction::Mask {
                let ctl = control(&st).map_err(|_| anyhow::anyhow!("rules are read-only"))?;
                let set = ctl.rules()?.into_iter().find(|s| s.scope == req.scope);
                let revision = set.as_ref().map(crate::RuleSet::revision).transpose()?;
                let file = set.map(|s| s.file).unwrap_or_default();
                let existing = file
                    .rules
                    .into_iter()
                    .map(|r| (r.id.clone(), r))
                    .collect::<std::collections::HashMap<_, _>>();
                let mut domains = Vec::new();
                let mut additions = Vec::new();
                for suggestion in kaponir_core::discover::selected_suggestions(&report, &req.ids)
                    .map_err(anyhow::Error::msg)?
                {
                    if let Some(host) = suggestion.mask_domain().map_err(anyhow::Error::msg)? {
                        domains.push(host);
                        continue;
                    }
                    let mut rule = suggestion.mask_rule();
                    rule.id = format!("discovery-{}-{}", req.scope, suggestion.id);
                    if let Some(old) = existing.get(&rule.id) {
                        anyhow::ensure!(
                            serde_json::to_value(old)? == serde_json::to_value(&rule)?,
                            "rule_was_edited"
                        );
                    } else {
                        additions.push(rule);
                    }
                }
                if !additions.is_empty() || !domains.is_empty() {
                    committed = Some(ctl.edit_rules(
                        req.scope,
                        revision.as_deref(),
                        RuleChange::Extend {
                            rules: additions,
                            domains: &domains,
                        },
                    )?);
                }
            } else {
                let mut selected = report;
                selected.suggestions.retain(|s| req.ids.contains(&s.id));
                crate::learning::reject_document_findings(v, &selected)?;
            }
            Ok(req.ids.len())
        })
    });
    if let Some(engine) = committed {
        st.replace_engine(engine);
    }
    let applied = applied.map_err(bad)?;
    if applied > 0 && req.action == DiscoverAction::Mask {
        st.train_after_rules();
    }
    let report = if req.saved {
        st.with_vault(|_, v| Ok(crate::discovery::load(v)?.report()))
            .map_err(internal)?
    } else {
        let mut report = kaponir_core::discover::analyze(&st.engine(), &req.documents);
        report.suggestions.retain(|s| !req.ids.contains(&s.id));
        report
    };
    let keys = crate::learning::document_keys(&report);
    let mut result = serde_json::to_value(report).map_err(|e| internal(e.into()))?;
    result["finding_keys"] = json!(keys);
    Ok(Json(json!({"applied":applied,"scope":req.scope,"report":result})).into_response())
}

#[derive(Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
enum SessionTarget {
    Session(String),
    Request(u64),
}

impl SessionTarget {
    fn matches(&self, event: &crate::traffic::Event) -> bool {
        match self {
            Self::Session(id) => event.session_id.as_ref() == Some(id),
            Self::Request(id) => event.session_id.is_none() && event.id == *id,
        }
    }
}

#[derive(Deserialize, Default)]
struct DiscoverSessionsReq {
    target: Option<SessionTarget>,
    #[serde(default = "default_true")]
    use_s1: bool,
    #[serde(default = "default_true")]
    remember: bool,
}

fn default_true() -> bool {
    true
}

/// Export each retained session once, omitting histories already present in a
/// later request. Legacy events without correlation remain separate documents.
fn session_documents(
    st: &Shared,
    target: Option<&SessionTarget>,
) -> (Vec<kaponir_core::discover::Document>, bool) {
    let mut groups = std::collections::BTreeMap::<String, Vec<String>>::new();
    for ev in st.traffic.snapshot().events {
        if ev.request_kind == "session_title" || target.is_some_and(|scope| !scope.matches(&ev)) {
            continue;
        }
        if let Some(insp) = ev.inspector {
            let key = ev
                .session_id
                .unwrap_or_else(|| format!("request-{}", ev.id));
            let parts = groups.entry(key).or_default();
            for text in [insp.original_request, insp.restored_response] {
                if text.trim().is_empty() || parts.iter().any(|p| p.contains(&text)) {
                    continue;
                }
                parts.retain(|p| !text.contains(p.as_str()));
                parts.push(text);
            }
        }
    }
    let mut documents = Vec::new();
    let mut bytes = 0;
    let mut truncated = false;
    for (key, parts) in groups {
        if parts.is_empty() {
            continue;
        }
        let text = parts.join("\n\n");
        if documents.len() >= kaponir_core::discover::MAX_DOCUMENTS
            || bytes + text.len() > kaponir_core::discover::MAX_BYTES
        {
            truncated = true;
            continue;
        }
        bytes += text.len();
        documents.push(kaponir_core::discover::Document {
            name: format!("session-{key}"),
            text,
            format: Format::Auto,
            model_candidates: Vec::new(),
        });
    }
    (documents, truncated)
}
#[derive(Deserialize)]
struct AnalyzeSession {
    target: SessionTarget,
    revision: u64,
}
async fn analyze_session(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<AnalyzeSession>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    let mut events = st.traffic.snapshot().events;
    events.retain(|e| e.request_kind != "session_title" && req.target.matches(e));
    let total = events.len();
    let retained = retained_session(&st, req.target, events)?
        .ok_or_else(|| error(StatusCode::BAD_REQUEST, "session_text_unavailable"))?;
    let Json(mut result) =
        crate::learning::queue_sessions(&st, vec![retained.document], req.revision).await?;
    result["used"] = json!(retained.used);
    result["total"] = json!(total);
    result["partial"] = json!(retained.partial);
    Ok(Json(result).into_response())
}

#[derive(Deserialize)]
struct AnalyzeSessions {
    revision: u64,
}

// A configured worker submits only its configuration revision. Reconstruct
// retained sessions here, under the same authorization as a single request.
// Never export or re-import original messages through the document pipeline.
async fn analyze_sessions(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<AnalyzeSessions>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    let mut groups = std::collections::BTreeMap::<SessionTarget, Vec<_>>::new();
    for ev in st.traffic.snapshot().events {
        if ev.request_kind == "session_title" {
            continue;
        }
        let target = match &ev.session_id {
            Some(id) => SessionTarget::Session(id.clone()),
            None => SessionTarget::Request(ev.id),
        };
        groups.entry(target).or_default().push(ev);
    }
    let mut docs = Vec::new();
    let mut bytes = 0;
    let mut partial = false;
    for (target, events) in groups {
        let Some(retained) = retained_session(&st, target, events)? else {
            partial = true;
            continue;
        };
        partial |= retained.partial;
        bytes += retained.document.text.len();
        if docs.len() >= kaponir_core::discover::MAX_DOCUMENTS
            || bytes > kaponir_core::discover::MAX_BYTES
        {
            return Err(error(StatusCode::BAD_REQUEST, "session_input_too_large"));
        }
        docs.push(retained.document);
    }
    let count = docs.len();
    let Json(mut result) = crate::learning::queue_sessions(&st, docs, req.revision).await?;
    result["sessions"] = json!(count);
    result["partial"] = json!(partial);
    Ok(Json(result).into_response())
}

struct RetainedSession {
    document: kaponir_core::discover::Document,
    used: usize,
    partial: bool,
}

fn retained_session(
    st: &Shared,
    target: SessionTarget,
    mut events: Vec<crate::traffic::Event>,
) -> Result<Option<RetainedSession>, ApiError> {
    events.sort_by_key(|e| e.id);
    let total = events.len();
    let mut used = 0;
    let mut partial = false;
    let mut history = Vec::<String>::new();
    for ev in events {
        let Some(insp) = ev.inspector else {
            partial = true;
            continue;
        };
        let mut turn = Vec::new();
        let payload: Value = serde_json::from_str(&insp.masked_payload_json).unwrap_or(Value::Null);
        let messages = crate::learning::capture_messages(&payload["messages"]);
        if let Some(saved) = messages
            .as_array()
            .filter(|_| payload["messages"].is_array())
        {
            for msg in saved {
                if let (Some(role @ ("user" | "tool" | "assistant")), Some(text)) =
                    (msg["role"].as_str(), msg["content"].as_str())
                {
                    turn.push(format!("[{role}]\n{text}"));
                }
            }
        } else {
            partial = true;
            if let Some(last) = insp
                .masked_last_user_offset
                .and_then(|at| insp.masked_request.get(at..))
                .and_then(|s| s.strip_prefix("[user]\n"))
            {
                turn.push(format!("[user]\n{last}"));
            }
        }
        if !insp.raw_response.trim().is_empty() {
            partial |= insp.raw_response.contains("… [truncated]");
            turn.push(format!("[assistant]\n{}", insp.raw_response));
        } else {
            partial = true;
        }
        if turn.is_empty() {
            partial = true;
            continue;
        }
        let overlap = (0..=history.len().min(turn.len()))
            .rev()
            .find(|&n| history[history.len() - n..] == turn[..n])
            .unwrap_or(0);
        history.extend(turn.into_iter().skip(overlap));
        used += 1;
    }
    if history.is_empty() {
        return Ok(None);
    }
    let name = match target {
        SessionTarget::Session(id) => format!("session-{id}"),
        SessionTarget::Request(id) => format!("request-{id}"),
    };
    let text = history.join("\n\n");
    if text.len() > kaponir_core::discover::MAX_BYTES {
        return Err(error(StatusCode::BAD_REQUEST, "session_input_too_large"));
    }
    let doc = kaponir_core::discover::Document {
        name,
        text: crate::review::redacted_context(st, &text, ""),
        format: Format::Auto,
        model_candidates: Vec::new(),
    };
    Ok(Some(RetainedSession {
        document: doc,
        used,
        partial: partial || used < total,
    }))
}
async fn export_sessions(State(st): State<Shared>, headers: HeaderMap) -> ApiResult {
    authorized(&st, &headers, true)?;
    let (documents, truncated) = session_documents(&st, None);
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"documents":documents,"truncated":truncated})),
    )
        .into_response())
}

async fn discover_sessions(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<DiscoverSessionsReq>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    let (documents, truncated) = session_documents(&st, req.target.as_ref());
    let docs_count = documents.len();
    if documents.is_empty() {
        let report = kaponir_core::discover::Report {
            truncated,
            ..Default::default()
        };
        return Ok(
            Json(json!({"documents_analyzed": 0, "sessions_analyzed":0,"report": report}))
                .into_response(),
        );
    }
    let engine = st.engine();
    let use_s1 = req.use_s1;
    let mut report = tokio::task::spawn_blocking(move || {
        kaponir_core::discover::analyze_with_options(
            &engine,
            &documents,
            &kaponir_core::discover::Options { use_s1 },
        )
    })
    .await
    .map_err(|e| internal(e.into()))?;
    report.truncated |= truncated;
    let report = discovery_result(&st, report, req.remember)?;
    Ok(Json(
        json!({"documents_analyzed": docs_count, "sessions_analyzed":docs_count,"report": report}),
    )
    .into_response())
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
    let (status, rules_changed) = match req.action {
        Decision::Mask | Decision::Keep => {
            control(&st)?;
            let mut rules = Vec::new();
            // Одно правило на значение: одинаковые значения в разных записях не дублируются.
            let mut seen = std::collections::HashSet::new();
            for r in &rows {
                if req.action == Decision::Mask
                    && req
                        .kind
                        .as_deref()
                        .unwrap_or(&r.kind)
                        .eq_ignore_ascii_case("DOM")
                {
                    let _ = crate::review::apply_journal_domain(&st, r.id, req.scope, false)?;
                } else if seen.insert(r.value.clone()) {
                    let rule = if req.action == Decision::Mask {
                        r.mask_rule(req.kind.as_deref())
                    } else {
                        r.keep_rule()
                    };
                    rules.push(rule);
                }
            }
            if !rules.is_empty() {
                st.publish_rules(
                    req.scope,
                    None,
                    RuleChange::Extend {
                        rules,
                        domains: &[],
                    },
                )
                .map_err(rule_edit_error)?;
            }
            (
                if req.action == Decision::Mask {
                    "masked"
                } else {
                    "kept"
                },
                true,
            )
        }
        Decision::Dismiss => ("dismissed", false),
    };
    st.with_vault(|_, v| {
        for r in &rows {
            v.set_journal_status(r.id, status)?;
        }
        Ok(())
    })
    .map_err(internal)?;
    if rules_changed {
        st.train_after_rules();
    }
    Ok(Json(json!({"closed": rows.len(), "status": status})).into_response())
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
                if st.add_rule_locked(cls.scope, rule).is_ok() {
                    seen_values.insert((cls.scope, r.value.clone()));
                    saved_this = true;
                }
            } else {
                saved_this = true;
            }
            if saved_this {
                let status = if cls.action == RuleAction::Mask {
                    "masked"
                } else {
                    "kept"
                };
                let _ = st.with_vault(|_, v| Ok(v.set_journal_status(r.id, status)?));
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
    st.publish_rules(req.scope, None, RuleChange::add(rule))
        .map_err(rule_edit_error)?;
    let closed = st
        .with_vault(|_, v| {
            let mut n = 0;
            for r in v.journal(Some("open"), usize::MAX >> 1)? {
                if r.covered_by(|w| re.is_match(w)) {
                    v.set_journal_status(r.id, "masked")?;
                    n += 1;
                }
            }
            Ok(n)
        })
        .map_err(internal)?;
    Ok(Json(json!({"closed": closed})).into_response())
}

// ---------- rules ----------

fn weak_value_reason(kind: &str, value: &str) -> Option<&'static str> {
    if kaponir_core::discover::weak_business_value(kind, value) {
        Some("weak_value")
    } else if kind == "IP"
        && (value.parse::<std::net::IpAddr>().is_err() || value.replace(':', "").len() < 2)
    {
        Some("invalid_ip")
    } else {
        None
    }
}

fn memory_audit_reason(kind: &str, value: &str) -> Option<&'static str> {
    if kaponir_core::kinds::type_conflict(kind, value) {
        Some("type_format_conflict")
    } else if kind == "DOM" && value.chars().count() <= 3 {
        Some("short_domain")
    } else {
        weak_value_reason(kind, value)
    }
}

fn memory_audit_items(st: &Shared) -> anyhow::Result<(Vec<serde_json::Value>, String)> {
    let (values, ignored) = st.with_vault(|_, v| {
        let ignored: Vec<(String, String)> = v
            .private_setting(crate::state::MEMORY_AUDIT_SETTING)?
            .map(|b| serde_json::from_slice(&b))
            .transpose()?
            .unwrap_or_default();
        Ok((v.session_values(10_000)?, ignored))
    })?;
    let mut candidates = std::collections::BTreeMap::new();
    for value in values {
        if let Some(reason) = memory_audit_reason(&value.kind, &value.text) {
            candidates.insert(
                (value.kind, value.text.to_lowercase()),
                (value.text, reason, false),
            );
        }
    }
    for (kind, value) in ignored {
        let reason = memory_audit_reason(&kind, &value).unwrap_or("disabled");
        candidates.insert((kind, value.to_lowercase()), (value, reason, true));
    }
    let mut items: Vec<serde_json::Value> = candidates.into_iter().map(|((kind,_),(value,reason,disabled))| {
        let id = crate::state::memory_id(&kind, &value);
        json!({"scope":"memory","index":id,"rule":{"kind":kind,"value":value,"disabled":disabled,"note":"Память сессии · источник не сохранён"},"reason":"session_memory","detail_reason":reason})
    }).collect();
    let revision = blake3::hash(&serde_json::to_vec(&items)?)
        .to_hex()
        .to_string();
    for item in &mut items {
        item["revision"] = json!(revision);
    }
    Ok((items, revision))
}
#[derive(Deserialize)]
struct MemoryAuditSelection {
    ids: Vec<String>,
    revision: String,
}

#[derive(Deserialize)]
struct MemoryAuditReq {
    #[serde(flatten)]
    selection: MemoryAuditSelection,
    disabled: bool,
}
fn selected_memory_items(
    st: &Shared,
    req: &MemoryAuditSelection,
) -> Result<Vec<serde_json::Value>, ApiError> {
    let (items, revision) = memory_audit_items(st).map_err(internal)?;
    if req.ids.is_empty() || req.ids.len() > 10_000 {
        return Err(bad("select at least one memory value"));
    }
    let ids: std::collections::HashSet<_> =
        items.iter().filter_map(|i| i["index"].as_str()).collect();
    if req.revision != revision || req.ids.iter().any(|id| !ids.contains(id.as_str())) {
        return Err(error(
            StatusCode::CONFLICT,
            "memory changed; refresh the audit",
        ));
    }
    let selected: std::collections::HashSet<_> = req.ids.iter().map(String::as_str).collect();
    Ok(items
        .into_iter()
        .filter(|i| i["index"].as_str().is_some_and(|id| selected.contains(id)))
        .collect())
}

async fn forget_memory_audit(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<MemoryAuditSelection>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    control(&st)?;
    let _rules = st.rule_changes.lock().await;
    selected_memory_items(&st, &req)?;
    st.forget_session_memory(&req.ids.into_iter().collect())
        .map_err(internal)?;
    Ok(Json(json!({"ok":true})).into_response())
}

async fn update_memory_audit(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<MemoryAuditReq>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    control(&st)?;
    let _rules = st.rule_changes.lock().await;
    let items = selected_memory_items(&st, &req.selection)?;
    st.with_vault(|_, v| {
        let mut ignored: Vec<(String, String)> = v
            .private_setting(crate::state::MEMORY_AUDIT_SETTING)?
            .map(|b| serde_json::from_slice(&b))
            .transpose()?
            .unwrap_or_default();
        for item in &items {
            let kind = item["rule"]["kind"].as_str().unwrap_or_default();
            let value = item["rule"]["value"].as_str().unwrap_or_default();
            ignored.retain(|(k, x)| k != kind || x.to_lowercase() != value.to_lowercase());
            if req.disabled {
                ignored.push((kind.to_string(), value.to_string()));
            }
        }
        v.set_private_setting(
            crate::state::MEMORY_AUDIT_SETTING,
            &serde_json::to_vec(&ignored)?,
        )?;
        Ok(())
    })
    .map_err(internal)?;
    st.refresh_suppressed();
    drop(_rules);
    audit_rules(State(st), headers).await
}

async fn audit_rules(State(st): State<Shared>, headers: HeaderMap) -> ApiResult {
    authorized(&st, &headers, true)?;
    let mut items = Vec::new();
    for set in control(&st)?.rules().map_err(internal)? {
        let revision = set.revision().map_err(internal)?;
        for (index, rule) in set.file.rules.iter().enumerate() {
            let value = rule.value.as_deref().unwrap_or_default();
            let reason = if kaponir_core::kinds::type_conflict(&rule.kind, value) {
                "type_format_conflict"
            } else if matches!(rule.kind.as_str(), "FNAME" | "LNAME")
                && [
                    "thu", "nov", "mon", "tue", "wed", "fri", "sat", "sun", "jan", "feb", "mar",
                    "apr", "sep", "oct", "dec",
                ]
                .contains(&value.to_lowercase().as_str())
            {
                "ambiguous_calendar_name"
            } else if rule.kind == "PROJ" && rule.note.contains("paths") {
                "unconfirmed_path_project"
            } else if let Some(reason) = rule
                .value
                .as_deref()
                .and_then(|v| weak_value_reason(&rule.kind, v))
            {
                reason
            } else if rule.note.contains("auto") || rule.note.contains("discover") {
                "generated_rule"
            } else if rule.disabled {
                "disabled"
            } else {
                ""
            };
            if !reason.is_empty() {
                items.push(json!({"scope":set.scope,"index":index,"revision":revision,"rule":rule,
                    "reason":if rule.disabled { "disabled" } else { reason }, "detail_reason":reason}));
            }
        }
    }
    items.extend(memory_audit_items(&st).map_err(internal)?.0);
    Ok(Json(json!({"items":items})).into_response())
}
#[derive(Deserialize)]
struct AuditRuleReq {
    scope: Scope,
    index: Option<usize>,
    #[serde(default)]
    indices: Vec<usize>,
    revision: String,
    disabled: bool,
}
async fn update_audit_rule(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<AuditRuleReq>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    let indices = if req.indices.is_empty() {
        vec![req.index.ok_or_else(|| bad("select at least one rule"))?]
    } else {
        req.indices
    };
    if indices.len() > 10_000 {
        return Err(bad("too many selected rules"));
    }
    st.set_rules_disabled(req.scope, &indices, &req.revision, req.disabled)
        .await
        .map_err(rule_edit_error)?;
    audit_rules(State(st), headers).await
}

async fn rules(State(st): State<Shared>, headers: HeaderMap) -> ApiResult {
    authorized(&st, &headers, true)?;
    tokio::task::spawn_blocking(move || rules_sync(st))
        .await
        .map_err(|e| internal(e.into()))?
}

fn rules_sync(st: Shared) -> ApiResult {
    let _rules = st.rule_changes.blocking_lock();
    let sets = control(&st)?.rules().map_err(internal)?;
    let mut result = Vec::with_capacity(sets.len());
    for set in sets {
        let revision = set.revision().map_err(internal)?;
        let mut ordinary = Vec::new();
        let mut domain = Vec::new();
        let mut domain_hosts = Vec::new();
        for (index, rule) in set.file.rules.iter().enumerate() {
            if !rule.is_domain_rule() {
                ordinary.push(index);
            } else if rule.plain_domain().is_none() {
                domain.push(index);
                if let Some(host) = rule.domain_host() {
                    domain_hosts.push(host.to_ascii_lowercase());
                }
            }
        }
        result.push(json!({"scope":set.scope, "location":set.location, "file":set.file.into_storage(),
            "rule_indices":ordinary, "domain_indices":domain, "domain_hosts":domain_hosts,
            "public_pack_catalog":kaponir_core::rules::PublicPack::ALL.map(|id| json!({"id":id,"entries":id.entries()})),
            "revision":revision}));
    }
    Ok(Json(result).into_response())
}

async fn pack_catalog(State(st): State<Shared>, headers: HeaderMap) -> ApiResult {
    authorized(&st, &headers, true)?;
    let _guard = st.rule_changes.lock().await;
    let ctl = st.control.as_deref();
    let sets = ctl
        .map(|c| c.rules())
        .transpose()
        .map_err(internal)?
        .unwrap_or_default();
    let mut public: Vec<_> = kaponir_core::rules::PublicPack::ALL
        .into_iter()
        .filter_map(|pack| {
            let enabled = pack.enabled(sets.iter().map(|s| (s.scope, &s.file)));
            (ctl.is_some() && (!pack.legacy_effect() || enabled)).then(|| {
                json!({
                    "id": pack, "entries": pack.entries(), "enabled": enabled,
                    "legacy": pack.legacy_effect(),
                })
            })
        })
        .collect();
    let catalog = ctl
        .map(|c| c.data_packs())
        .transpose()
        .map_err(internal)?
        .flatten();
    let editable = catalog.is_some();
    if editable {
        use kaponir_core::rules::FilenameExceptions;
        let settings = FilenameExceptions::from_sets(sets.iter().map(|s| (s.scope, &s.file)));
        public.push(json!({
            "id": FilenameExceptions::KEY, "enabled": settings.enabled, "legacy": false,
            "entries": FilenameExceptions::EXTENSIONS,
            "selected": settings.extensions,
        }));
    }
    let data = catalog.unwrap_or_else(|| {
        st.engine()
            .packs()
            .iter()
            .map(|p| {
                let i = p.info();
                crate::DataPackSetting {
                    key: i.id.clone(),
                    id: i.id.clone(),
                    version: i.version.clone(),
                    description: i.description.clone(),
                    enabled: true,
                }
            })
            .collect()
    });
    Ok(Json(json!({"public":public, "data":data, "editable":editable})).into_response())
}

#[derive(Deserialize)]
struct PackSwitch {
    key: String,
    enabled: bool,
}

async fn toggle_pack(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<PackSwitch>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    let ctl = control(&st)?;
    let _guard = st.rule_changes.lock().await;
    let engine = ctl
        .toggle_pack(&req.key, req.enabled)
        .map_err(|e| rule_edit_error(RuleEditError::from_edit(e)))?;
    st.replace_engine(engine);
    Ok(Json(json!({"ok":true})).into_response())
}

#[derive(Deserialize)]
struct RulePreview {
    text: String,
    rule: Rule,
    scope: Scope,
}

async fn preview_rule(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<RulePreview>,
) -> ApiResult {
    use kaponir_core::{
        AnalyzeCtx, Recognizer,
        rules::{RuleFile, ScopedRules},
    };
    authorized(&st, &headers, true)?;
    if req.text.len() > 32768 {
        return Err(bad("sample text exceeds 32 KiB"));
    }
    let matcher = kaponir_recognizers::RulesRecognizer::new(&[ScopedRules {
        scope: req.scope,
        file: RuleFile {
            rules: vec![req.rule],
            ..Default::default()
        },
    }])
    .map_err(bad)?;
    let mut hits = Vec::new();
    matcher.analyze(
        &Input::text(&req.text),
        &AnalyzeCtx {
            codec: st.engine().codec(),
            ..AnalyzeCtx::new(st.engine().lexicon())
        },
        &mut hits,
    );
    let mut spans = hits
        .iter()
        .map(|hit| [hit.start, hit.end])
        .collect::<Vec<_>>();
    spans.sort_unstable();
    spans.dedup();
    Ok(Json(json!({"spans":spans})).into_response())
}

#[derive(Deserialize)]
struct AddRuleReq {
    scope: Scope,
    rule: Rule,
}

async fn add_rule(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<AddRuleReq>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    let mut rule = req.rule;
    let patterns = [&rule.value, &rule.template, &rule.regex]
        .iter()
        .filter(|p| p.as_ref().is_some_and(|s| !s.trim().is_empty()))
        .count();
    if patterns != 1 {
        return Err(bad("exactly one of value, template, regex is required"));
    }
    if rule.enforced && req.scope != Scope::Global {
        return Err(bad("enforced applies only to global rules"));
    }
    rule.kind = if rule.action == RuleAction::Keep {
        "KEEP".into()
    } else {
        rule.kind.trim().to_ascii_uppercase()
    };
    if rule.kind.is_empty() || !rule.kind.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(bad("kind must be latin letters and digits, e.g. SVC"));
    }
    st.add_rule(req.scope, rule)
        .await
        .map_err(rule_edit_error)?;
    Ok(Json(json!({"ok": true})).into_response())
}

#[derive(Deserialize)]
struct RuleRevisionQuery {
    revision: Option<String>,
}

async fn remove_rule(
    State(st): State<Shared>,
    headers: HeaderMap,
    Path((scope, index)): Path<(Scope, usize)>,
    Query(query): Query<RuleRevisionQuery>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    let removed = st
        .remove_rule(scope, index, query.revision.as_deref())
        .await
        .map_err(rule_edit_error)?;
    Ok(Json(json!({"removed": removed})).into_response())
}

#[derive(Deserialize)]
struct UpdateRulePatternReq {
    revision: String,
    pattern: RulePattern,
    fields: Option<RuleEditFields>,
}

async fn update_rule_pattern(
    State(st): State<Shared>,
    headers: HeaderMap,
    Path((scope, index)): Path<(Scope, usize)>,
    Json(mut req): Json<UpdateRulePatternReq>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    if let Some(fields) = &mut req.fields {
        if fields.enforced && scope != Scope::Global {
            return Err(bad("enforced applies only to global rules"));
        }
        fields.kind = if fields.action == RuleAction::Keep {
            fields.strategy = None;
            if fields.kind.trim().eq_ignore_ascii_case("DOM") {
                "DOM"
            } else {
                "KEEP"
            }
            .into()
        } else {
            fields.kind.trim().to_ascii_uppercase()
        };
        if fields.kind.is_empty()
            || !fields
                .kind
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            return Err(bad("kind must be latin letters and digits, e.g. SVC"));
        }
    }
    st.update_rule_pattern(scope, index, &req.revision, req.pattern, req.fields)
        .await
        .map_err(rule_edit_error)?;
    Ok(Json(json!({"ok": true})).into_response())
}

#[derive(Deserialize)]
struct PublicPacksReq {
    packs: Vec<kaponir_core::rules::PublicPack>,
    revision: String,
}
async fn set_public_packs(
    State(st): State<Shared>,
    headers: HeaderMap,
    Path(scope): Path<Scope>,
    Json(req): Json<PublicPacksReq>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    st.set_public_packs(scope, &req.packs, &req.revision)
        .await
        .map_err(rule_edit_error)?;
    Ok(Json(json!({"ok":true})).into_response())
}

#[derive(Deserialize)]
struct MailList {
    values: Vec<String>,
    revision: Option<String>,
    #[serde(default)]
    enforced: bool,
    preview: Option<String>,
}

async fn email_rules(
    State(st): State<Shared>,
    headers: HeaderMap,
    Path(scope): Path<Scope>,
    Json(req): Json<MailList>,
) -> ApiResult {
    use kaponir_core::rules::MatchType;
    authorized(&st, &headers, true)?;
    if req.values.is_empty() || req.values.len() > 1000 || (req.enforced && scope != Scope::Global)
    {
        return Err(bad("invalid_email_rule"));
    }
    let mut keys = std::collections::BTreeSet::new();
    for value in req.values {
        keys.insert(
            kaponir_core::mail::selector(value.trim()).ok_or_else(|| bad("invalid_email_rule"))?,
        );
    }
    let rules = keys
        .into_iter()
        .map(|value| Rule {
            match_type: MatchType::Email,
            kind: "EMAIL".into(),
            value: Some(value),
            enforced: req.enforced,
            ..Default::default()
        })
        .collect();
    if let Some(text) = req.preview {
        use kaponir_core::rules::{RuleFile, ScopedRules};
        if text.len() > 64 * 1024 {
            return Err(bad("invalid_email_rule"));
        }
        let rec = kaponir_recognizers::RulesRecognizer::new(&[ScopedRules {
            scope,
            file: RuleFile {
                rules,
                ..Default::default()
            },
        }])
        .map_err(|e| internal(e.into()))?;
        let engine = kaponir_core::Engine::builder([0; 32])
            .token_prefix(st.engine().codec().prefix().to_owned())
            .recognizer(Box::new(rec))
            .build()
            .map_err(|e| internal(e.into()))?;
        let masked = engine
            .mask(
                &kaponir_core::Input::text(&text),
                &MaskOptions::default(),
                &mut kaponir_core::MemoryVault::new(),
            )
            .map_err(|e| internal(e.into()))?;
        return Ok(
            Json(json!({"text":masked.text,"count":masked.replacements.len()})).into_response(),
        );
    }
    st.add_emails(scope, rules, req.revision.as_deref())
        .await
        .map_err(rule_edit_error)?;
    Ok(Json(json!({"ok":true})).into_response())
}

#[derive(Deserialize)]
struct DomainsReq {
    domains: Vec<String>,
}

async fn set_domains(
    State(st): State<Shared>,
    headers: HeaderMap,
    Path(scope): Path<Scope>,
    Query(query): Query<RuleRevisionQuery>,
    Json(req): Json<DomainsReq>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    st.set_corp_domains(scope, &req.domains, query.revision.as_deref())
        .await
        .map_err(rule_edit_error)?;
    Ok(Json(json!({"ok": true})).into_response())
}

/// Exercise the active rules without contacting S1 or using the persistent vault.
async fn setup_example(State(st): State<Shared>, headers: HeaderMap) -> ApiResult {
    authorized(&st, &headers, true)?;
    let source = "password: Cedar-47!Plum";
    let engine = st.engine();
    let mut vault = kaponir_core::MemoryVault::new();
    let opts = MaskOptions {
        owner: st.owner().to_string(),
        journal: false,
        ..Default::default()
    };
    let masked = engine
        .mask_without_s1(&Input::text(source), &opts, &mut vault)
        .map_err(|e| internal(e.into()))?;
    let restored = engine
        .restore(&masked.text, &st.principal, &vault, Escape::None)
        .map_err(|e| internal(e.into()))?;
    Ok(Json(json!({
        "source": source, "masked": masked.text, "restored": restored.text,
    }))
    .into_response())
}

#[derive(Deserialize)]
struct SetupReq {
    #[serde(flatten)]
    answers: kaponir_core::onboarding::Answers,
    #[serde(default)]
    apply: bool,
}

async fn setup(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<SetupReq>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    let _rules = st.rule_changes.lock().await;
    let plan = kaponir_core::onboarding::plan(&req.answers).map_err(bad)?;
    if req.apply {
        let ctl = control(&st)?;
        let sets = ctl.rules().map_err(internal)?;
        let existing = sets.iter().find(|s| s.scope == Scope::Personal);
        let revision = existing
            .map(crate::RuleSet::revision)
            .transpose()
            .map_err(internal)?;
        let mut rules = Vec::new();
        for rule in &plan.rules {
            if !existing.is_some_and(|s| {
                s.file.rules.iter().any(|r| {
                    r.action == RuleAction::Mask
                        && r.kind == rule.kind
                        && r.value
                            .as_ref()
                            .zip(rule.value.as_ref())
                            .is_some_and(|(a, b)| a.to_lowercase() == b.to_lowercase())
                })
            }) {
                rules.push(rule.clone());
            }
        }
        if !rules.is_empty() || !plan.domains.is_empty() {
            st.publish_rules(
                Scope::Personal,
                revision.as_deref(),
                RuleChange::Extend {
                    rules,
                    domains: &plan.domains,
                },
            )
            .map_err(rule_edit_error)?;
        }
    }
    Ok(Json(json!({"plan":plan,"applied":req.apply})).into_response())
}
