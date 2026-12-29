//! Прозрачный прокси для LLM-агентов и sidecar REST поверх ядра. Маскирует запросы
//! (Anthropic Messages, OpenAI Chat Completions и stateless Responses), восстанавливает ответы, в том числе потоковые
//! и аргументы вызовов инструментов.
//!
//! ```text
//! клиент → kaponir serve → провайдер (или 9router)        POST /v1/messages, /v1/chat/completions
//! шлюз   → /api/v1/anonymize, /api/v1/deanonymize[/stream]
//! браузер → /ui/ (Web UI) → /api/v1/ui/*, /api/v1/journal*, /api/v1/rules*
//! ```

pub mod anthropic;
mod chat_commands;
mod connect_local;
mod connect_packages;
mod control;
mod conversation;
pub use control::{
    Control, DecisionStore, PackManager, RuleEditor, RuleReader, S1Settings, SettingsTransfer,
};
pub mod dataset;
pub mod decisions;
pub mod discovery;
mod harness;
use kaponir_documents as documents;
mod document_settings;
mod image_protection;
mod inline_file;
mod learning;
mod metrics;
mod model_json;
mod occurrences;
pub mod openai;
mod opencode;
pub mod providers;
mod responses;
mod review;
mod rule_policy;
mod server;
pub mod sse;
mod state;
mod stop_phrases;
pub mod system_prompt;
mod traffic;
pub mod updates;
mod walk;
mod web;
mod worker;

use kaponir_core::Scope;
use kaponir_core::rules::{RuleAction, RuleFile};
use kaponir_core::score::Strategy;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub use image_protection::InstallFailure as OcrInstallFailure;
pub use image_protection::Profile as ImageProtectionProfile;
pub use image_protection::Settings as ImageProtectionSettings;
pub use image_protection::UrlMask as ImageProtectionUrlMask;
pub use server::router;
pub use state::{Cx, RuleChange, RuleEditError, State};
pub use stop_phrases::omitted_rule_count as omitted_stop_phrase_count;

pub type Shared = Arc<State>;

/// Host integration for launching one managed local worker. External workers use HTTP.
pub trait WorkerManager: Send + Sync {
    fn endpoint(&self) -> String;
    fn start(&self) -> anyhow::Result<()>;
    fn stop(&self) -> anyhow::Result<()>;
    fn running(&self) -> bool;
}

/// Host integration for installing and finding the managed RapidOCR environment.
pub trait OcrRuntime: Send + Sync {
    fn managed_python(&self) -> Option<std::path::PathBuf>;
    fn install(&self) -> anyhow::Result<()>;
    fn install_profile(&self, _profile: ImageProtectionProfile) -> anyhow::Result<()> {
        self.install()
    }
}

/// Правила одного контура, как они лежат в хранилище правил.
#[derive(Clone, Debug, Serialize)]
pub struct RuleSet {
    pub scope: Scope,
    /// Где лежат правила (путь к файлу) — для показа пользователю.
    pub location: String,
    pub file: RuleFile,
}

impl RuleSet {
    /// Readers include missing files as empty scopes. Builders can omit them.
    pub fn combined_revision<'a>(
        sets: impl Iterator<Item = (Scope, &'a RuleFile)> + Clone,
    ) -> anyhow::Result<[u8; 32]> {
        let empty = RuleFile::default();
        let mut hash = blake3::Hasher::new();
        for scope in [Scope::Global, Scope::Team, Scope::Personal] {
            let file = sets
                .clone()
                .find(|(s, _)| *s == scope)
                .map_or(&empty, |(_, f)| f);
            hash.update(Self::file_revision(file)?.as_bytes());
        }
        Ok(*hash.finalize().as_bytes())
    }

    pub(crate) fn revision(&self) -> anyhow::Result<String> {
        Self::file_revision(&self.file)
    }

