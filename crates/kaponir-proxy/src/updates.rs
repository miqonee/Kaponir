//! Community update control plane. Only the host integration can install a release.
use crate::Shared;
use crate::server::{ApiError, authorized, error};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode, header},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckMode {
    Manual,
    Startup,
    #[default]
    Hourly,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsChange {
    pub mode: Option<CheckMode>,
    pub enabled: Option<bool>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallRequest {
    version: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckRequest {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentPoll {
    pub installed: String,
    pub report: Option<AgentReport>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentReport {
    pub id: String,
    pub outcome: AgentOutcome,
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentOutcome {
    Installed,
    RolledBack,
    Failed,
    RecoveryRequired,
}

pub trait UpdateManager: Send + Sync {
    fn status(&self) -> anyhow::Result<Value>;
    fn configure(self: Arc<Self>, change: SettingsChange) -> anyhow::Result<Value>;
    fn check(self: Arc<Self>) -> anyhow::Result<Value>;
    fn install(self: Arc<Self>, version: String) -> anyhow::Result<Value>;
    fn agent_authorized(&self, token: &str) -> bool;
    fn poll(&self, agent: AgentPoll) -> anyhow::Result<Value>;
}

type Reply = Result<Json<Value>, ApiError>;

fn manager(st: &Shared) -> Result<Arc<dyn UpdateManager>, ApiError> {
    st.updates.clone().ok_or_else(|| {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Update service unavailable",
        )
    })
}

// A cross-origin website cannot drive loopback installations through an HTML form.
// All mutations additionally require JSON and do not enable CORS.
fn ui(st: &Shared, headers: &HeaderMap) -> Result<Arc<dyn UpdateManager>, ApiError> {
    authorized(st, headers, true)?;
    if let Some(origin) = headers.get(header::ORIGIN) {
        let url = origin
            .to_str()
            .ok()
            .and_then(|s| reqwest::Url::parse(s).ok());
        let host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
        if !url
            .as_ref()
            .is_some_and(|u| matches!(u.scheme(), "http" | "https") && Some(u.authority()) == host)
        {
            return Err(error(StatusCode::FORBIDDEN, "Cross-origin update request"));
        }
    }
    manager(st)
}
fn reply(result: anyhow::Result<Value>) -> Reply {
    result
        .map(Json)
        .map_err(|e| error(StatusCode::CONFLICT, e.to_string()))
}
async fn status(State(st): State<Shared>, h: HeaderMap) -> Reply {
    reply(ui(&st, &h)?.status())
}
async fn configure(
    State(st): State<Shared>,
    h: HeaderMap,
    Json(body): Json<SettingsChange>,
) -> Reply {
    reply(ui(&st, &h)?.configure(body))
}
async fn check(State(st): State<Shared>, h: HeaderMap, Json(_): Json<CheckRequest>) -> Reply {
    reply(ui(&st, &h)?.check())
}
async fn install(
    State(st): State<Shared>,
    h: HeaderMap,
    Json(body): Json<InstallRequest>,
) -> Reply {
    reply(ui(&st, &h)?.install(body.version))
}
async fn poll(State(st): State<Shared>, h: HeaderMap, Json(body): Json<AgentPoll>) -> Reply {
    let manager = manager(&st)?;
    let token = h
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "));
    if !token.is_some_and(|t| manager.agent_authorized(t)) {
        return Err(error(
            StatusCode::UNAUTHORIZED,
            "Invalid update agent credential",
        ));
    }
    reply(manager.poll(body))
}

pub(crate) fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/v1/ui/updates", get(status).put(configure))
        .route("/api/v1/ui/updates/check", post(check))
        .route("/api/v1/ui/updates/install", post(install))
        .route("/api/v1/update-agent/poll", post(poll))
        .layer(DefaultBodyLimit::max(2048))
}
