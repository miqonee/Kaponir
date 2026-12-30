//! HTTP: прокси Anthropic/OpenAI и sidecar REST.
//!
//! Принцип «сбой = не отправлять»: если запрос не удалось замаскировать, он не уходит
//! провайдеру. Сбой восстановления ответа не опасен — клиент получит токены вместо оригиналов.

use crate::traffic::Span;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Json, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures_util::{Stream, StreamExt};
use kaponir_core::{Escape, Format, Input, Scope, StreamRestorer};
use serde::Deserialize;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, atomic::Ordering::Relaxed};

use crate::sse::{Rewriter, SseParser};
use crate::{Shared, anthropic, openai};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Api {
    Anthropic,
    OpenAi,
    Responses,
}

impl Api {
    fn protocol(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::OpenAi => "openai",
            Self::Responses => "responses",
        }
    }
}

pub fn router(state: Shared) -> Router {
    crate::learning::start(&state);
    crate::review::start(&state);
    crate::image_protection::start_cleanup(&state);
    crate::dataset::routes(&state)
        .route("/v1/messages", post(anthropic_messages))
        .route("/v1/messages/count_tokens", post(anthropic_messages))
        .route("/v1/chat/completions", post(openai_chat))
        .route("/v1/responses", post(openai_responses))
        .route("/v1/models", get(models))
        .route("/p/{id}/v1/messages", post(anthropic_messages))
        .route("/p/{id}/v1/messages/count_tokens", post(anthropic_messages))
        .route("/p/{id}/v1/chat/completions", post(openai_chat))
        .route("/p/{id}/v1/responses", post(openai_responses))
        .route("/p/{id}/v1/models", get(models))
        .route("/api/v1/anonymize", post(api_anonymize))
        .route("/api/v1/deanonymize", post(api_deanonymize))
        .route("/api/v1/deanonymize/stream", post(api_deanonymize_stream))
        .route("/api/v1/metrics", get(crate::metrics::snapshot))
        .route("/api/v1/ui/metrics", get(crate::metrics::snapshot))
        .route("/metrics", get(crate::metrics::prometheus))
        .route("/healthz", get(|| async { "ok" }))
        .merge(crate::web::routes())
        .merge(crate::updates::routes())
        .merge(crate::stop_phrases::routes())
        .merge(crate::worker::routes())
        .merge(crate::learning::routes())
        .merge(crate::review::routes())
        .merge(crate::providers::routes())
        .merge(crate::document_settings::routes())
        .merge(crate::image_protection::routes())
        .layer(DefaultBodyLimit::max(64 << 20))
        .layer(middleware::from_fn_with_state(state.clone(), refresh_rules))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            local_panel_auth,
        ))
        .layer(middleware::from_fn_with_state(state.clone(), guard_host))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            observe_request,
        ))
        .with_state(state)
}

// Время до заголовков ответа. Для SSE это НЕ полная длительность потока.
async fn observe_request(State(st): State<Shared>, req: Request, next: Next) -> Response {
    let path = req.uri().path();
    let ui_api = path.starts_with("/api/v1/ui/");
    let observe = !matches!(path, "/api/v1/metrics" | "/api/v1/ui/metrics")
        && (path.starts_with("/api/v1/") || path.starts_with("/v1/") || path.starts_with("/p/"));
    let started = std::time::Instant::now();
    let mut response = next.run(req).await;
    if ui_api {
        // Open tabs learn about a deployment change on their next request or status poll.
        response
            .headers_mut()
            .entry(header::CACHE_CONTROL)
            .or_insert(HeaderValue::from_static("private, no-store"));
        if let Ok(enabled) = st.with_vault(|_, v| crate::dataset::enabled(v)) {
            response.headers_mut().insert(
                "x-kaponir-dataset-enabled",
                HeaderValue::from_static(if enabled { "true" } else { "false" }),
            );
        }
    }
    if observe {
        st.requests.observe(
            started.elapsed(),
            response.status().is_client_error() || response.status().is_server_error(),
        );
    }
    response
}

// This extension is installed only by serve_until from the actual listener.
#[derive(Clone, Copy)]
pub(crate) struct ListeningAddr(pub SocketAddr);

/// The panel has its own route namespace. A direct local browser may use it
/// without a login prompt only after the owner opts in at startup. Public API
/// and provider proxy routes never get an internal credential.
// Never forward a new request using a stale rule set. Keep repair, health
// and restoration endpoints accessible when an external edit is invalid.
async fn refresh_rules(State(st): State<Shared>, req: Request, next: Next) -> Response {
    let path = req.uri().path();
    let proxy = path.starts_with("/v1/") || path.starts_with("/p/");
    let reads_journal = path.starts_with("/api/v1/ui/review")
        || path.starts_with("/api/v1/journal")
        || path.starts_with("/api/v1/ui/journal")
        || path.starts_with("/api/v1/ui/learning")
        || path.starts_with("/api/v1/ui/analysis/")
        || path.starts_with("/api/v1/ui/discover");
    let uses_rules = proxy && req.method() == Method::POST
        || path == "/api/v1/anonymize"
        || path == "/api/v1/ui/mask"
        || reads_journal
        || path == "/api/v1/rules" && req.method() == Method::GET;
    if uses_rules
        && authorized(&st, req.headers(), !proxy).is_ok()
        && (st.ensure_current_rules().await.is_err()
            || reads_journal && st.ensure_current_observations().await.is_err())
    {
        return error(StatusCode::SERVICE_UNAVAILABLE, "rule_refresh_failed").into_response();
    }
    next.run(req).await
}

async fn local_panel_auth(State(st): State<Shared>, mut req: Request, next: Next) -> Response {
    let h = req.headers();
    if !st.cfg.ui_token_required
        && req.uri().path().starts_with("/api/v1/ui/")
        && !panel_requires_bearer(req.method(), req.uri().path())
        && req
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .is_some_and(|peer| peer.0.ip().is_loopback())
        && req
            .extensions()
            .get::<ListeningAddr>()
            .is_some_and(|local| {
                local.0.ip().is_loopback() && direct_panel_fetch(h, local.0.port())
            })
        && let Some(token) = st.cfg.api_token.as_deref()
        && let Ok(mut bearer) = HeaderValue::from_str(&format!("Bearer {token}"))
    {
        bearer.set_sensitive(true);
        req.headers_mut().insert(header::AUTHORIZATION, bearer);
    }
    next.run(req).await
}

fn panel_requires_bearer(method: &Method, path: &str) -> bool {
    // The local panel grant is not permission to export or change the API
    // token or to select a process environment credential for an S1 backend.
    path.starts_with("/api/v1/ui/config/")
        || (*method != Method::GET
            && matches!(
                path,
                "/api/v1/ui/s1" | "/api/v1/ui/categorization" | "/api/v1/ui/categorization/test"
            ))
}

