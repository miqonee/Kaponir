//! Optional control of the local user's existing Connect installation.
//! Only the process owner can select the CLI. Never run setup from the panel.
//! Chat has a separate opt-in and can only read status, never check or install.
use crate::{
    Shared,
    server::{ApiError, ListeningAddr, authorized, direct_panel_fetch, error},
};
use axum::{
    Json, Router,
    extract::{ConnectInfo, DefaultBodyLimit, FromRequest, Request, State},
    http::{HeaderMap, StatusCode, header},
    routing::post,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    env,
    net::SocketAddr,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{io::AsyncReadExt, process::Command, sync::Mutex, time::timeout};

const AGENTS: [&str; 6] = [
    "claude",
    "codex",
    "copilot",
    "antigravity",
    "opencode",
    "dsh",
];
const VERSION: &str = env!("KAPONIR_CONNECT_VERSION");
const MAX_OUTPUT: u64 = 64 * 1024;
static RUNS: Mutex<VecDeque<Instant>> = Mutex::const_new(VecDeque::new());

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
enum Action {
    Status {},
    Check {},
    Install { client: String },
}

type Reply = Result<Json<Value>, ApiError>;

pub(crate) fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/v1/ui/connect/local", post(local))
        .layer(DefaultBodyLimit::max(256))
}

fn local_origin(headers: &HeaderMap, listener: SocketAddr, peer: SocketAddr) -> Option<String> {
    let port = listener.port();
    if !listener.ip().is_loopback()
        || !peer.ip().is_loopback()
        || headers.get_all(header::HOST).iter().count() != 1
    {
        return None;
    }
    let host = headers.get(header::HOST)?.to_str().ok()?;
    let suffix = if port == 80 {
        String::new()
    } else {
        format!(":{port}")
    };
    let name = host.strip_suffix(&suffix)?;
    match name {
        "localhost" => {}
        "127.0.0.1" if listener.ip() == std::net::Ipv4Addr::LOCALHOST => {}
        "[::1]" if listener.ip() == std::net::Ipv6Addr::LOCALHOST => {}
        _ => return None,
    }
    Some(format!("http://{host}"))
}

fn origin(headers: &HeaderMap, listener: SocketAddr, peer: SocketAddr) -> Option<String> {
    if !direct_panel_fetch(headers, listener.port())
        || headers.get_all(header::AUTHORIZATION).iter().count() != 1
    {
        return None;
    }
    let server = local_origin(headers, listener, peer)?;
    (headers.get(header::ORIGIN)?.to_str().ok()? == server).then_some(server)
}

pub(crate) fn chat_origin(
    headers: &HeaderMap,
    listener: SocketAddr,
    peer: SocketAddr,
) -> Option<String> {
    // Chat completions clients can use an explicit gateway token alongside a
    // provider Authorization header. Never accept ambiguous duplicate headers.
    let auth = headers.get_all(header::AUTHORIZATION).iter().count();
    let gateway = headers.get_all("x-kaponir-token").iter().count();
    if auth > 1 || gateway > 1 || auth + gateway == 0 {
        return None;
    }
    for (name, value) in headers {
        let name = name.as_str();
        // Node's fetch adds just this single header even for CLI clients.
        // Every other browser or proxy marker is still rejected separately.
        if name == "sec-fetch-mode" && value == "cors" && headers.get_all(name).iter().count() == 1
        {
            continue;
        }
        if matches!(
            name,
            "origin"
                | "referer"
                | "forwarded"
                | "via"
                | "x-real-ip"
                | "x-forwarded"
                | "true-client-ip"
                | "cf-connecting-ip"
        ) || [
            "sec-",
            "x-forwarded-",
            "proxy-",
            "x-proxy-",
            "x-envoy-",
            "x-original-",
        ]
        .into_iter()
        .any(|prefix| name.starts_with(prefix))
        {
            return None;
        }
        if name == "user-agent" {
            let agent = value.to_str().ok()?.to_ascii_lowercase();
            if [
                "mozilla", "webkit", "chrome", "chromium", "firefox", "safari", "opera", "msie",
            ]
            .into_iter()
            .any(|browser| agent.contains(browser))
            {
                return None;
            }
        }
    }
    local_origin(headers, listener, peer)
}

