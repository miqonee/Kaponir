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
mod conversation;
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

use kaponir_core::rules::{Rule, RuleAction, RuleFile};
use kaponir_core::score::Strategy;
use kaponir_core::{Engine, Scope};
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

/// Хранилище правил контуров и сборка движка из них. Реализуется приложением (файлы в `KAPONIR_HOME`),
/// прокси о раскладке файлов не знает. После каждого изменения UI пересобирает движок.
pub trait Control: Send + Sync {
    fn data_packs(&self) -> anyhow::Result<Option<Vec<DataPackSetting>>> {
        Ok(None)
    }
    fn toggle_pack(&self, _key: &str, _enabled: bool) -> anyhow::Result<Engine> {
        anyhow::bail!("pack management unavailable")
    }
    fn export_settings(&self, _include_secrets: bool) -> anyhow::Result<serde_json::Value> {
        anyhow::bail!("settings transfer is unavailable")
    }
    fn import_settings(&self, _bundle: serde_json::Value) -> anyhow::Result<()> {
        anyhow::bail!("settings transfer is unavailable")
    }
    fn rules(&self) -> anyhow::Result<Vec<RuleSet>>;
    fn s1_settings(&self) -> anyhow::Result<kaponir_s1::Settings>;
    fn s1_local_model_available(&self) -> anyhow::Result<bool>;
    /// Проверяет и сохраняет S1. Ключ нужен только для проверки; Web UI хранит его в vault.
    fn set_s1(&self, settings: &kaponir_s1::Settings, key: Option<&str>) -> anyhow::Result<()>;
    /// Проверяет (правило компилируется) и добавляет правило в конец контура.
    fn add_rule(&self, scope: Scope, rule: Rule) -> anyhow::Result<()>;
    fn append_email_rules(&self, _scope: Scope, _rules: Vec<Rule>) -> anyhow::Result<()> {
        anyhow::bail!("read_only")
    }
    /// Prepare a journal or discovery decision before taking the SQLite writer lock.
    fn prepare_decision<'a>(
        &'a self,
        scope: Scope,
        revision: Option<&'a str>,
        change: RuleChange<'a>,
    ) -> Result<decisions::Prepared<'a>, RuleEditError> {
        Ok(decisions::Prepared {
            revision: None,
            publish: Box::new(move || self.edit_rules(scope, revision, change)),
        })
    }
    /// Return the engine for this edit. File-backed controls must validate the
    /// entire candidate before committing. The default keeps in-memory adapters
    /// using the original Control API source-compatible.
    fn edit_rules(
        &self,
        scope: Scope,
        revision: Option<&str>,
        change: RuleChange<'_>,
    ) -> Result<Engine, RuleEditError> {
        match change {
            RuleChange::Extend { rules, domains } => {
                for rule in rules {
                    self.add_rule(scope, rule)
                        .map_err(RuleEditError::from_edit)?;
                }
                if !domains.is_empty() {
                    let mut current = self
                        .rules()
                        .map_err(RuleEditError::Internal)?
                        .into_iter()
                        .find(|s| s.scope == scope)
                        .map(|s| s.file.corp.domains)
                        .unwrap_or_default();
                    for domain in domains {
                        if !current
                            .iter()
                            .any(|d| d.trim_matches('.').eq_ignore_ascii_case(domain))
                        {
                            current.push(domain.clone());
                        }
                    }
                    self.set_corp_domains(scope, &current)
                        .map_err(RuleEditError::from_edit)?;
                }
            }
            RuleChange::WithManagedDomains { rules, corp } => {
                // Compatibility path for in-memory controls. File-backed controls
                // override prepare_decision and publish the two changes together.
                let revision = revision
                    .ok_or_else(|| RuleEditError::Conflict(anyhow::anyhow!("rule_list_changed")))?;
                self.set_managed_domains(scope, corp, revision)
                    .map_err(RuleEditError::from_edit)?;
                for rule in rules {
                    self.add_rule(scope, rule)
                        .map_err(RuleEditError::from_edit)?;
                }
            }
            RuleChange::ManagedDomains(corp) => {
                let revision = revision
                    .ok_or_else(|| RuleEditError::Conflict(anyhow::anyhow!("rule_list_changed")))?;
                return self
                    .set_managed_domains(scope, corp, revision)
                    .map_err(RuleEditError::from_edit);
            }
            RuleChange::Emails(rules) => self
                .append_email_rules(scope, rules)
                .map_err(RuleEditError::from_edit)?,
            RuleChange::Domains(domains) => self
                .set_corp_domains(scope, domains)
                .map_err(RuleEditError::from_edit)?,
            RuleChange::Packs(packs) => self
                .set_public_packs(scope, packs)
                .map_err(RuleEditError::from_edit)?,
            RuleChange::Disabled { indices, disabled } => {
                let revision = revision
                    .ok_or_else(|| RuleEditError::Conflict(anyhow::anyhow!("rule_list_changed")))?;
                self.set_rules_disabled(scope, indices, revision, disabled)
                    .map_err(RuleEditError::Conflict)?;
            }
        }
        self.build_engine().map_err(RuleEditError::Internal)
    }
    /// Удаляет правило по номеру в контуре (как в `rules()`), возвращает удалённое.
    fn remove_rule(&self, scope: Scope, index: usize) -> anyhow::Result<Rule>;
    /// Returns the engine to publish after deletion. Persistent stores can validate the
    /// candidate before committing it. The default preserves the existing Control behavior.
    fn remove_rule_and_build(
        &self,
        scope: Scope,
        index: usize,
        _revision: Option<&str>,
    ) -> Result<(Rule, Engine), RuleEditError> {
        let removed = self
            .remove_rule(scope, index)
            .map_err(RuleEditError::Edit)?;
        let engine = self.build_engine().map_err(RuleEditError::Internal)?;
        Ok((removed, engine))
    }
    fn update_rule_pattern(
        &self,
        _scope: Scope,
        _index: usize,
        _revision: &str,
        _pattern: RulePattern,
        _fields: Option<RuleEditFields>,
    ) -> anyhow::Result<Engine> {
        anyhow::bail!("rule editing is unavailable")
    }
    fn set_rule_disabled(
        &self,
        _scope: Scope,
        _index: usize,
        _revision: &str,
        _disabled: bool,
    ) -> anyhow::Result<()> {
        anyhow::bail!("rule audit is unavailable")
    }
    fn set_rules_disabled(
        &self,
        scope: Scope,
        indices: &[usize],
        revision: &str,
        disabled: bool,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(indices.len() == 1, "bulk rule audit is unavailable");
        self.set_rule_disabled(scope, indices[0], revision, disabled)
    }
    /// Заменяет список корпоративных доменов контура.
    fn set_corp_domains(&self, scope: Scope, domains: &[String]) -> anyhow::Result<()>;
    /// Commit a finding's domain and its rollback identity in the same rule-file revision.
    fn set_managed_domains(
        &self,
        _scope: Scope,
        _corp: &kaponir_core::rules::CorpSection,
        _revision: &str,
    ) -> anyhow::Result<Engine> {
        anyhow::bail!("managed domain storage unavailable")
    }
    fn set_public_packs(
        &self,
        _scope: Scope,
        _packs: &[kaponir_core::rules::PublicPack],
    ) -> anyhow::Result<()> {
        anyhow::bail!("public packs unavailable")
    }
    fn build_engine(&self) -> anyhow::Result<Engine>;
    /// Автоматическое переобучение локальной модели S1 (ngram) при появлении новых меток.
    fn auto_train_s1(&self) -> anyhow::Result<bool> {
        Ok(false)
    }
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