pub(crate) fn direct_panel_fetch(h: &HeaderMap, port: u16) -> bool {
    fn one<'a>(h: &'a HeaderMap, name: &str) -> Option<&'a str> {
        let all = h.get_all(name);
        let mut v = all.iter();
        let value = v.next()?.to_str().ok()?;
        v.next().is_none().then_some(value)
    }

    if one(h, "sec-fetch-site") != Some("same-origin")
        || one(h, "sec-fetch-dest") != Some("empty")
        || h.keys().any(|name| {
            matches!(name.as_str(), "forwarded" | "via" | "x-real-ip")
                || name.as_str().starts_with("x-forwarded-")
        })
    {
        return false;
    }
    let Some(host) = one(h, "host") else {
        return false;
    };
    let Ok(authority) = host.parse::<axum::http::uri::Authority>() else {
        return false;
    };
    if authority.as_str().contains('@')
        || !loopback_host(authority.host())
        || authority.port_u16().unwrap_or(80) != port
    {
        return false;
    }
    !h.contains_key(header::ORIGIN)
        || one(h, "origin").is_some_and(|origin| origin == format!("http://{host}"))
}

/// Защита от DNS rebinding: без токена сервер доверяет только запросам на loopback-имя.
/// Иначе страница чужого сайта, чей домен перепривязан на 127.0.0.1, могла бы читать vault
/// через API восстановления.
async fn guard_host(State(st): State<Shared>, req: Request, next: Next) -> Response {
    if st.cfg.api_token.is_none()
        && let Some(host) = req.headers().get(header::HOST)
        && !host.to_str().is_ok_and(loopback_host)
    {
        return error(
            StatusCode::FORBIDDEN,
            "host is not loopback: set api_token to serve other hosts",
        )
        .into_response();
    }
    next.run(req).await
}

fn loopback_host(host: &str) -> bool {
    let name = match host.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or_default(),
        None => host.rsplit_once(':').map_or(host, |(h, _)| h),
    };
    let name = name.trim_end_matches('.').to_ascii_lowercase();
    name == "localhost"
        || name.ends_with(".localhost")
        || name == "::1"
        || name
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// HTTP-ответ создаётся только на границе Axum, а не хранится в Result::Err.
pub(crate) struct ApiError {
    pub(crate) decision: Option<kaponir_decisions::DecisionError>,
    status: StatusCode,
    message: String,
    details: Option<Value>,
}
impl ApiError {
    pub(crate) fn message(&self) -> &str {
        &self.message
    }

    pub(crate) fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut body = json!({"type": "error", "error": {
            "type": "kaponir_proxy_error", "message": self.message
        }});
        if let Some(code) = self.details.as_ref().and_then(|d| d.get("document_code")) {
            body["error"]["code"] = code.clone();
        }
        if let Some(details) = self.details {
            body["error"]["details"] = details;
        }
        (self.status, Json(body)).into_response()
    }
}

pub(crate) fn error(status: StatusCode, msg: impl Into<String>) -> ApiError {
    ApiError {
        decision: None,
        status,
        message: msg.into(),
        details: None,
    }
}

pub(crate) fn decision_error(code: kaponir_decisions::DecisionError) -> ApiError {
    use kaponir_decisions::DecisionError;
    let status = match code {
        DecisionError::RevisionConflict | DecisionError::QueueChoice => StatusCode::CONFLICT,
        DecisionError::QueueFull => StatusCode::TOO_MANY_REQUESTS,
        _ => StatusCode::BAD_REQUEST,
    };
    let mut err = error(status, code.to_string());
    err.decision = Some(code);
    err
}

pub(crate) fn internal(e: anyhow::Error) -> ApiError {
    error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
}

pub(crate) fn rule_edit_error(err: crate::RuleEditError) -> ApiError {
    use crate::RuleEditError;
    match err {
        RuleEditError::ReadOnly => error(
            StatusCode::NOT_IMPLEMENTED,
            "rules are read-only on this server",
        ),
        RuleEditError::Conflict(err) => error(StatusCode::CONFLICT, err.to_string()),
        RuleEditError::Internal(err) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            RuleEditError::internal_message(&err),
        ),
        RuleEditError::Edit(err) if err.is::<kaponir_decisions::DecisionError>() => {
            decision_error(err.downcast().expect("checked typed decision error"))
        }
        RuleEditError::Edit(err) => error(StatusCode::BAD_REQUEST, err.to_string()),
    }
}

/// API accepts the Kaponir Bearer token. Proxy routes also accept x-kaponir-token
/// for clients forwarding their own provider credential. A local Bearer token is
/// stripped before forwarding; managed routes inject the encrypted provider key.
pub(crate) fn authorized(st: &Shared, headers: &HeaderMap, api: bool) -> Result<(), ApiError> {
    let Some(expected) = &st.cfg.api_token else {
        return Ok(());
    };
    let got = if api {
        headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
    } else {
        headers
            .get("x-kaponir-token")
            .and_then(|v| v.to_str().ok())
            .or_else(|| {
                headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.strip_prefix("Bearer "))
            })
    };
    // Сравнение хешей blake3 — за постоянное время.
    match got {
        Some(g) if blake3::hash(g.as_bytes()) == blake3::hash(expected.as_bytes()) => Ok(()),
        _ => Err(error(
            StatusCode::UNAUTHORIZED,
            "missing or invalid kaponir token",
        )),
    }
}

/// Prefer explicit identifiers. OpenCode's title agent can use a different
/// model, protocol and first message from the conversation it is naming.
fn session_id(
    headers: &HeaderMap,
    opencode: Option<&str>,
    api: Api,
    body: &Value,
) -> (String, &'static str) {
    if let Some(h) = headers
        .get("x-kaponir-session")
        .and_then(|v| v.to_str().ok())
        .filter(|h| !h.is_empty())
    {
        return (named(h), "explicit");
    }
    if let Some(id) = opencode {
        return (format!("opencode:{id}"), "opencode");
    }
    if api == Api::Responses {
        return (
            inferred_session(api.protocol(), crate::responses::session_anchor(body)),
            "inferred",
        );
    }
    let first = body
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|m| {
            m.iter().find(|m| {
                !matches!(
                    m.get("role").and_then(Value::as_str),
                    Some("system" | "developer")
                )
            })
        });
    (inferred_session(api.protocol(), first), "inferred")
}

pub(crate) fn inferred_session(protocol: &str, first: Option<&Value>) -> String {
    let mut h = blake3::Hasher::new();
    h.update(protocol.as_bytes());
    h.update(b"\0");
    h.update(first.map(Value::to_string).unwrap_or_default().as_bytes());
    format!("c:{}", &h.finalize().to_hex()[..32])
}