fn cli_path(st: &Shared) -> Option<PathBuf> {
    if !st.cfg.ui_token_required
        || st
            .cfg
            .api_token
            .as_deref()
            .is_none_or(|token| token.trim().is_empty())
        || env::var_os("KAPONIR_IN_CONTAINER").is_some()
    {
        return None;
    }
    let path = PathBuf::from(env::var_os("KAPONIR_LOCAL_CONNECT_CLI")?);
    path.is_absolute().then_some(path)
}

fn enabled(st: &Shared, req: &Request) -> Option<(PathBuf, String)> {
    let path = cli_path(st)?;
    let server = origin(
        req.headers(),
        req.extensions().get::<ListeningAddr>()?.0,
        req.extensions().get::<ConnectInfo<SocketAddr>>()?.0,
    )?;
    Some((path, server))
}

/// Only invoked for the local installer command after the gateway's usual
/// checks. Missing opt-in or an untrusted request must look like no integration.
pub(crate) async fn chat_status(
    st: &Shared,
    headers: &HeaderMap,
    listener: SocketAddr,
    peer: SocketAddr,
) -> Option<Value> {
    if env::var("KAPONIR_LOCAL_CONNECT_CHAT").as_deref() != Ok("1") {
        return None;
    }
    let path = cli_path(st)?;
    let server = chat_origin(headers, listener, peer)?;
    authorized(st, headers, false).ok()?;
    Some(chat_result(run(path, server, Action::Status {}).await))
}

fn chat_result(result: Reply) -> Value {
    match result {
        Ok(Json(value)) => value,
        Err(err) => {
            let issue = match err.message() {
                "connect_cli_version" => "version",
                "connect_cli_busy" => "busy",
                _ => "unavailable",
            };
            json!({"available":false,"issue":issue})
        }
    }
}

fn invalid() -> ApiError {
    error(StatusCode::BAD_REQUEST, "connect_invalid_action")
}

fn unavailable() -> ApiError {
    error(StatusCode::SERVICE_UNAVAILABLE, "connect_cli_unavailable")
}

async fn local(State(st): State<Shared>, req: Request) -> Reply {
    authorized(&st, req.headers(), true)?;
    let Some((path, server)) = enabled(&st, &req) else {
        return Ok(Json(json!({"available": false})));
    };
    let Json(action) = timeout(
        Duration::from_secs(5),
        Json::<Action>::from_request(req, &st),
    )
    .await
    .map_err(|_| invalid())?
    .map_err(|_| invalid())?;
    if let Action::Install { client } = &action
        && !AGENTS.contains(&client.as_str())
    {
        return Err(invalid());
    }

    run(path, server, action).await
}

async fn run(path: PathBuf, server: String, action: Action) -> Reply {
    // One operation across chat and all tabs, no queue. Keep the guard until the CLI
    // finishes even when the user closes the page during a configuration write.
    let busy = || error(StatusCode::TOO_MANY_REQUESTS, "connect_cli_busy");
    let mut runs = RUNS.try_lock().map_err(|_| busy())?;
    runs.retain(|start| start.elapsed() < Duration::from_secs(5));
    if runs.len() >= 8 {
        return Err(busy());
    }
    runs.push_back(Instant::now());
    tokio::spawn(async move {
        let _guard = runs;
        execute(&path, &server, action).await
    })
    .await
    .map_err(|_| unavailable())?
}

