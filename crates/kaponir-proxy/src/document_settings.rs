//! Document editing policy and explicit synthetic model checks for Community.
use crate::{
    Shared, providers,
    server::{ApiError, authorized, error, internal},
};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use kaponir_documents::{
    Failure,
    settings::{CheckRequest, Draft, Settings, Target},
};
use kaponir_vault::SqliteVault;
use serde_json::Value;
use std::time::Duration;
const KEY: &str = "documents:v1";
fn read(v: &SqliteVault) -> anyhow::Result<Option<Settings>> {
    Ok(v.private_setting(KEY)?
        .map(|v| serde_json::from_slice(&v))
        .transpose()?)
}
pub(crate) fn current(st: &Shared) -> Result<Option<Settings>, ApiError> {
    st.with_vault(|_, v| read(v)).map_err(internal)
}
fn targets(st: &Shared) -> Result<Vec<Target>, ApiError> {
    let registry = providers::registry(st)?;
    let mut out = Vec::new();
    if !registry.managed.iter().any(|kind| kind == "openai") {
        out.push(Target {
            id: "default".into(),
            name: "default".into(),
            endpoint: format!(
                "{}/v1/chat/completions",
                st.cfg.openai_upstream.trim_end_matches('/')
            ),
            all_models: true,
            models: vec![],
            no_tools: vec![],
        });
    }
    for p in registry
        .connections
        .into_iter()
        .filter(|p| p.enabled && p.kind == "openai")
    {
        out.push(Target {
            id: p.id,
            name: p.name,
            endpoint: format!("{}/v1/chat/completions", p.base_url.trim_end_matches('/')),
            models: p.models,
            all_models: p.all_models,
            no_tools: vec![],
        });
    }
    Ok(out)
}
fn problem(e: Failure) -> ApiError {
    error(
        StatusCode::from_u16(e.0).unwrap_or(StatusCode::BAD_GATEWAY),
        e.1,
    )
}
fn edit(st: &Shared, h: &HeaderMap) -> Result<(), ApiError> {
    authorized(st, h, true)?;
    if st.control.is_none() {
        return Err(error(StatusCode::FORBIDDEN, "read_only"));
    }
    Ok(())
}
fn change(
    st: &Shared,
    f: impl FnOnce(Settings) -> Result<Settings, Failure>,
) -> Result<Json<Value>, ApiError> {
    let connections = targets(st)?;
    st.with_vault(|_, v| {
        let settings = match f(read(v)?.unwrap_or_default()) {
            Ok(s) => s,
            Err(e) => return Ok(Err(problem(e))),
        };
        v.set_private_setting(KEY, &serde_json::to_vec(&settings)?)?;
        Ok(Ok(Json(settings.view(&connections))))
    })
    .map_err(internal)?
}
async fn view(State(st): State<Shared>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    authorized(&st, &h, true)?;
    Ok(Json(current(&st)?.unwrap_or_default().view(&targets(&st)?)))
}
async fn save(
    State(st): State<Shared>,
    h: HeaderMap,
    Json(draft): Json<Draft>,
) -> Result<Json<Value>, ApiError> {
    edit(&st, &h)?;
    let connections = targets(&st)?;
    change(&st, |old| old.update(draft, &connections))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogRequest {
    connection: String,
}

// Unrestricted connections may have no local catalog. Fetch it only on an explicit
// request, using the same endpoint and credentials as a compatibility probe.
async fn models(
    State(st): State<Shared>,
    h: HeaderMap,
    Json(q): Json<CatalogRequest>,
) -> Result<Json<Value>, ApiError> {
    edit(&st, &h)?;
    let target = targets(&st)?
        .into_iter()
        .find(|t| t.id == q.connection && t.all_models)
        .ok_or_else(|| {
            error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_document_settings",
            )
        })?;
    let models = if target.id == "default" {
        providers::fetch_catalog(
            &st,
            st.cfg.openai_upstream.trim_end_matches('/'),
            HeaderMap::new(),
        )
        .await
    } else {
        let provider = providers::by_id(&st, &target.id)?;
        if !provider.enabled
            || provider.kind != "openai"
            || !provider.all_models
            || format!(
                "{}/v1/chat/completions",
                provider.base_url.trim_end_matches('/')
            ) != target.endpoint
        {
            return Err(error(StatusCode::CONFLICT, "document_settings_changed"));
        }
        providers::fetch_models(&st, &provider).await
    }
    .map_err(|code| error(StatusCode::BAD_GATEWAY, code))?;
    Ok(Json(
        serde_json::json!({"models":models, "endpoint":target.endpoint}),
    ))
}
async fn check(
    State(st): State<Shared>,
    h: HeaderMap,
    Json(q): Json<CheckRequest>,
) -> Result<Json<Value>, ApiError> {
    edit(&st, &h)?;
    let _guard = st
        .document_checks
        .try_lock()
        .map_err(|_| error(StatusCode::TOO_MANY_REQUESTS, "document_check_busy"))?;
    let settings = current(&st)?.unwrap_or_default();
    let probe = settings
        .probe(&q, &targets(&st)?, "community".into())
        .map_err(problem)?;
    let provider = if probe.connection == "default" {
        None
    } else {
        providers::select(&st, "openai", Some(&probe.connection), &probe.model)?
    };
    let base = provider
        .as_ref()
        .map_or(&st.cfg.openai_upstream, |p| &p.base_url);
    if format!("{}/v1/chat/completions", base.trim_end_matches('/')) != probe.endpoint {
        return Err(error(StatusCode::CONFLICT, "document_settings_changed"));
    }
    // Send only the saved connection's credential, never the browser's token or headers.
    let headers = provider.as_ref().map_or_else(HeaderMap::new, |p| {
        providers::headers(HeaderMap::new(), "openai", p)
    });
    let report = probe
        .run(|body| {
            let req = st
                .http
                .post(&probe.endpoint)
                .headers(headers.clone())
                .timeout(Duration::from_secs(20))
                .json(&body);
            async move {
                let upstream = Failure(502, "document_provider_error");
                let mut response = req.send().await.map_err(|_| upstream)?;
                if !response.status().is_success() {
                    return Err(match response.status().as_u16() {
                        401 | 403 => Failure(502, "document_provider_auth"),
                        429 => Failure(502, "document_provider_busy"),
                        _ => upstream,
                    });
                }
                if !response
                    .headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.contains("json"))
                {
                    return Err(upstream);
                }
                let mut bytes = vec![];
                while let Some(chunk) = response.chunk().await.map_err(|_| upstream)? {
                    if bytes.len() + chunk.len() > 524288 {
                        return Err(upstream);
                    }
                    bytes.extend_from_slice(&chunk);
                }
                serde_json::from_slice(&bytes).map_err(|_| Failure(502, "invalid_document_reply"))
            }
        })
        .await;
    let fresh = targets(&st)?;
    change(&st, |mut s| {
        s.probe(&q, &fresh, "community".into())?;
        s.record(&q, report)?;
        Ok(s)
    })
}
pub(crate) fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/v1/ui/documents", get(view).post(save))
        .route("/api/v1/ui/documents/models", post(models))
        .route("/api/v1/ui/documents/check", post(check))
}