pub(crate) fn session_tag(session: &str) -> String {
    blake3::hash(session.as_bytes()).to_hex()[..24].to_string()
}

/// Явные сессии общие для прокси и REST: шлюз может маскировать через API, а восстанавливать
/// через прокси, и наоборот.
fn named(s: &str) -> String {
    format!("s:{s}")
}

const HOP: &[&str] = &[
    "host",
    "content-length",
    "connection",
    "keep-alive",
    "proxy-connection",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "accept-encoding",
    "x-kaponir-token",
    "x-kaponir-session",
    "x-kaponir-turn",
    "x-kaponir-document-mode",
    "x-kaponir-document-range",
    "x-kaponir-document-reason",
    "x-kaponir-document-parts",
];

fn forward_headers(h: &HeaderMap) -> HeaderMap {
    let mut out = HeaderMap::new();
    for (k, v) in h {
        if !HOP.contains(&k.as_str()) {
            out.append(k.clone(), v.clone());
        }
    }
    // Тело ответа нужно читать: без сжатия.
    out.insert(
        header::ACCEPT_ENCODING,
        HeaderValue::from_static("identity"),
    );
    out
}

fn strip_local_token(st: &Shared, headers: &mut HeaderMap) {
    if let Some(expected) = &st.cfg.api_token
        && headers
            .get(header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
            .and_then(|h| h.strip_prefix("Bearer "))
            .is_some_and(|v| blake3::hash(v.as_bytes()) == blake3::hash(expected.as_bytes()))
    {
        headers.remove(header::AUTHORIZATION);
    }
}

fn response_headers(h: &HeaderMap) -> HeaderMap {
    let mut out = HeaderMap::new();
    for (k, v) in h {
        if !matches!(
            k.as_str(),
            "content-length"
                | "transfer-encoding"
                | "connection"
                | "keep-alive"
                | "content-encoding"
        ) {
            out.append(k.clone(), v.clone());
        }
    }
    out
}

fn connection_id(uri: &Uri) -> Option<&str> {
    uri.path()
        .strip_prefix("/p/")
        .and_then(|rest| rest.split_once('/'))
        .map(|(id, _)| id)
}
fn upstream_url(base: &str, uri: &Uri) -> String {
    let path = uri.path_and_query().map_or(uri.path(), |pq| pq.as_str());
    let path = if let Some(rest) = path.strip_prefix("/p/") {
        format!("/{}", rest.split_once('/').map_or("", |(_, path)| path))
    } else {
        path.to_owned()
    };
    format!("{}{path}", base.trim_end_matches('/'))
}

struct Outgoing {
    url: String,
    headers: HeaderMap,
    responses_recipient: Option<[u8; 32]>,
}
fn outgoing(
    st: &Shared,
    uri: &Uri,
    incoming: &HeaderMap,
    api: Api,
    base: &str,
    provider: Option<&crate::providers::Provider>,
) -> Outgoing {
    let url = upstream_url(provider.map_or(base, |p| p.base_url.as_str()), uri);
    let mut headers = if api == Api::Responses {
        crate::responses::forwarding_headers(incoming)
    } else {
        forward_headers(incoming)
    };
    strip_local_token(st, &mut headers);
    if let Some(p) = provider {
        headers = crate::providers::headers(headers, &p.kind, p);
    }
    let responses_recipient = (api == Api::Responses)
        .then(|| crate::responses::recipient_key(&url, provider.map(|p| p.id.as_str()), &headers));
    Outgoing {
        url,
        headers,
        responses_recipient,
    }
}
fn respond(status: StatusCode, headers: HeaderMap, body: Body) -> Response {
    let mut r = Response::new(body);
    *r.status_mut() = status;
    *r.headers_mut() = headers;
    r
}

// Read the transport addresses from the actual connection. Host and forwarded
// headers by themselves cannot establish that a chat client is on this machine.
#[derive(Clone)]
struct ProxyRoute {
    uri: Uri,
    sockets: Option<(SocketAddr, SocketAddr)>,
}

impl<S: Send + Sync> axum::extract::FromRequestParts<S> for ProxyRoute {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _: &S,
    ) -> Result<Self, Self::Rejection> {
        let sockets = parts
            .extensions
            .get::<ListeningAddr>()
            .zip(parts.extensions.get::<ConnectInfo<SocketAddr>>())
            .map(|(listener, peer)| (listener.0, peer.0));
        Ok(Self {
            uri: parts.uri.clone(),
            sockets,
        })
    }
}

async fn anthropic_messages(
    State(st): State<Shared>,
    route: ProxyRoute,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    proxy(st, Api::Anthropic, route, headers, body)
        .await
        .unwrap_or_else(IntoResponse::into_response)
}

async fn openai_chat(
    State(st): State<Shared>,
    route: ProxyRoute,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    proxy(st, Api::OpenAi, route, headers, body)
        .await
        .unwrap_or_else(IntoResponse::into_response)
}

async fn openai_responses(
    State(st): State<Shared>,
    route: ProxyRoute,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    proxy(st, Api::Responses, route, headers, body)
        .await
        .unwrap_or_else(IntoResponse::into_response)
}
async fn proxy(
    st: Shared,
    api: Api,
    route: ProxyRoute,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let span = Span::new(st.traffic.clone(), api.protocol());
    let result = proxy_request(st, api, route, headers, body, span.clone()).await;
    span.status.store(
        match &result {
            Ok(r) => r.status().as_u16(),
            Err(e) => e.status.as_u16(),
        },
        Relaxed,
    );
    if !span.streaming.load(Relaxed) {
        span.finish();
    }
    result
}

fn document_error(failure: crate::documents::Failure) -> ApiError {
    error(
        StatusCode::from_u16(failure.0).unwrap_or(StatusCode::BAD_GATEWAY),
        failure.message(),
    )
    .with_details(json!({"document_code":failure.1}))
}