// Pass only the workstation paths and keyring environment needed by Connect.
// Never inherit the service's API token, provider keys or Node loader options.
fn command(path: &Path) -> Command {
    let mut cmd = Command::new(path);
    cmd.env_clear()
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    for name in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "SystemRoot",
        "XDG_CONFIG_HOME",
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
        "KAPONIR_CONNECT_HOME",
        "CLAUDE_CONFIG_DIR",
        "CODEX_HOME",
        "COPILOT_HOME",
        "DSH_HOME",
    ] {
        if let Some(value) = env::var_os(name) {
            cmd.env(name, value);
        }
    }
    if let Some(path) = env::var_os("PATH")
        && let Ok(path) = env::join_paths(env::split_paths(&path).filter(|p| p.is_absolute()))
    {
        cmd.env("PATH", path);
    }
    cmd
}

async fn invoke(
    path: &Path,
    args: &[&str],
    key_env: bool,
    seconds: u64,
) -> Result<Value, ApiError> {
    let mut cmd = command(path);
    if key_env && let Some(key) = env::var_os("KAPONIR_CONNECT_KEY") {
        cmd.env("KAPONIR_CONNECT_KEY", key);
    }
    let task = async {
        let mut child = cmd.args(args).spawn().map_err(|_| unavailable())?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(unavailable)?
            .take(MAX_OUTPUT + 1);
        let mut data = Vec::new();
        stdout
            .read_to_end(&mut data)
            .await
            .map_err(|_| unavailable())?;
        if data.len() as u64 > MAX_OUTPUT || !child.wait().await.is_ok_and(|s| s.success()) {
            return Err(unavailable());
        }
        serde_json::from_slice(&data).map_err(|_| unavailable())
    };
    timeout(Duration::from_secs(seconds), task)
        .await
        .map_err(|_| error(StatusCode::GATEWAY_TIMEOUT, "connect_cli_timeout"))?
}

fn known(id: &str) -> bool {
    AGENTS.contains(&id) || matches!(id, "chromium" | "firefox")
}

// Build a fresh allowlisted reply. Never include addresses, paths, free-form
// instructions or activity. VERSION identifies the CLI that actually ran.
// Connect 0.5.0 does not report its Node runtime, and probing a different
// executable on PATH would not establish which runtime was used.
fn summary(status: &Value, server: &str) -> Result<Value, ApiError> {
    if status["version"] != VERSION {
        return Err(error(StatusCode::CONFLICT, "connect_cli_version"));
    }
    let configured = status["configured"].as_bool().ok_or_else(unavailable)?;
    let matched = configured && status["server"] == server;
    let mut out = json!({"available":true, "version":VERSION, "configured":configured, "matched":matched,
                         "installations":{}, "detected":[], "modes":{}});
    // Detection is useful before setup. A different profile is never a
    // source of local app names, installation state or editor configuration.
    if matched || (!configured && status.get("server").is_none()) {
        let detected = status["detected"].as_array().ok_or_else(unavailable)?;
        let mut ids = Vec::new();
        for id in detected.iter().filter_map(Value::as_str) {
            if known(id) && !ids.contains(&id) {
                ids.push(id);
            }
        }
        out["detected"] = json!(ids);
    }
    if matched {
        for (id, state) in status["installations"]
            .as_object()
            .ok_or_else(unavailable)?
        {
            if known(id) {
                if !matches!(
                    state.as_str(),
                    Some("configured" | "missing" | "modified" | "error")
                ) {
                    return Err(unavailable());
                }
                out["installations"][id] = state.clone();
            }
        }
        if let Some(choices) = status["choices"].as_array() {
            for choice in choices {
                if let Some(id @ ("codex" | "antigravity")) = choice["id"].as_str()
                    && out["installations"][id] == "configured"
                    && let Some(mode @ ("editor" | "guard" | "denied")) = choice["mode"].as_str()
                {
                    out["modes"][id] = json!(mode);
                }
            }
        }
    }
    Ok(out)
}