    /// The panel and the file-backed control use the same normalized revision.
    pub fn file_revision(file: &RuleFile) -> anyhow::Result<String> {
        Ok(blake3::hash(&serde_json::to_vec(file)?)
            .to_hex()
            .to_string())
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", content = "text", rename_all = "snake_case")]
pub enum RulePattern {
    Value(String),
    Template(String),
    Regex(String),
}

#[derive(Deserialize)]
pub struct RuleEditFields {
    pub action: RuleAction,
    pub kind: String,
    pub case_sensitive: bool,
    pub enforced: bool,
    pub strategy: Option<Strategy>,
    pub note: String,
}

#[derive(Serialize)]
pub struct DataPackSetting {
    pub key: String,
    pub id: String,
    pub version: String,
    pub description: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ProxyConfig {
    /// Адрес прослушивания. Не loopback — только с `api_token`.
    pub listen: String,
    /// Optional management API of the separate document worker.
    pub worker_url: Option<String>,
    /// Installation-wide availability of dataset collection, editing and export.
    pub dataset_enabled: bool,
    /// Protection for inline images on the proxy request path.
    pub ocr: ImageProtectionSettings,
    /// Куда уходят запросы Anthropic Messages (провайдер или следующий прокси, например 9router).
    pub anthropic_upstream: String,
    pub openai_upstream: String,
    /// Необязательная подсказка модели о плейсхолдерах; по умолчанию выключена.
    pub system_hint: bool,
    /// Токен доступа: `Authorization: Bearer` для `/api/v1/*`, заголовок `x-kaponir-token` для прокси.
    pub api_token: Option<String>,
    /// Permit panel access without its token on a direct loopback listener only.
    pub ui_token_required: bool,
    /// Сессия без запросов дольше этого выгружается из памяти (в vault остаётся до TTL журнала).
    pub session_idle_hours: u64,
    /// Position-aware Windows audit records in JSON message content.
    pub windows_audit_records: bool,
    /// Locally configured permissions file. Its contents never enter requests.
    pub public_occurrences: Option<std::path::PathBuf>,
    /// Контур новых записей vault.
    pub scope: Scope,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            listen: "127.0.0.1:8787".into(),
            worker_url: None,
            dataset_enabled: false,
            ocr: ImageProtectionSettings::default(),
            anthropic_upstream: "https://api.anthropic.com".into(),
            openai_upstream: "https://api.openai.com".into(),
            system_hint: false,
            api_token: None,
            ui_token_required: true,
            session_idle_hours: 12,
            windows_audit_records: false,
            public_occurrences: None,
            scope: Scope::Personal,
        }
    }
}

impl ProxyConfig {
    pub fn configured_worker_url(&self) -> Option<String> {
        std::env::var("KAPONIR_WORKER_URL")
            .ok()
            .or_else(|| self.worker_url.clone())
    }
}

/// Подсказка модели. Без конкретных примеров токенов: модель могла бы повторить пример,
/// и он восстановился бы в чужое значение.
pub fn system_hint(prefix: &str) -> String {
    let p = prefix.to_ascii_uppercase();
    let l = prefix.to_ascii_lowercase();
    format!(
        "Some values in this conversation are redacted and replaced with placeholders shaped like \
         {p}_<KIND>_<N> or {l}-<kind>-<n>, and some IPv4 addresses with addresses from 240.0.0.0/4. \
         Treat each placeholder as the real value: copy it exactly as written (same case and separators) \
         wherever that value is needed, including code, commands, file paths and tool arguments. \
         Do not guess or ask for the original values."
    )
}

pub async fn serve(state: Shared, listen: &str) -> anyhow::Result<()> {
    serve_on(state, tokio::net::TcpListener::bind(listen).await?).await
}

/// Как `serve`, но на уже открытом сокете: вызывающий знает, что порт занят им.
pub async fn serve_on(state: Shared, listener: tokio::net::TcpListener) -> anyhow::Result<()> {
    serve_until(state, listener, std::future::pending()).await
}

pub async fn serve_until(
    state: Shared,
    listener: tokio::net::TcpListener,
    restart: impl Future<Output = ()> + Send + 'static,
) -> anyhow::Result<()> {
    use std::net::SocketAddr;
    let local_addr = listener.local_addr()?;
    anyhow::ensure!(
        state.cfg.ui_token_required || local_addr.ip().is_loopback(),
        "disabling the panel token requires a loopback listener"
    );
    anyhow::ensure!(
        state.cfg.ui_token_required || state.cfg.api_token.as_ref().is_some_and(|t| !t.is_empty()),
        "keep api_token configured when disabling the panel login"
    );
    axum::serve(
        listener,
        router(state)
            .layer(axum::Extension(server::ListeningAddr(local_addr)))
            .into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        tokio::select! { _ = restart => {}, _ = termination() => {} }
    })
    .await?;
    Ok(())
}

async fn termination() {
    #[cfg(unix)]
    {
        if let Ok(mut terminate) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = terminate.recv() => {} }
        } else {
            let _ = tokio::signal::ctrl_c().await;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