async fn proxy_request(
    st: Shared,
    api: Api,
    route: ProxyRoute,
    headers: HeaderMap,
    body: Bytes,
    span: Arc<Span>,
) -> Result<Response, ApiError> {
    authorized(&st, &headers, false)?;
    let mut json: Value = serde_json::from_slice(&body).map_err(|e| {
        span.set_error(
            "",
            Some(400),
            "bad_request",
            format!("request body is not JSON: {e}"),
        );
        error(
            StatusCode::BAD_REQUEST,
            format!("request body is not JSON: {e}"),
        )
    })?;
    drop(body);
    let settings = if crate::documents::requested_with(&headers, &json, true) {
        crate::document_settings::current(&st)?
    } else {
        None
    };
    let enabled = settings.as_ref().is_some_and(|s| s.mode != "disabled");
    let mut document = if enabled || crate::documents::requested(&headers, &json) {
        if api != Api::OpenAi || route.uri.query().is_some() {
            return Err(error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unsupported_document_request",
            ));
        }
        Some(
            crate::documents::Job::open_managed(&headers, &mut json, settings, "community")
                .await
                .map_err(document_error)?,
        )
    } else {
        None
    };
    let mut headers = headers;
    // Keep the original user instruction and history, never the previous wire
    // request. Every part must pass the normal mask, stop and route checks.
    while let Some(next) = document
        .as_mut()
        .and_then(crate::documents::Job::continuation)
    {
        if !headers.contains_key("x-kaponir-session") {
            headers.insert(
                "x-kaponir-session",
                HeaderValue::from_str(&format!("document-{}", span.id))
                    .map_err(|e| internal(e.into()))?,
            );
        }
        let response = proxy_part(
            st.clone(),
            api,
            route.clone(),
            headers.clone(),
            json.clone(),
            span.clone(),
            document.take(),
        )
        .await?;
        if !response.status().is_success() {
            return Ok(response);
        }
        let job = next.resume(&mut json).map_err(document_error)?;
        if crate::document_settings::current(&st)?
            .as_ref()
            .map(|s| s.revision)
            != job.revision()
        {
            return Err(document_error(crate::documents::Failure(
                409,
                "document_settings_changed",
            )));
        }
        document = Some(job);
    }
    proxy_part(st, api, route, headers, json, span, document).await
}

mod connect_install;
mod connect_reply;