fn eligible(status: &Value, client: &str) -> bool {
    AGENTS.contains(&client)
        && status["matched"] == true
        && status["detected"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|id| id == client))
        && status["installations"].get(client).is_none()
}

async fn execute(path: &Path, server: &str, action: Action) -> Reply {
    // Resolve npm's kpn symlink once for this operation. Never invoke a shell.
    let file = tokio::fs::canonicalize(path)
        .await
        .map_err(|_| unavailable())?;
    let meta = tokio::fs::metadata(&file)
        .await
        .map_err(|_| unavailable())?;
    if !meta.is_file() {
        return Err(unavailable());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o022 != 0 {
            return Err(unavailable());
        }
    }
    #[cfg(windows)]
    if !file
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        return Err(unavailable());
    }
    let mut status = invoke(&file, &["status", "--json"], false, 5).await?;
    let mut safe = summary(&status, server)?;
    if matches!(action, Action::Status {}) || safe["matched"] != true {
        return Ok(Json(safe));
    }
    let conflict = || error(StatusCode::CONFLICT, "connect_install_unavailable");
    if let Action::Install { client } = &action
        && !eligible(&safe, client)
    {
        return Err(conflict());
    }
    let key_env = status["source"] == "environment";
    let mut check = invoke(&file, &["check", "--json"], key_env, 20).await?;
    if check["server"] != server || check["version"] != VERSION || check["probe"] != "ok" {
        return Err(error(StatusCode::CONFLICT, "connect_check_failed"));
    }
    status["installations"] = check["installations"].take();
    status["choices"] = check["choices"].take();
    safe = summary(&status, server)?;
    if let Action::Install { client } = action {
        // The check may have waited for a local keyring prompt. Do not retry
        // or update an existing adapter in any state, including missing files.
        if !eligible(&safe, &client) {
            return Err(conflict());
        }
        let result = invoke(&file, &["install", &client, "--yes", "--json"], key_env, 30).await?;
        if result["applied"] != true || result["clients"] != json!([client]) {
            return Err(conflict());
        }
        safe = summary(
            &invoke(&file, &["status", "--json"], false, 5).await?,
            server,
        )?;
        if safe["installations"][&client] != "configured" {
            return Err(conflict());
        }
    }
    safe["probe"] = json!("ok");
    Ok(Json(safe))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn panel(host: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, host.parse().unwrap());
        h.insert(header::ORIGIN, format!("http://{host}").parse().unwrap());
        h.insert(header::AUTHORIZATION, "Bearer test".parse().unwrap());
        h.insert("sec-fetch-site", "same-origin".parse().unwrap());
        h.insert("sec-fetch-dest", "empty".parse().unwrap());
        h
    }

    #[test]
    fn only_direct_same_origin_loopback() {
        let listener = "127.0.0.1:8787".parse().unwrap();
        let peer = "127.0.0.1:23456".parse().unwrap();
        let v6 = "[::1]:8787".parse().unwrap();
        let h = panel("localhost:8787");
        assert_eq!(
            origin(&h, listener, peer).as_deref(),
            Some("http://localhost:8787")
        );
        assert!(origin(&panel("127.0.0.1:8787"), listener, peer).is_some());
        assert!(origin(&panel("[::1]:8787"), v6, v6).is_some());
        assert!(origin(&h, "0.0.0.0:8787".parse().unwrap(), peer).is_none());
        assert!(origin(&h, listener, "10.1.1.1:3456".parse().unwrap()).is_none());
        for host in [
            "localhost",
            "localhost:9999",
            "alias.localhost:8787",
            "localhost.:8787",
            "127.0.0.2:8787",
            "[::1]:8787",
        ] {
            assert!(origin(&panel(host), listener, peer).is_none());
        }
        for name in [
            "authorization",
            "origin",
            "sec-fetch-site",
            "sec-fetch-dest",
            "host",
        ] {
            let mut bad = h.clone();
            bad.append(name, h[name].clone());
            assert!(origin(&bad, listener, peer).is_none());
            bad.remove(name);
            assert!(origin(&bad, listener, peer).is_none());
        }
        for (name, value) in [
            ("via", "proxy"),
            ("x-forwarded-host", "localhost:8787"),
            ("origin", "https://localhost:8787"),
            ("sec-fetch-site", "cross-site"),
        ] {
            let mut bad = h.clone();
            bad.insert(name, value.parse().unwrap());
            assert!(origin(&bad, listener, peer).is_none());
        }
    }

    #[test]
    fn chat_rejects_browser_proxy_and_ambiguous_requests() {
        let listener = "127.0.0.1:8787".parse().unwrap();
        let peer = "127.0.0.1:3456".parse().unwrap();
        let mut h = HeaderMap::new();
        h.insert(header::HOST, "127.0.0.1:8787".parse().unwrap());
        assert!(chat_origin(&h, listener, peer).is_none());
        h.insert("x-kaponir-token", "gateway".parse().unwrap());
        assert_eq!(
            chat_origin(&h, listener, peer).as_deref(),
            Some("http://127.0.0.1:8787")
        );
        h.insert(header::AUTHORIZATION, "Bearer provider".parse().unwrap());
        assert!(chat_origin(&h, listener, peer).is_some());
        for name in ["host", "authorization", "x-kaponir-token"] {
            let mut bad = h.clone();
            bad.append(name, h[name].clone());
            assert!(chat_origin(&bad, listener, peer).is_none());
        }
        h.remove("x-kaponir-token");
        h.insert(header::USER_AGENT, "node".parse().unwrap());
        h.insert("sec-fetch-mode", "cors".parse().unwrap());
        assert!(chat_origin(&h, listener, peer).is_some());
        let mut bad = h.clone();
        bad.append("sec-fetch-mode", "cors".parse().unwrap());
        assert!(chat_origin(&bad, listener, peer).is_none());
        assert!(origin(&h, listener, peer).is_none());
        assert!(chat_origin(&panel("localhost:8787"), listener, peer).is_none());
        assert!(chat_origin(&h, "0.0.0.0:8787".parse().unwrap(), peer).is_none());
        assert!(chat_origin(&h, listener, "10.1.1.1:3456".parse().unwrap()).is_none());
        for (name, value) in [
            ("host", "localhost:8080"),
            ("host", "alias.localhost:8787"),
            ("user-agent", "Mozilla/5.0"),
            ("user-agent", "Chrome/129"),
            ("origin", "http://127.0.0.1:8787"),
            ("referer", "http://localhost:8787"),
            ("sec-fetch-mode", "no-cors"),
            ("sec-fetch-site", "same-origin"),
            ("sec-fetch-dest", "empty"),
            ("sec-ch-ua", "default"),
            ("via", "proxy"),
            ("proxy-authorization", "proxy"),
            ("x-real-ip", "127.0.0.1"),
            ("x-forwarded-host", "localhost"),
            ("forwarded", "for=127.0.0.1"),
        ] {
            let mut bad = h.clone();
            bad.insert(name, value.parse().unwrap());
            assert!(chat_origin(&bad, listener, peer).is_none(), "{name}");
        }
    }

    #[test]
    fn chat_errors_do_not_echo_diagnostics() {
        for (message, issue) in [
            ("connect_cli_version", "version"),
            ("connect_cli_busy", "busy"),
            ("connect_cli_timeout", "unavailable"),
            ("private path or token", "unavailable"),
        ] {
            let err = error(StatusCode::CONFLICT, message);
            assert_eq!(
                chat_result(Err(err)),
                json!({"available":false,"issue":issue})
            );
        }
    }

    #[test]
    fn no_extra_arguments() {
        for input in [
            json!({"action":"status","client":"codex"}),
            json!({"action":"install","client":"codex","args":["--force"]}),
            json!({"action":"install"}),
            json!({"action":"setup","server":"https://example.com"}),
        ] {
            assert!(serde_json::from_value::<Action>(input).is_err());
        }
        assert!(serde_json::from_value::<Action>(json!({"action":"check"})).is_ok());
    }

    #[test]
    fn output_is_allowlisted_and_bound_to_the_exact_server() {
        let server = "http://localhost:8787";
        let mut status = json!({
            "version": VERSION, "configured":true, "server":server,
            "detected":["claude","codex","firefox","/home/name"],
            "installations":{"claude":"modified","future":"configured"},
            "choices":[{"path":"/home/name"}], "lastActivity":123, "key":"hidden"
        });
        assert_eq!(
            summary(&status, server).ok(),
            Some(json!({
                "available":true, "version":VERSION, "configured":true, "matched":true,
                "detected":["claude","codex","firefox"],
                "installations":{"claude":"modified"}, "modes":{}
            }))
        );
        assert_eq!(
            summary(&status, "http://127.0.0.1:8787").ok(),
            Some(json!({
                "available":true, "version":VERSION, "configured":true, "matched":false,
                "detected":[], "installations":{}, "modes":{}
            }))
        );
        status["installations"]["claude"] = json!("private diagnostics");
        assert!(summary(&status, server).is_err());
        status["version"] = json!("0.0.0");
        assert!(summary(&status, "http://127.0.0.1:8787").is_err());
    }

    #[test]
    fn before_setup_only_report_known_apps_and_cli_version() {
        let status = json!({
            "version":VERSION, "configured":false, "detected":["codex","unknown","codex","chromium"],
            "installations":{"codex":"configured"}, "choices":[{"id":"codex","mode":"editor"}],
            "lastActivity":{"codex":{"at":"private"}}
        });
        let safe = summary(&status, "http://localhost:8787").ok().unwrap();
        assert_eq!(
            safe,
            json!({
                "available":true,"version":VERSION,"configured":false,"matched":false,
                "installations":{},"detected":["codex","chromium"],"modes":{}
            })
        );
        assert!(!eligible(&safe, "codex"));
    }

    #[test]
    fn only_known_usable_editor_modes_are_reported() {
        let server = "http://localhost:8787";
        let mut status = json!({
            "version":VERSION, "configured":true, "server":server, "detected":[],
            "installations":{"codex":"configured","antigravity":"configured","dsh":"configured"},
            "choices":[
                {"id":"codex","mode":"editor","reason":"private"},
                {"id":"antigravity","mode":"guard"},
                {"id":"dsh","mode":"editor"},
                {"id":"private","mode":"editor"}
            ]
        });
        let modes = |s: &Value| summary(s, server).ok().unwrap()["modes"].clone();
        assert_eq!(
            modes(&status),
            json!({"codex":"editor","antigravity":"guard"})
        );
        status["installations"]["codex"] = json!("modified");
        status["choices"][1]["mode"] = json!("private");
        assert_eq!(modes(&status), json!({}));
        status["choices"][1]["mode"] = json!("denied");
        assert_eq!(modes(&status), json!({"antigravity":"denied"}));
        status["server"] = json!("https://example.org");
        assert_eq!(modes(&status), json!({}));
    }

    #[test]
    fn only_new_detected_agents_can_be_installed() {
        let mut safe = json!({
            "matched":true,
            "detected":["codex","chromium","firefox","--help","all","codex;echo"],
            "installations":{}
        });
        assert!(eligible(&safe, "codex"));
        for id in [
            "opencode",
            "chromium",
            "firefox",
            "--help",
            "all",
            "codex;echo",
        ] {
            assert!(!eligible(&safe, id));
        }
        for state in ["configured", "modified", "missing", "error"] {
            safe["installations"]["codex"] = json!(state);
            assert!(!eligible(&safe, "codex"));
        }
    }
}