async fn proxy_part(
    st: Shared,
    api: Api,
    route: ProxyRoute,
    headers: HeaderMap,
    mut json: Value,
    span: Arc<Span>,
    mut document: Option<crate::documents::Job>,
) -> Result<Response, ApiError> {
    let ProxyRoute { uri, sockets } = route;
    if api == Api::Responses {
        if uri.query().is_some() {
            return Err(error(
                StatusCode::BAD_REQUEST,
                "Query parameters are unsupported on /v1/responses",
            ));
        }
        crate::responses::normalize(&mut json).map_err(|e| {
            span.set_error("", Some(400), "unsupported_responses_input", e.0);
            error(StatusCode::BAD_REQUEST, e.0)
        })?;
    }
    *span
        .model
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = json
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let client = crate::opencode::client(&headers, &json);
    let count_tokens = uri.path().ends_with("count_tokens");
    let naming = crate::opencode::title_request(&json, client.known);
    let title_call = naming.is_some();
    *span
        .request_kind
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = if count_tokens {
        "count_tokens"
    } else if title_call {
        "session_title"
    } else {
        "completion"
    }
    .into();
    // Responses has already normalized wire items into role-typed messages.
    // Apply the same policy before inspector retention, OCR or routing.
    if let Some(response) = crate::stop_phrases::gate(&st, &span, &json, api) {
        return Ok(response);
    }
    if document.is_none()
        && !title_call
        && !count_tokens
        && let Some(text) = connect_reply::last_user(&json, api)
        && let Some(step) = connect_install::parse(&json, text)
    {
        let help = step.answer(&st, &headers, sockets).await;
        return Ok(connect_reply::reply(api, &json, &help));
    }
    // A client can replay local assistant messages as history on its next
    // normal model call. Keep workstation diagnostics out of that call.
    connect_install::redact_history(&mut json);
    let original = (document.is_none() && span.retain_inspector_text())
        .then(|| crate::conversation::Transcript::capture(&json));
    let (session, source) = session_id(&headers, client.id, api, &json);
    let (session, source) = if api == Api::Responses
        && source == "inferred"
        && crate::responses::session_anchor(&json).is_none()
    {
        (format!("unlinked-responses:{}", span.id), "unlinked")
    } else if client.isolate && source != "explicit" {
        // An affinity ID can be shared by the entire family. A child without
        // its own ID must not inherit another chat's identity or memory.
        (format!("unlinked-opencode:{}", span.id), "unlinked")
    } else {
        (session, source)
    };
    let has_start = json
        .get("messages")
        .and_then(Value::as_array)
        .is_some_and(|ms| {
            ms.iter().any(|m| {
                !matches!(
                    m.get("role").and_then(Value::as_str),
                    Some("system" | "developer")
                )
            })
        });
    // A headerless title can name the same inferred question, but its masking
    // memory stays isolated from the real conversation.
    let tag = match (source, naming) {
        ("inferred", Some(crate::opencode::TitleRequest::WrappedFirst(first))) => {
            Some(session_tag(&inferred_session(api.protocol(), Some(&first))))
        }
        ("inferred", Some(crate::opencode::TitleRequest::NeedsId)) => None,
        ("inferred", None) if !has_start => None,
        _ => Some(session_tag(&session)),
    };
    let capture_title = title_call && !count_tokens && tag.is_some();
    let session = if title_call && source == "inferred" {
        format!("title-request:{}", span.id)
    } else {
        session
    };
    // Policies can change while an agent is running. Correlate the original
    // structured question so a newly learned mask cannot start a second turn.
    let invalid_command = |e: &crate::chat_commands::Invalid| {
        span.set_error("", Some(400), "invalid_chat_command", e.0);
        error(StatusCode::BAD_REQUEST, e.0)
    };
    // Keep private matching anchored to the client input, not the text
    // remaining after a directive was stripped by Request::read.
    let check_repeat = api == Api::OpenAi && document.is_none() && !title_call && !count_tokens;
    let original_plain = (check_repeat && st.learning.enabled())
        .then(|| crate::review::remember::plain_user(&json).map(str::to_owned))
        .flatten();
    let remembered_input = check_repeat
        .then(|| crate::review::remember::capture(&st, &json, &span))
        .flatten();
    let commands = crate::chat_commands::Request::read(
        tag.as_deref().unwrap_or(&session),
        &mut json,
        headers.get("x-kaponir-turn").and_then(|v| v.to_str().ok()),
        title_call,
    )
    .map_err(|e| invalid_command(&e))?;
    if !title_call && tag.is_some() {
        *span
            .turn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = commands.turn.clone();
    }
    let image_session = tag
        .clone()
        .unwrap_or_else(|| format!("request-{}", span.id));
    if let Some(tag) = tag {
        *span
            .session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(crate::traffic::SessionInfo {
                tag,
                source: source.into(),
                opencode: if source == "explicit" {
                    None
                } else {
                    client.evidence
                },
            });
    }
    let has_images = match crate::image_protection::protect(
        &st,
        &mut json,
        &span,
        &image_session,
        original.as_ref(),
    )
    .await
    {
        Ok(found) => found,
        Err(failure) => {
            let e = failure.api();
            span.set_error("", Some(e.status.as_u16()), "image_protection", e.message());
            return Err(e);
        }
    };
    let hint = st
        .cfg
        .system_hint
        .then(|| crate::system_hint(st.engine().codec().prefix()));
    let base = match api {
        Api::Anthropic => &st.cfg.anthropic_upstream,
        Api::OpenAi | Api::Responses => &st.cfg.openai_upstream,
    };
    let kind = if api == Api::Responses {
        "openai"
    } else {
        api.protocol()
    };
    // No outbound model refresh on a potentially rejected Responses request.
    if api != Api::Responses {
        crate::providers::refresh(&st, connection_id(&uri), false).await?;
    }

    let model = json
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let mut attempted = Vec::new();
    let mut provider = crate::providers::select_for_session(
        &st,
        kind,
        connection_id(&uri),
        &model,
        &session,
        &attempted,
        None,
    )?;
    let mut target = outgoing(&st, &uri, &headers, api, base, provider.as_ref());
    let recipient = target.responses_recipient.map_or_else(
        || crate::chat_commands::recipient(kind, base, provider.as_ref()),
        |key| blake3::Hash::from(key).to_hex().to_string(),
    );
    let chat = crate::chat_commands::namespace(&session, st.owner(), &headers);
    let id_scope = target
        .responses_recipient
        .as_ref()
        .map(|key| crate::responses::id_scope(&chat, key));
    let exact_plain_user = !has_images
        && original_plain
            .as_deref()
            .is_some_and(|original| crate::review::remember::plain_user(&json) == Some(original));
    let mut learning =
        (document.is_none() && !title_call && !count_tokens && st.learning.enabled())
            .then(|| {
                json.get("messages").map(|_| {
                    let mut capture = crate::learning::question::for_analysis(
                        &json,
                        st.learning.snapshot().analysis.background,
                    );
                    if exact_plain_user {
                        capture.record_plain_user();
                    }
                    capture
                })
            })
            .flatten();
    let mask_started = std::time::Instant::now();
    let (disclosed, usage) = st
        .with_mask_usage(&session, &span, |cx| {
            cx.configure_commands(
                &commands,
                &chat,
                &recipient,
                matches!(source, "inferred" | "unlinked"),
                title_call || count_tokens,
            )?;
            if api == Api::Responses {
                cx.responses_evidence = Some(Default::default());
            }
            if let Some(capture) = &mut learning {
                capture.commands = cx.commands.clone();
            }
            let mut mask = |cx: &mut crate::state::Cx<'_>, hint: Option<&str>| match api {
                Api::Anthropic => anthropic::mask_request(&mut json, cx, hint),
                Api::OpenAi => openai::mask_request(&mut json, cx, hint),
                Api::Responses => crate::responses::mask_request(
                    &mut json,
                    cx,
                    hint,
                    id_scope.as_ref().expect("Responses target"),
                ),
            };
            let system_prompt = if title_call {
                None
            } else {
                cx.system_prompt()?
            };
            if cx.commands.has_open() {
                cx.screening = true;
                mask(cx, None)?;
                if let Some(prompt) = &system_prompt {
                    cx.mask(prompt)?;
                }
                cx.screening = false;
            }
            let mut instructions = hint.unwrap_or_default();
            if let Some(prompt) = system_prompt {
                if !instructions.is_empty() {
                    instructions.push_str("\n\n");
                }
                if api == Api::Responses {
                    instructions.push_str(&prompt);
                } else {
                    instructions.push_str(&cx.mask(&prompt)?);
                }
            }
            let instructions = (!instructions.is_empty()).then_some(instructions.as_str());
            mask(cx, instructions)?;
            if api == Api::Responses {
                crate::responses::validate_egress(&json, &target.headers, cx)?;
            }
            Ok(cx.disclosed)
        })
        .map_err(|e| {
            if let Some(e) = e.downcast_ref::<crate::chat_commands::Invalid>() {
                return invalid_command(e);
            }
            if let Some(failure) = e.downcast_ref::<crate::responses::Unsupported>() {
                span.set_error("", Some(422), "unsafe_responses_field", failure.0);
                return error(StatusCode::UNPROCESSABLE_ENTITY, failure.0);
            }
            if e.is::<crate::inline_file::Unreadable>() {
                span.set_error("", Some(422), "unreadable_attachment", e.to_string());
                return error(StatusCode::UNPROCESSABLE_ENTITY, e.to_string());
            }
            span.set_error("", Some(500), "mask_failed", format!("{e:#}"));
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("masking failed, request was not sent: {e:#}"),
            )
        })?;
    // Capture masked strings before the learning queue truncates them for storage.
    if usage.contains_rsa
        && let Some(capture) = &mut learning
        && json.get("messages").is_some()
    {
        let commands = std::mem::take(&mut capture.commands);
        *capture = crate::learning::question::for_analysis(
            &json,
            st.learning.snapshot().analysis.background,
        );
        capture.commands = commands;
    }
    if let Some(capture) = &mut learning {
        capture.bind_session(&session);
    }
    *span
        .learning_input
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = learning;
    let mask_total_us = mask_started.elapsed().as_micros() as u64;
    let classifier_us = usage.classifier_us.min(mask_total_us);
    let mask_us = mask_total_us.saturating_sub(classifier_us);
    span.mask_us.fetch_add(mask_us, Relaxed);
    span.classifier_us.fetch_add(classifier_us, Relaxed);
    // The inspector uses normalized messages, while the outbound capture and
    // provider use the native wire format. Skip both transcript passes when
    // this request has no retained inspector text.
    let inspector = original.as_ref().map(|original| {
        (
            original,
            crate::conversation::Transcript::capture(&json),
            crate::conversation::incoming_tools(&json),
        )
    });
    if api == Api::Responses {
        crate::responses::wire(&mut json);
    }
    if let Some((original, masked, tool_results)) = inspector {
        let original = if usage.contains_rsa {
            &masked
        } else {
            original
        };
        let masked_payload_json = if has_images {
            serde_json::to_string_pretty(&crate::image_protection::wire::omit_images(&json))
        } else {
            serde_json::to_string_pretty(&json)
        }
        .unwrap_or_default();
        let mut insp = span
            .inspector
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = insp.get_or_insert_with(Default::default);
        entry.tool_results = tool_results;
        entry.model = json
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .into();
        entry.original_blocks.clone_from(&original.blocks);
        entry.masked_blocks = masked.blocks.clone();
        entry.original_request = crate::traffic::cap_str(&original.text, 32_768);
        entry.last_user_offset = original.last_user_offset.filter(|&i| i < 32_768);
        entry.masked_request = crate::traffic::cap_str(&masked.text, 32_768);
        entry.masked_last_user_offset = masked.last_user_offset.filter(|&i| i < 32_768);
        entry.user_span = original.user_span.filter(|s| s[1] <= 32_768);
        entry.masked_user_span = masked.user_span.filter(|s| s[1] <= 32_768);
        if (entry.user_span.is_none() || entry.masked_user_span.is_none())
            && let (Some([a, b]), Some([x, y])) = (original.user_span, masked.user_span)
        {
            entry.turn_excerpt = Some(crate::traffic::TurnExcerpt {
                original: crate::traffic::cap_str(&original.text[a..b], 4096),
                masked: crate::traffic::cap_str(&masked.text[x..y], 4096),
            });
        }
        entry.masked_payload_json = crate::traffic::cap_str(&masked_payload_json, 32_768);
    }
    span.add(&usage);
    if let Some(job) = document.as_mut() {
        if disclosed || title_call {
            return Err(error(StatusCode::FORBIDDEN, "document_route_denied"));
        }
        let document_mode = job.policy_mode().to_owned();
        job.prepare(
            &mut json,
            "community",
            provider.as_ref().map_or("default", |p| p.id.as_str()),
            &target.url,
            true,
            &document_mode,
        )
        .await
        .map_err(document_error)?;
    }
    let body = Bytes::from(serde_json::to_vec(&json).map_err(|e| internal(e.into()))?);

    // Reuse exactly the same masked bytes. Never retry after forwarding response data,
    // on transport errors, or on ambiguous upstream failures (e.g. HTTP 5xx).
    let (resp, reply_scope) = loop {
        let Outgoing {
            url: target_url,
            headers: outgoing_headers,
            responses_recipient,
        } = target;
        let scope = responses_recipient
            .as_ref()
            .map(|key| crate::responses::id_scope(&chat, key));
        if let Some(p) = &provider {
            attempted.push(p.id.clone());
        }
        *span
            .connection_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            provider.as_ref().map(|p| p.id.clone());
        *span
            .upstream_url
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(target_url.clone());
        span.attempts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(
                provider
                    .as_ref()
                    .map_or_else(|| kind.to_string(), |p| p.id.clone()),
            );
        crate::image_protection::upstream_stage(&span, crate::image_protection::Stage::Sending);
        span.sent.store(true, Relaxed);
        let up_started = std::time::Instant::now();
        let mut request = st
            .http
            .post(&target_url)
            .headers(outgoing_headers)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.clone());
        // A stuck non-streaming provider must not retain a worker indefinitely.
        if document.is_some() {
            request = request.timeout(std::time::Duration::from_secs(120));
        }
        let send_res = request.send().await;
        span.upstream_us
            .fetch_add(up_started.elapsed().as_micros() as u64, Relaxed);
        let resp = send_res.map_err(|e| {
            let err_kind = if e.is_timeout() {
                "timeout"
            } else if e.is_connect() {
                "connect_error"
            } else {
                "network_error"
            };
            span.set_error(target_url.clone(), None, err_kind, e.to_string());
            if document.is_some() {
                return document_error(crate::documents::Failure(
                    if e.is_timeout() { 504 } else { 502 },
                    "document_provider_error",
                ));
            }
            error(
                StatusCode::BAD_GATEWAY,
                format!("upstream ({target_url}): {e}"),
            )
        })?;
        if resp.status() != StatusCode::TOO_MANY_REQUESTS
            || document.is_some()
            || disclosed
            || connection_id(&uri).is_some()
            || provider.as_ref().is_none_or(|p| !p.retry_on_429)
            || attempted.len() >= 64
        {
            break (resp, scope);
        }
        let Some(next) = crate::providers::select_for_session(
            &st,
            kind,
            None,
            &model,
            &session,
            &attempted,
            provider.as_ref(),
        )?
        else {
            break (resp, scope);
        };
        provider = Some(next);
        target = outgoing(&st, &uri, &headers, api, base, provider.as_ref());
    };
    let status = resp.status();
    if status.is_success()
        && !disclosed
        && !has_images
        && let Some(capture) = remembered_input
    {
        // The acknowledged request used the serialized `json` above, not
        // the capped or sanitized UI inspector transcript.
        crate::review::remember::confirmed(&st, capture, &json, &usage, &span);
    }
    crate::image_protection::upstream_stage(
        &span,
        if status.is_success() {
            crate::image_protection::Stage::Sent
        } else {
            crate::image_protection::Stage::ProviderError
        },
    );
    let out_headers = response_headers(resp.headers());
    let content_type = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let is_sse = content_type.starts_with("text/event-stream");
    let is_json = content_type.contains("json");

    if let Some(job) = document {
        let upstream_error = |code| document_error(crate::documents::Failure(502, code));
        if !status.is_success() || !is_json || is_sse {
            return Err(upstream_error("document_provider_error"));
        }
        let mut resp = resp;
        let mut payload = Vec::new();
        let started = std::time::Instant::now();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|_| upstream_error("document_provider_error"))?
        {
            if payload.len() + chunk.len() > 4 * 1024 * 1024 {
                return Err(upstream_error("invalid_document_reply"));
            }
            payload.extend_from_slice(&chunk);
        }
        span.upstream_us
            .fetch_add(started.elapsed().as_micros() as u64, Relaxed);
        let mut reply: Value = serde_json::from_slice(&payload)
            .map_err(|_| upstream_error("invalid_document_reply"))?;
        let (_, usage) = st
            .with_reply_usage(&session, &span, |cx| {
                cx.record_token_usage(&reply);
                Ok(())
            })
            .map_err(internal)?;
        span.add(&usage);
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        let started = std::time::Instant::now();
        job.finish(&mut reply, &mut headers)
            .await
            .map_err(document_error)?;
        span.restore_us
            .fetch_add(started.elapsed().as_micros() as u64, Relaxed);
        return Ok(respond(
            status,
            headers,
            Body::from(serde_json::to_vec(&reply).map_err(|e| internal(e.into()))?),
        ));
    }

    if is_sse && status.is_success() {
        let rw: Box<dyn Rewriter> = match api {
            Api::Anthropic => Box::<anthropic::StreamRewriter>::default(),
            Api::OpenAi => Box::new(openai::StreamRewriter::for_request(&json)),
            Api::Responses => Box::new(crate::responses::StreamRewriter::new(
                reply_scope.expect("Responses target"),
            )),
        };
        span.streaming.store(true, Relaxed);
        let stream = restore_stream(
            st,
            session,
            rw,
            Box::pin(resp.bytes_stream()),
            span,
            capture_title.then_some(api),
        );
        return Ok(respond(status, out_headers, Body::from_stream(stream)));
    }

    let up_body_started = std::time::Instant::now();
    let bytes = resp.bytes().await.map_err(|e| {
        let target_url = span
            .upstream_url
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .unwrap_or_default();
        span.set_error(target_url.clone(), None, "body_read_error", e.to_string());
        error(StatusCode::BAD_GATEWAY, format!("upstream: {e}"))
    })?;
    span.upstream_us
        .fetch_add(up_body_started.elapsed().as_micros() as u64, Relaxed);
    if !status.is_success() {
        let target_url = span
            .upstream_url
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .unwrap_or_default();
        let detail = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|v| {
                v.get("error")
                    .and_then(|e| e.get("message").or(Some(e)))
                    .and_then(|m| {
                        m.as_str()
                            .map(str::to_owned)
                            .or_else(|| Some(m.to_string()))
                    })
                    .or_else(|| v.get("message").and_then(Value::as_str).map(str::to_owned))
            })
            .unwrap_or_else(|| String::from_utf8_lossy(&bytes).chars().take(300).collect());
        let err_kind = match status.as_u16() {
            401 | 403 => "auth_error",
            404 => "not_found",
            429 => "rate_limit",
            500..=599 => "upstream_5xx",
            _ => "upstream_4xx",
        };
        span.set_error(
            target_url,
            Some(status.as_u16()),
            err_kind,
            if has_images || detail.is_empty() {
                status.to_string()
            } else {
                detail
            },
        );
    }
    if !(status.is_success() && is_json) {
        return Ok(respond(status, out_headers, Body::from(bytes)));
    }
    let Ok(mut v) = serde_json::from_slice::<Value>(&bytes) else {
        return Ok(respond(status, out_headers, Body::from(bytes)));
    };
    let restore_started = std::time::Instant::now();
    let restored = st.with_reply_usage(&session, &span, |cx| match api {
        Api::Anthropic => anthropic::restore_response(&mut v, cx),
        Api::OpenAi => openai::restore_response(&mut v, cx),
        Api::Responses => {
            crate::responses::restore_response(&mut v, cx, &reply_scope.expect("Responses target"))
        }
    });
    span.restore_us
        .fetch_add(restore_started.elapsed().as_micros() as u64, Relaxed);
    let body = match restored.and_then(|((), usage)| {
        span.add(&usage);
        if capture_title && crate::opencode::completion_status(&v) != Some(false) {
            crate::opencode::capture_title(&st, &session, &span, api == Api::OpenAi);
        }
        Ok(serde_json::to_vec(&v)?)
    }) {
        Ok(b) => Body::from(b),
        Err(e) => {
            span.restore_failed.store(true, Relaxed);
            eprintln!("kaponir: restore failed, response passed with placeholders: {e:#}");
            Body::from(bytes)
        }
    };
    Ok(respond(status, out_headers, body))
}

type Upstream = Pin<Box<dyn Stream<Item = reqwest::Result<Bytes>> + Send>>;

struct StreamState {
    span: Arc<Span>,
    up: Upstream,
    parser: SseParser,
    rw: Box<dyn Rewriter>,
    st: Shared,
    session: String,
    done: bool,
    title_api: Option<Api>,
}

impl StreamState {
    fn process(&mut self, events: Vec<crate::sse::Event>, end: bool) -> String {
        let title_end = self.title_api.and_then(|_| {
            events
                .iter()
                .filter_map(crate::opencode::stream_finished)
                .reduce(|a, b| a && b)
        });
        let raw: String = events.iter().map(|e| e.raw.as_str()).collect();
        let st = self.st.clone();
        let rw = &mut self.rw;
        let restore_started = std::time::Instant::now();
        let r = st.with_reply_usage(&self.session, &self.span, |cx| {
            let mut out = String::new();
            for ev in events {
                for s in rw.event(ev, cx)? {
                    out.push_str(&s);
                }
            }
            if end {
                for s in rw.end(cx)? {
                    out.push_str(&s);
                }
            }
            Ok(out)
        });
        self.span
            .restore_us
            .fetch_add(restore_started.elapsed().as_micros() as u64, Relaxed);
        let r = r.map(|(out, usage)| {
            self.span.add(&usage);
            // Confirm only a fully framed, restored event, before yielding it.
            // EOF can flush a partial frame but cannot confirm generation.
            let confirmed = !end && rw.completed() && !self.span.restore_failed.load(Relaxed);
            if confirmed {
                self.span.finish();
            }
            if let Some(success) = title_end
                && let Some(api) = self.title_api.take()
                && success
                && confirmed
            {
                crate::opencode::capture_title(&st, &self.session, &self.span, api == Api::OpenAi);
            }
            out
        });
        r.unwrap_or_else(|e| {
            self.span.restore_failed.store(true, Relaxed);
            eprintln!("kaponir: stream restore failed, events passed with placeholders: {e:#}");
            raw
        })
    }
}

/// Поток событий провайдера → поток с восстановленными значениями. Придерживается только
/// хвост, похожий на начало токена.
fn restore_stream(
    st: Shared,
    session: String,
    rw: Box<dyn Rewriter>,
    up: Upstream,
    span: Arc<Span>,
    title_api: Option<Api>,
) -> impl Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static {
    let state = StreamState {
        span,
        up,
        parser: SseParser::default(),
        rw,
        st,
        session,
        done: false,
        title_api,
    };
    futures_util::stream::unfold(state, |mut s| async move {
        loop {
            if s.done {
                return None;
            }
            let up_wait = std::time::Instant::now();
            let next_chunk = s.up.next().await;
            s.span
                .upstream_us
                .fetch_add(up_wait.elapsed().as_micros() as u64, Relaxed);
            let (events, end) = match next_chunk {
                Some(Ok(b)) => (s.parser.push(&b), false),
                Some(Err(e)) => {
                    let target_url = s
                        .span
                        .upstream_url
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone()
                        .unwrap_or_default();
                    s.span
                        .set_error(target_url, None, "stream_error", e.to_string());
                    s.st.stream_errors
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    s.done = true;
                    return Some((Err(std::io::Error::other(e)), s));
                }
                None => {
                    s.done = true;
                    (s.parser.finish().into_iter().collect(), true)
                }
            };
            let out = s.process(events, end);
            if !out.is_empty() {
                return Some((Ok(Bytes::from(out)), s));
            }
        }
    })
}

/// Список моделей: без данных пользователя, проксируется как есть.
async fn models(
    State(st): State<Shared>,
    uri: Uri,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    authorized(&st, &headers, false)?;
    let explicit = connection_id(&uri)
        .map(|id| crate::providers::by_id(&st, id))
        .transpose()?;
    let anthropic = explicit.as_ref().map_or_else(
        || headers.contains_key("anthropic-version") || headers.contains_key("x-api-key"),
        |p| p.kind == "anthropic",
    );
    let kind = if anthropic { "anthropic" } else { "openai" };
    if explicit.is_none() {
        crate::providers::refresh(&st, None, false).await?;
    }
    if explicit.is_none()
        && let Some(catalog) = crate::providers::catalog(&st, kind)?
    {
        return Ok(Json(catalog).into_response());
    }
    let base = if anthropic {
        &st.cfg.anthropic_upstream
    } else {
        &st.cfg.openai_upstream
    };
    let provider = crate::providers::select(&st, kind, connection_id(&uri), "")?;
    let base = provider
        .as_ref()
        .map_or(base.as_str(), |p| p.base_url.as_str());
    let mut outgoing = forward_headers(&headers);
    strip_local_token(&st, &mut outgoing);
    if let Some(p) = &provider {
        outgoing = crate::providers::headers(outgoing, kind, p);
    }
    let resp = st
        .http
        .get(upstream_url(base, &uri))
        .headers(outgoing)
        .send()
        .await
        .map_err(|e| error(StatusCode::BAD_GATEWAY, format!("upstream: {e}")))?;
    let (status, h) = (resp.status(), response_headers(resp.headers()));
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| error(StatusCode::BAD_GATEWAY, format!("upstream: {e}")))?;
    Ok(respond(status, h, Body::from(bytes)))
}

// ---------- sidecar REST ----------

#[derive(Deserialize)]
struct AnonymizeReq {
    text: String,
    #[serde(default)]
    format: Format,
    session: Option<String>,
    scope: Option<Scope>,
}

async fn api_anonymize(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<AnonymizeReq>,
) -> Result<Response, ApiError> {
    authorized(&st, &headers, true)?;
    let session = req.session.unwrap_or_else(|| "default".into());
    let m = st
        .with(&named(&session), true, |cx| {
            if let Some(s) = req.scope {
                cx.opts.scope = s;
            }
            cx.mask_full(&Input {
                text: &req.text,
                format: req.format,
            })
        })
        .map_err(internal)?;
    Ok(Json(json!({
        "text": m.text,
        "session": session,
        "replacements": m.replacements,
        "uncertain": m.uncertain,
        "literals": m.literals,
    }))
    .into_response())
}

#[derive(Deserialize)]
struct DeanonymizeReq {
    text: String,
    session: Option<String>,
    #[serde(default)]
    json_escape: bool,
}

fn escape(json_escape: bool) -> Escape {
    if json_escape {
        Escape::Json
    } else {
        Escape::None
    }
}

async fn api_deanonymize(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<DeanonymizeReq>,
) -> Result<Response, ApiError> {
    authorized(&st, &headers, true)?;
    let session = req.session.unwrap_or_else(|| "default".into());
    let r = st
        .with(&named(&session), false, |cx| {
            cx.restore_full(&req.text, escape(req.json_escape))
        })
        .map_err(internal)?;
    Ok(Json(
        json!({"text": r.text, "restored": r.restored, "unknown": r.unknown, "denied": r.denied}),
    )
    .into_response())
}

#[derive(Deserialize)]
struct StreamReq {
    session: Option<String>,
    /// Id потока внутри сессии: шлюз может восстанавливать несколько потоков параллельно.
    stream: String,
    #[serde(default)]
    chunk: String,
    /// Последний чанк: отдать придержанный хвост и забыть поток.
    #[serde(default)]
    done: bool,
    #[serde(default)]
    json_escape: bool,
}

async fn api_deanonymize_stream(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<StreamReq>,
) -> Result<Response, ApiError> {
    authorized(&st, &headers, true)?;
    let session = req.session.unwrap_or_else(|| "default".into());
    let (text, pending) = st
        .with(&named(&session), false, |cx| {
            let mut r = cx
                .streams()
                .remove(&req.stream)
                .unwrap_or_else(|| StreamRestorer::new(escape(req.json_escape)));
            let mut out = cx.push(&mut r, &req.chunk)?;
            if req.done {
                out.push_str(&cx.flush(&mut r)?);
                return Ok((out, 0));
            }
            let pending = r.pending();
            cx.streams().insert(req.stream.clone(), r);
            Ok((out, pending))
        })
        .map_err(internal)?;
    Ok(Json(json!({"text": text, "pending": pending})).into_response())
}

#[cfg(test)]
mod tests {
    use super::loopback_host;
    use crate::conversation::Transcript;

    #[test]
    fn decision_status_codes_and_redaction_are_stable() {
        use super::{StatusCode, decision_error, rule_edit_error};
        use crate::RuleEditError;
        use kaponir_decisions::DecisionError::*;
        for (code, status) in [
            (ActionConflict, StatusCode::BAD_REQUEST),
            (Stale, StatusCode::BAD_REQUEST),
            (RevisionConflict, StatusCode::CONFLICT),
            (QueueChoice, StatusCode::CONFLICT),
            (QueueFull, StatusCode::TOO_MANY_REQUESTS),
        ] {
            let err = decision_error(code);
            assert_eq!(err.status, status);
            assert_eq!(err.message(), code.to_string());
        }
        let err = rule_edit_error(RuleEditError::Internal(anyhow::anyhow!("private path")));
        assert_eq!(err.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(err.message(), "rule_edit_failed");
        let err = rule_edit_error(RuleEditError::revision_conflict());
        assert_eq!(err.status, StatusCode::CONFLICT);
        assert_eq!(err.message(), "rule_list_changed");
    }

    #[test]
    fn transcript_marks_the_actual_final_user_message() {
        let mut prompt = serde_json::json!({"system": "📄", "messages": [
            {"role":"assistant", "content":"История"},
            {"role":"user", "content":[{"text":"Первая строка\n\n[user]\nЭто цитата"}]}
        ]});
        let Transcript {
            text,
            last_user_offset: offset,
            ..
        } = Transcript::capture(&prompt);
        assert_eq!(
            &text[offset.unwrap()..],
            "[user]\nПервая строка\n\n[user]\nЭто цитата"
        );
        prompt["messages"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "role":"tool", "content":"result"
            }));
        assert!(Transcript::capture(&prompt).last_user_offset.is_none());
    }

    #[test]
    fn loopback_hosts() {
        for h in [
            "127.0.0.1:8787",
            "localhost",
            "LOCALHOST:1",
            "app.localhost:3000",
            "[::1]:8787",
            "127.1.2.3",
        ] {
            assert!(loopback_host(h), "{h}");
        }
        for h in [
            "evil.example:8787",
            "10.0.0.1",
            "127.0.0.1.evil.com",
            "[2001:db8::1]:80",
            "localhost.evil.com",
        ] {
            assert!(!loopback_host(h), "{h}");
        }
    }
}
