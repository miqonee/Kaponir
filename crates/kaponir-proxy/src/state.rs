//! Общее состояние сервера: движок, vault и сессии. Всё изменяемое лежит под одним мьютексом,
//! поэтому порядок блокировок не важен. Движок неизменяем; при смене правил он заменяется
//! целиком, а операции, начатые со старым движком, его же и дорабатывают.

use kaponir_core::{
    Engine, Escape, Input, Known, MaskOptions, Masked, Principal, Restored, Scope, StreamRestorer,
    rules::Rule,
};
use kaponir_vault::SqliteVault;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use crate::traffic::{Traffic, Usage};
use crate::{Control, ProxyConfig, RuleEditFields, RulePattern, RuleSet};

#[derive(Debug)]
pub enum RuleEditError {
    ReadOnly,
    Conflict(anyhow::Error),
    Internal(anyhow::Error),
    Edit(anyhow::Error),
}

impl RuleEditError {
    pub fn from_edit(err: anyhow::Error) -> Self {
        if err.to_string() == "rule_list_changed" {
            Self::Conflict(err)
        } else {
            Self::Edit(err)
        }
    }
}

fn check_rule_revision(
    ctl: &dyn Control,
    scope: Scope,
    expected: Option<&str>,
) -> Result<(), RuleEditError> {
    if let Some(expected) = expected {
        let current = ctl
            .rules()
            .map_err(RuleEditError::Internal)?
            .iter()
            .find(|set| set.scope == scope)
            .map(RuleSet::revision)
            .transpose()
            .map_err(RuleEditError::Internal)?;
        if current.as_deref() != Some(expected) {
            return Err(RuleEditError::Conflict(anyhow::anyhow!(
                "rule_list_changed"
            )));
        }
    }
    Ok(())
}

struct CachedMask {
    text: String,
    usage: Usage,
    responses_edits: Option<crate::responses::Edits>,
}

/// Сколько замаскированных блоков держать в кэше сессии.
const CACHE_LIMIT: usize = 8192;
pub(crate) const MEMORY_AUDIT_SETTING: &str = "audit:ignored-memory:v1";

const FORGOTTEN_MEMORY: &str = "audit:forgotten-memory:v1";

pub(crate) fn memory_id(kind: &str, value: &str) -> String {
    blake3::hash(format!("{}\0{}", kind.to_uppercase(), value.to_lowercase()).as_bytes())
        .to_hex()
        .to_string()
}

fn forgotten_memory(vault: &SqliteVault) -> anyhow::Result<HashSet<String>> {
    Ok(vault
        .private_setting(FORGOTTEN_MEMORY)?
        .map(|bytes| serde_json::from_slice(&bytes))
        .transpose()?
        .unwrap_or_default())
}

pub(crate) struct Session {
    known: Vec<Known>,
    seen: HashSet<Known>,
    /// BLAKE3 исходного блока → замаскированный. История чата не маскируется заново,
    /// и префикс запроса не меняется между ходами (prompt caching провайдера).
    cache: HashMap<[u8; 32], CachedMask>,
    /// Потоки sidecar-восстановления по id.
    streams: HashMap<String, StreamRestorer>,
    response_ids: std::collections::VecDeque<[u8; 32]>,
    responses_known_cursor: usize,

    last_used: Instant,
    dirty: bool,
}

impl Session {
    fn new(known: Vec<Known>) -> Self {
        let seen = known.iter().cloned().collect();
        Self {
            responses_known_cursor: known.len(),
            response_ids: Default::default(),
            known,
            seen,

            cache: HashMap::new(),
            streams: HashMap::new(),
            last_used: Instant::now(),
            dirty: false,
        }
    }

    fn prune(&mut self, suppressed: &HashSet<String>) {
        if suppressed.is_empty() {
            return;
        }
        let n = self.known.len();
        self.known
            .retain(|k| !suppressed.contains(&memory_id(&k.kind, &k.text)));
        if n != self.known.len() {
            self.seen = self.known.iter().cloned().collect();
            self.cache.clear();
            self.dirty = true;
        }
    }

    fn learn(&mut self, known: Vec<Known>) {
        for k in known {
            if self.seen.insert(k.clone()) {
                self.known.push(k);
                self.dirty = true;
            }
        }
    }
}

struct Inner {
    vault: SqliteVault,
    sessions: HashMap<String, Session>,
    last_evict: Instant,
    suppressed: HashSet<String>,
}

/// Concurrency shared by background discovery and explicit calls to an external model.
#[derive(Default)]
pub(crate) struct ApiSlots {
    count: Mutex<usize>,
    changed: tokio::sync::Notify,
}
pub(crate) struct ApiSlot<'a>(&'a ApiSlots);
impl ApiSlots {
    pub(crate) async fn acquire(&self, limit: usize) -> ApiSlot<'_> {
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut count = self
                    .count
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if *count < limit.max(1) {
                    *count += 1;
                    return ApiSlot(self);
                }
            }
            notified.await;
        }
    }
    pub(crate) fn active(&self) -> usize {
        *self
            .count
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}
impl Drop for ApiSlot<'_> {
    fn drop(&mut self) {
        *self
            .0
            .count
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) -= 1;
        self.0.changed.notify_waiters();
    }
}
pub struct State {
    pub(crate) stop_phrases: crate::stop_phrases::Active,
    pub(crate) stop_phrase_edits: tokio::sync::Mutex<()>,
    pub(crate) images: crate::image_protection::Service,
    pub(crate) api_slots: ApiSlots,
    pub(crate) learning: Arc<crate::learning::Learning>,
    pub(crate) learning_changes: tokio::sync::Mutex<()>,
    pub(crate) document_checks: tokio::sync::Mutex<()>,
    pub(crate) provider_refresh: tokio::sync::Mutex<()>,
    pub(crate) review_cache: crate::review::Cache,
    pub(crate) review_queue: tokio::sync::Mutex<()>,
    pub(crate) rule_changes: tokio::sync::Mutex<()>,
    pub(crate) review_memory_enabled: std::sync::atomic::AtomicBool,
    pub(crate) worker_actions: tokio::sync::Mutex<()>,
    pub(crate) provider_affinity: Mutex<HashMap<[u8; 32], crate::providers::Binding>>,
    pub(crate) traffic: Arc<Traffic>,
    pub(crate) started: Instant,
    pub(crate) requests: kaponir_core::metrics::OperationMetrics,
    pub(crate) stream_errors: std::sync::atomic::AtomicU64,
    engine: RwLock<Arc<Engine>>,
    occurrences: crate::occurrences::OccurrencePolicy,
    pub principal: Principal,
    pub cfg: ProxyConfig,
    pub(crate) http: reqwest::Client,
    /// Управление правилами из Web UI; без него UI работает только на чтение.
    pub(crate) control: Option<Box<dyn Control>>,
    pub(crate) updates: Option<Arc<dyn crate::updates::UpdateManager>>,
    pub(crate) worker_manager: Option<Arc<dyn crate::WorkerManager>>,
    owner: String,
    inner: Arc<Mutex<Inner>>,
}

impl State {
    pub fn new(
        engine: Engine,
        vault: SqliteVault,
        owner: impl Into<String>,
        cfg: ProxyConfig,
    ) -> anyhow::Result<Self> {
        engine
            .metrics()
            .set_s1_failure_sink(Arc::new(crate::metrics::StderrDiagnostics));
        let owner = owner.into();
        let occurrences = crate::occurrences::OccurrencePolicy::new(
            cfg.windows_audit_records,
            cfg.public_occurrences.as_deref(),
        );
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(30))
            .build()?;
        let traffic = Arc::new(Traffic::default());
        crate::dataset::initialize(&vault, cfg.dataset_enabled, None, false)?;
        let learning = crate::learning::Learning::load(&vault)?;
        let images = crate::image_protection::Service::load(&vault, &cfg.ocr)?;
        let stop_phrases = crate::stop_phrases::load(&vault)?;
        let remember = vault
            .app_record_count(crate::review::remember::RECORD)
            .unwrap_or(0)
            > 0;
        let inner = Arc::new(Mutex::new(Inner {
            vault,
            sessions: HashMap::new(),
            last_evict: Instant::now(),
            suppressed: HashSet::new(),
        }));
        let inner_weak = Arc::downgrade(&inner);
        let learning_sink = learning.clone();
        traffic.set_persister(Arc::new(move |event, archive, messages| {
            let Some(inner_arc) = inner_weak.upgrade() else {
                return;
            };
            let Ok(bytes) = serde_json::to_vec(event) else {
                return;
            };
            if let Ok(guard) = inner_arc.lock() {
                let result = (|| -> anyhow::Result<()> {
                    let aggregate = serde_json::to_vec(archive)?;
                    guard.vault.begin()?;
                    guard
                        .vault
                        .save_traffic_event(event.id, event.time_ms / 1000, &bytes, 200)?;
                    guard
                        .vault
                        .set_private_setting("traffic:archive:v1", &aggregate)?;
                    crate::learning::enqueue_event(&guard.vault, &learning_sink, event, messages)?;
                    // A diagnostic receipt must never abort ordinary traffic or learning persistence.
                    if crate::review::remember::record_deliveries(&guard.vault, event).is_err() {
                        eprintln!("kaponir: review conflict receipt count not recorded");
                    }
                    guard.vault.commit()?;
                    Ok(())
                })();
                if let Err(e) = result {
                    let _ = guard.vault.rollback();
                    eprintln!("kaponir: traffic persistence: {e}");
                }
            }
        }));
        let state = Self {
            stop_phrases,
            stop_phrase_edits: Default::default(),
            images,
            learning,
            learning_changes: tokio::sync::Mutex::new(()),
            document_checks: tokio::sync::Mutex::new(()),
            provider_refresh: tokio::sync::Mutex::new(()),
            review_cache: Default::default(),
            review_queue: tokio::sync::Mutex::new(()),
            api_slots: ApiSlots::default(),
            rule_changes: tokio::sync::Mutex::new(()),
            review_memory_enabled: remember.into(),
            worker_actions: tokio::sync::Mutex::new(()),
            provider_affinity: Mutex::new(HashMap::new()),
            traffic,
            started: Instant::now(),
            requests: Default::default(),
            stream_errors: Default::default(),
            engine: RwLock::new(Arc::new(engine)),
            principal: Principal::local(owner.clone()),
            cfg,
            occurrences,
            http,
            control: None,
            worker_manager: None,
            updates: None,
            owner,
            inner,
        };
        state.refresh_suppressed();
        if let Ok(raw) = state.with_vault(|_, v| Ok(v.load_traffic_events(200)?)) {
            let mut events: Vec<crate::traffic::Event> = raw
                .into_iter()
                .filter_map(|bytes| serde_json::from_slice(&bytes).ok())
                .collect();
            let mut legacy = Vec::new();
            for event in &mut events {
                let scrubbed = event.mark_legacy_images();
                if crate::opencode::repair_event(&state, event).is_err() {
                    eprintln!("kaponir: could not repair title for request {}", event.id);
                }
                if scrubbed {
                    legacy.push((event.id, event.time_ms / 1000, serde_json::to_vec(event)?));
                }
            }
            if !legacy.is_empty() {
                state.with_vault(|_, v| {
                    crate::learning::transaction(v, || {
                        for (id, created, bytes) in legacy {
                            v.save_traffic_event(id, created, &bytes, 0)?;
                        }
                        Ok(())
                    })
                })?;
            }
            state.traffic.restore_events(events);
        }
        if let Some(bytes) =
            state.with_vault(|_, v| Ok(v.private_setting("traffic:archive:v1")?))?
            && let Ok(archive) = serde_json::from_slice(&bytes)
        {
            state.traffic.restore_archive(archive);
        }
        Ok(state)
    }

    pub fn with_control(mut self, control: Box<dyn Control>) -> Self {
        self.control = Some(control);
        if let Err(e) = self.learning.migrate(&self) {
            eprintln!("kaponir: learning settings migration: {e}");
        }
        self.refresh_suppressed();
        self
    }

    pub fn with_updates(mut self, updates: Arc<dyn crate::updates::UpdateManager>) -> Self {
        self.updates = Some(updates);
        self
    }

    pub fn with_worker_manager(mut self, manager: Arc<dyn crate::WorkerManager>) -> Self {
        self.worker_manager = Some(manager);
        self
    }

    pub fn with_ocr_python(mut self, python: Option<std::path::PathBuf>) -> Self {
        self.images.local.python = python;
        self
    }

    pub fn with_ocr_runtime(mut self, runtime: Box<dyn crate::OcrRuntime>) -> Self {
        self.images.local.runtime = Some(runtime);
        self
    }

    pub(crate) fn refresh_suppressed(&self) {
        let sets = self
            .control
            .as_ref()
            .and_then(|c| c.rules().ok())
            .unwrap_or_default();
        let mut suppressed: HashSet<String> = sets
            .into_iter()
            .flat_map(|s| s.file.rules)
            .filter(|r| r.disabled)
            .filter_map(|r| r.value.map(|v| memory_id(&r.kind, &v)))
            .collect();
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Ok(Some(bytes)) = inner.vault.private_setting(MEMORY_AUDIT_SETTING)
            && let Ok(values) = serde_json::from_slice::<Vec<(String, String)>>(&bytes)
        {
            suppressed.extend(values.into_iter().map(|(k, v)| memory_id(&k, &v)));
        }
        if let Ok(forgotten) = forgotten_memory(&inner.vault) {
            suppressed.extend(forgotten);
        }
        inner.suppressed = suppressed;
        for session in inner.sessions.values_mut() {
            session.cache.clear();
        }
    }

    pub(crate) fn forget_session_memory(&self, ids: &HashSet<String>) -> anyhow::Result<()> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let v = &inner.vault;
        crate::learning::transaction(v, || {
            v.forget_session_values(|k| ids.contains(&memory_id(&k.kind, &k.text)))?;
            let mut ignored: Vec<(String, String)> = v
                .private_setting(MEMORY_AUDIT_SETTING)?
                .map(|bytes| serde_json::from_slice(&bytes))
                .transpose()?
                .unwrap_or_default();
            ignored.retain(|(kind, value)| !ids.contains(&memory_id(kind, value)));
            v.set_private_setting(MEMORY_AUDIT_SETTING, &serde_json::to_vec(&ignored)?)?;
            let mut forgotten = forgotten_memory(v)?;
            forgotten.extend(ids.iter().cloned());
            v.set_private_setting(FORGOTTEN_MEMORY, &serde_json::to_vec(&forgotten)?)?;
            Ok(())
        })?;
        inner.suppressed.extend(ids.iter().cloned());
        for session in inner.sessions.values_mut() {
            session.prune(ids);
            session.cache.clear();
        }
        Ok(())
    }

    pub fn engine(&self) -> Arc<Engine> {
        self.engine
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn owner(&self) -> &str {
        &self.owner
    }

    pub(crate) fn reload_rules(&self, ctl: &dyn Control) -> anyhow::Result<()> {
        self.replace_engine(ctl.build_engine()?);
        Ok(())
    }

    async fn edit_rules<T>(
        &self,
        change: impl FnOnce(&dyn Control) -> Result<T, RuleEditError>,
    ) -> Result<T, RuleEditError> {
        let _rules = self.rule_changes.lock().await;
        let ctl = self.control.as_deref().ok_or(RuleEditError::ReadOnly)?;
        let result = change(ctl)?;
        self.reload_rules(ctl).map_err(RuleEditError::Internal)?;
        Ok(result)
    }

    pub(crate) async fn add_rule(&self, scope: Scope, rule: Rule) -> Result<(), RuleEditError> {
        self.edit_rules(|ctl| ctl.add_rule(scope, rule).map_err(RuleEditError::Edit))
            .await
    }

    pub(crate) async fn add_emails(
        &self,
        scope: Scope,
        rules: Vec<Rule>,
        revision: Option<&str>,
    ) -> Result<(), RuleEditError> {
        self.edit_rules(|ctl| {
            check_rule_revision(ctl, scope, revision)?;
            ctl.append_email_rules(scope, rules)
                .map_err(RuleEditError::from_edit)
        })
        .await
    }

    pub(crate) async fn remove_rule(
        &self,
        scope: Scope,
        index: usize,
        revision: Option<&str>,
    ) -> Result<Rule, RuleEditError> {
        let _rules = self.rule_changes.lock().await;
        let ctl = self.control.as_deref().ok_or(RuleEditError::ReadOnly)?;
        check_rule_revision(ctl, scope, revision)?;
        let (removed, engine) = ctl.remove_rule_and_build(scope, index, revision)?;
        self.replace_engine(engine);
        Ok(removed)
    }

    pub(crate) async fn set_corp_domains(
        &self,
        scope: Scope,
        domains: &[String],
        revision: Option<&str>,
    ) -> Result<(), RuleEditError> {
        self.edit_rules(|ctl| {
            check_rule_revision(ctl, scope, revision)?;
            ctl.set_corp_domains(scope, domains)
                .map_err(RuleEditError::Edit)
        })
        .await
    }

    pub(crate) async fn set_public_packs(
        &self,
        scope: Scope,
        packs: &[kaponir_core::rules::PublicPack],
        revision: &str,
    ) -> Result<(), RuleEditError> {
        self.edit_rules(|ctl| {
            check_rule_revision(ctl, scope, Some(revision))?;
            ctl.set_public_packs(scope, packs)
                .map_err(RuleEditError::Edit)
        })
        .await
    }

    pub(crate) async fn set_rules_disabled(
        &self,
        scope: Scope,
        indices: &[usize],
        revision: &str,
        disabled: bool,
    ) -> Result<(), RuleEditError> {
        self.edit_rules(|ctl| {
            ctl.set_rules_disabled(scope, indices, revision, disabled)
                .map_err(RuleEditError::Conflict)
        })
        .await
    }

    pub(crate) async fn update_rule_pattern(
        &self,
        scope: Scope,
        index: usize,
        revision: &str,
        pattern: RulePattern,
        fields: Option<RuleEditFields>,
    ) -> Result<(), RuleEditError> {
        let _rules = self.rule_changes.lock().await;
        let ctl = self.control.as_deref().ok_or(RuleEditError::ReadOnly)?;
        check_rule_revision(ctl, scope, Some(revision))?;
        let engine = ctl
            .update_rule_pattern(scope, index, revision, pattern, fields)
            .map_err(RuleEditError::from_edit)?;
        self.replace_engine(engine);
        Ok(())
    }

    /// Новый движок (правила изменились). Кэши замаскированных блоков сбрасываются: история
    /// разговоров должна маскироваться по новым правилам, даже ценой одного промаха prompt cache.
    pub fn replace_engine(&self, engine: Engine) {
        self.refresh_suppressed();
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let engine = engine.with_metrics(self.engine().metrics().clone());
        *self
            .engine
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(engine);
        for s in inner.sessions.values_mut() {
            s.cache.clear();
        }
    }

    /// Прямой доступ к движку и vault без сессии (Web UI: анализ, журнал).
    pub fn with_vault<T>(
        &self,
        f: impl FnOnce(&Engine, &mut SqliteVault) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&self.engine(), &mut guard.vault)
    }

    /// Выполняет `f` над сессией под блокировкой. `tx` — в транзакции vault: при ошибке
    /// выделенные токены откатываются, а кэш сессии сбрасывается.
    pub fn with<T>(
        &self,
        session: &str,
        tx: bool,
        f: impl FnOnce(&mut Cx<'_>) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        self.with_usage(session, tx, f).map(|(value, _)| value)
    }

    pub(crate) fn with_usage<T>(
        &self,
        session: &str,
        tx: bool,
        f: impl FnOnce(&mut Cx<'_>) -> anyhow::Result<T>,
    ) -> anyhow::Result<(T, Usage)> {
        self.with_capture(session, tx, None, None, f)
    }

    pub(crate) fn with_mask_usage<T>(
        &self,
        session: &str,
        span: &crate::traffic::Span,
        f: impl FnOnce(&mut Cx<'_>) -> anyhow::Result<T>,
    ) -> anyhow::Result<(T, Usage)> {
        self.with_capture(session, true, None, Some(span), f)
    }

    pub(crate) fn with_reply_usage<T>(
        &self,
        session: &str,
        span: &crate::traffic::Span,
        f: impl FnOnce(&mut Cx<'_>) -> anyhow::Result<T>,
    ) -> anyhow::Result<(T, Usage)> {
        let mut input = span
            .learning_input
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.with_capture(
            session,
            false,
            input.as_mut().map(|i| &mut i.answer),
            None,
            f,
        )
    }

    fn with_capture<T>(
        &self,
        session: &str,
        tx: bool,
        answer: Option<&mut crate::learning::question::Answer>,
        failed_mask: Option<&crate::traffic::Span>,
        f: impl FnOnce(&mut Cx<'_>) -> anyhow::Result<T>,
    ) -> anyhow::Result<(T, Usage)> {
        let mut usage = Usage::default();
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Inner {
            vault,
            sessions,
            last_evict,
            suppressed,
        } = &mut *guard;
        if last_evict.elapsed() > Duration::from_secs(60) {
            let idle = Duration::from_secs(self.cfg.session_idle_hours * 3600);
            sessions.retain(|_, s| s.last_used.elapsed() < idle);
            *last_evict = Instant::now();
        }
        let sess = match sessions.entry(session.to_string()) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(e) => e.insert(Session::new(vault.load_session(session)?)),
        };
        sess.prune(suppressed);
        sess.last_used = Instant::now();
        let known_before = sess.known.len();
        let dirty_before = sess.dirty;
        if tx {
            vault.begin()?;
        }
        let opts = MaskOptions {
            scope: self.cfg.scope,
            owner: self.owner.clone(),
            ..MaskOptions::default()
        };
        let engine = self.engine();
        let result = f(&mut Cx {
            commands: Default::default(),
            disclosed: false,
            screening: false,
            answer,
            responses_evidence: None,
            responses_edits: None,
            usage: &mut usage,
            engine: &engine,
            occurrences: &self.occurrences,
            principal: &self.principal,
            vault: &mut *vault,
            session: &mut *sess,
            opts,
        })
        .and_then(|v| {
            sess.prune(suppressed);
            if sess.dirty {
                vault.save_session(session, &sess.known)?;
                sess.dirty = false;
            }
            if tx {
                vault.commit()?;
            }
            Ok(v)
        });
        match result {
            Ok(v) => Ok((v, usage)),
            Err(e) => {
                if tx {
                    let _ = vault.rollback();
                    sess.cache.clear();
                    sess.known.truncate(known_before);
                    sess.seen = sess.known.iter().cloned().collect();
                    sess.dirty = dirty_before;
                }
                // A rolled-back mask still used the cache. Store counts only.
                drop(guard);
                if let Some(span) = failed_mask {
                    span.add_mask_cache(usage.mask_cache);
                }
                Err(e)
            }
        }
    }
}

/// Доступ к движку, vault и сессии на время одной операции.
pub struct Cx<'a> {
    pub(crate) commands: crate::chat_commands::Active,
    pub(crate) disclosed: bool,
    pub(crate) screening: bool,
    answer: Option<&'a mut crate::learning::question::Answer>,
    pub(crate) responses_evidence: Option<crate::responses::Evidence>,
    // Outer option means capture is active; inner option marks available exact offsets.
    responses_edits: Option<Option<crate::responses::Edits>>,
    usage: &'a mut Usage,
    engine: &'a Engine,
    occurrences: &'a crate::occurrences::OccurrencePolicy,
    principal: &'a Principal,
    vault: &'a mut SqliteVault,
    session: &'a mut Session,
    pub opts: MaskOptions,
}

impl Cx<'_> {
    pub(crate) fn refresh_responses_knowledge(&mut self) -> bool {
        let known = &self.session.known;
        let last = std::mem::replace(&mut self.session.responses_known_cursor, known.len());
        let learned = known.get(last..).is_none_or(|new| {
            new.iter().any(|k| {
                kaponir_core::kinds::category(&k.kind) == kaponir_core::Category::Credential
            })
        });
        if learned {
            self.session.cache.clear();
        }
        learned
    }
    pub(crate) fn remember_response_id(&mut self, digest: [u8; 32]) {
        let ids = &mut self.session.response_ids;
        if !ids.contains(&digest) {
            if ids.len() >= 512 {
                ids.pop_front();
            }
            ids.push_back(digest);
        }
    }
    pub(crate) fn issued_response_id_policy(&self, digest: &[u8; 32], id: &str) -> Option<bool> {
        if !self.session.response_ids.contains(digest) {
            return None;
        }
        self.structural_id_entropy(id)
    }
    // Only whole-identifier statistical ambiguity qualifies for an issuer exception.
    // Actual rules, credentials, and session-known values never do.
    pub(crate) fn structural_id_entropy(&self, id: &str) -> Option<bool> {
        use kaponir_core::score::{UncertainAction, Verdict};
        if self.commands.may_match(id)
            || self.occurrences.may_have_grants(id)
            || self
                .session
                .known
                .iter()
                .any(|k| !k.text.is_empty() && id.contains(&k.text))
        {
            return None;
        }
        let policy = self.engine.policy();
        let mut would_mask = false;
        for c in self.engine.analyze(&Input::text(id)) {
            if !(c.start == 0
                && c.end == id.len()
                && !c.hard
                && c.recognizer == "secrets"
                && c.origin == kaponir_core::Origin::Builtin
                && c.evidence.iter().any(|e| e.source.starts_with("entropy:")))
            {
                return None;
            }
            would_mask |= match policy.thresholds(c.category).verdict(c.probability()) {
                Verdict::Mask => true,
                Verdict::Keep => false,
                Verdict::Uncertain => policy.uncertain == UncertainAction::Mask,
            };
        }
        Some(would_mask)
    }
    pub(crate) fn whole_rsa_enabled(&self) -> bool {
        self.engine.lexicon().whole_rsa_private_key
    }

    /// Check the whole outgoing request before releasing any named value. A
    /// credential may first occur in prose and only later in a tool's password field.
    fn screen(&mut self, text: &str, field: Option<&str>) -> bool {
        if !self.screening {
            return false;
        }
        if self.commands.open_in(text) {
            let mut protected: Vec<_> = self
                .engine
                .analyze(&Input::text(text))
                .iter()
                .filter(|c| c.requires_chat_mask())
                .map(|c| c.start..c.end)
                .collect();
            if let Some(c) = field.and_then(|name| {
                kaponir_recognizers::kv::credential_field(self.engine.lexicon(), name, text)
            }) {
                protected.push(c.start..c.end);
            }
            if let Some(edits) = self.occurrences.edits(text) {
                protected.extend(edits.additional_masks.into_iter().map(|c| c.start..c.end));
            }
            for known in &self.session.known {
                if kaponir_core::kinds::category(&known.kind) == kaponir_core::Category::Credential
                    && !known.text.is_empty()
                {
                    protected.extend(text.match_indices(&known.text).map(|(i, s)| i..i + s.len()));
                }
            }
            self.commands.protect_overlaps(text, &protected);
        }
        true
    }

    pub(crate) fn check_signed_text(&mut self, text: &str) -> anyhow::Result<()> {
        if self.screen(text, None) {
            return Ok(());
        }
        let mentions = self.commands.signed_mentions(text);
        if mentions.is_empty() {
            return Ok(());
        }
        // The signature covers the original bytes. Check only whether a named
        // part would need rewriting, without learning or allocating real tokens.
        let mut edits = self.occurrences.edits(text);
        self.commands.edits(text, &mut edits);
        let opts = MaskOptions {
            irreversible: true,
            journal: false,
            known: self.session.known.clone(),
            ..self.opts.clone()
        };
        let checked = self.engine.mask_without_s1_positioned(
            &Input::text(text),
            &opts,
            self.vault,
            &edits.unwrap_or_default(),
        )?;
        if checked
            .replacements
            .iter()
            .any(|m| mentions.iter().any(|r| r.start < m.end && m.start < r.end))
        {
            return Err(crate::chat_commands::Invalid("История содержит подписанный блок рассуждений, требующий маскирования. Отправьте вопрос без этого блока").into());
        }
        self.disclosed |= self.commands.open_in(text);
        Ok(())
    }

    pub(crate) fn configure_commands(
        &mut self,
        request: &crate::chat_commands::Request,
        chat: &str,
        recipient: &str,
        inferred: bool,
        auxiliary: bool,
    ) -> anyhow::Result<()> {
        self.commands = request.resolve(self.vault, chat, recipient, inferred, auxiliary)?;
        Ok(())
    }

    pub(crate) fn system_prompt(&self) -> anyhow::Result<Option<String>> {
        crate::system_prompt::load(self.vault)
    }

    pub(crate) fn reply_text(&mut self, slot: [u64; 2], wire: &str, restored: &str) {
        if let Some(answer) = &mut self.answer {
            answer.append(slot, wire);
        }
        self.reply().text(slot, wire, restored);
    }

    pub(crate) fn note_client_tool_call(&mut self, choice: u64) {
        self.usage.primary_tool_call |= choice == 0;
    }

    pub(crate) fn reply(&mut self) -> &mut crate::conversation::Reply {
        self.usage.reply.get_or_insert_with(Default::default)
    }

    pub(crate) fn mask_responses_edits(
        &mut self,
        text: &str,
        field: Option<&str>,
    ) -> anyhow::Result<(String, Option<crate::responses::Edits>)> {
        self.responses_edits = Some(Some(Default::default()));
        let r = if let Some(k) = field {
            self.mask_tool_field(k, text)
        } else {
            self.mask(text)
        };
        let edits = self.responses_edits.take().flatten();
        Ok((r?, edits))
    }
    /// Маскирует блок текста с кэшем сессии.
    pub fn mask(&mut self, text: &str) -> anyhow::Result<String> {
        if self.screen(text, None) {
            return Ok(text.to_string()); // Preflight does not look up the cache.
        }
        if text.trim().is_empty() {
            self.usage.mask_cache.bypassed += 1;
            return Ok(text.to_string());
        }
        // Permissions can expire within a chat. Never reuse a mask decision
        // for a matched document from an earlier request.
        if self.commands.may_match(text) || self.occurrences.may_have_grants(text) {
            self.usage.mask_cache.bypassed += 1;
            return Ok(self.mask_full(&Input::text(text))?.text);
        }
        let key = *blake3::hash(text.as_bytes()).as_bytes();
        if let Some(m) = self.session.cache.get(&key)
            && (self.responses_evidence.is_none() || m.responses_edits.is_some())
        {
            if let (Some(e), Some(edits)) = (&mut self.responses_evidence, &m.responses_edits) {
                e.observe_cached(text, edits)?;
            }
            if let Some(t) = &mut self.responses_edits {
                *t = m.responses_edits.clone();
            }
            self.usage.mask_cache.hits += 1;
            self.usage.add_cached(&m.usage);
            return Ok(m.text.clone());
        }
        self.usage.mask_cache.misses += 1;
        let m = self.mask_full(&Input::text(text))?;
        let responses_edits = if self.responses_evidence.is_some() {
            let edits = match &self.responses_edits {
                Some(t) => t.clone(),
                None => crate::responses::Edits::capture(&m)?,
            };
            let Some(edits) = edits else {
                return Ok(m.text);
            };
            Some(edits)
        } else {
            None
        };
        if self.session.cache.len() >= CACHE_LIMIT {
            self.session.cache.clear();
        }
        self.session.cache.insert(
            key,
            CachedMask {
                text: m.text.clone(),
                usage: Usage::masked(&m),
                responses_edits,
            },
        );
        Ok(m.text)
    }

    /// Маскирование с полным отчётом, без кэша. Значения из памяти сессии маскируются
    /// теми же токенами.
    pub fn mask_full(&mut self, input: &Input<'_>) -> anyhow::Result<Masked> {
        let edits = self.occurrences.edits(input.text);
        self.mask_with_edits(input, edits)
    }

    pub(crate) fn mask_tool_field(&mut self, key: &str, text: &str) -> anyhow::Result<String> {
        if self.screen(text, Some(key)) {
            return Ok(text.to_owned());
        }
        let Some(credential) =
            kaponir_recognizers::kv::credential_field(self.engine.lexicon(), key, text)
        else {
            return self.mask(text);
        };
        let mut edits = self.occurrences.edits(text).unwrap_or_default();
        self.usage.mask_cache.bypassed += 1;
        edits.additional_masks.push(credential);
        Ok(self.mask_with_edits(&Input::text(text), Some(edits))?.text)
    }

    fn mask_with_edits(
        &mut self,
        input: &Input<'_>,
        mut edits: Option<kaponir_core::engine::PositionEdits>,
    ) -> anyhow::Result<Masked> {
        self.commands.edits(input.text, &mut edits);
        let may_disclose = edits.as_ref().is_some_and(|e| !e.chat_open.is_empty());
        self.opts.known = std::mem::take(&mut self.session.known);
        let r = match edits {
            Some(edits) => {
                self.engine
                    .mask_without_s1_positioned(input, &self.opts, &mut *self.vault, &edits)
            }
            None => self
                .engine
                .mask_without_s1(input, &self.opts, &mut *self.vault),
        };
        self.session.known = std::mem::take(&mut self.opts.known);
        let mut m = r?;
        if let Some(t) = &mut self.responses_edits {
            *t = crate::responses::Edits::capture(&m)?;
        }
        if let Some(e) = &mut self.responses_evidence {
            e.observe(input.text, &m)?;
        }

        if may_disclose && !self.disclosed {
            self.disclosed = self.commands.open_in(&m.text);
        }
        self.usage.add(&Usage::masked(&m));
        self.session.learn(std::mem::take(&mut m.known));
        Ok(m)
    }

    pub fn restore(&mut self, text: &str, escape: Escape) -> anyhow::Result<String> {
        Ok(self.restore_full(text, escape)?.text)
    }

    pub fn restore_full(&mut self, text: &str, escape: Escape) -> anyhow::Result<Restored> {
        let mut r = self
            .engine
            .restore(text, self.principal, &*self.vault, escape)?;
        let mut u = Usage::restored(&r);
        u.raw_response_buf = crate::traffic::cap_str(text, 32_768);
        u.restored_response_buf = crate::traffic::cap_str(&r.text, 32_768);
        self.usage.add(&u);
        self.session.learn(std::mem::take(&mut r.known));
        Ok(r)
    }

    pub fn push(&mut self, r: &mut StreamRestorer, chunk: &str) -> anyhow::Result<String> {
        let out = r.push(self.engine, self.principal, &*self.vault, chunk)?;
        let stats = r.take_stats();
        let mut u = Usage::restored(&stats);
        u.raw_response_buf = crate::traffic::cap_str(chunk, 8192);
        u.restored_response_buf = crate::traffic::cap_str(&out, 8192);
        self.usage.add(&u);
        self.session.learn(stats.known);
        Ok(out)
    }

    pub fn flush(&mut self, r: &mut StreamRestorer) -> anyhow::Result<String> {
        let out = r.flush(self.engine, self.principal, &*self.vault)?;
        let stats = r.take_stats();
        let mut u = Usage::restored(&stats);
        u.restored_response_buf = crate::traffic::cap_str(&out, 8192);
        self.usage.add(&u);
        self.session.learn(stats.known);
        Ok(out)
    }

    pub(crate) fn finish_stream(&mut self) {
        self.usage.record_finish(true);
    }

    /// Извлекает счётчики токенов LLM (`prompt_tokens`/`input_tokens`, `completion_tokens`/`output_tokens`)
    /// из JSON-ответа или SSE-чанка OpenAI / Anthropic.
    pub fn record_token_usage(&mut self, v: &serde_json::Value) {
        if let Some(finished) = crate::opencode::completion_status(v) {
            self.usage.record_finish(finished);
        }
        let usage_obj = v.get("usage").or_else(|| v.pointer("/message/usage"));
        let Some(u) = usage_obj else {
            return;
        };
        let prompt = u
            .get("prompt_tokens")
            .or_else(|| u.get("input_tokens"))
            .and_then(|x| x.as_u64())
            .unwrap_or(0);
        let completion = u
            .get("completion_tokens")
            .or_else(|| u.get("output_tokens"))
            .and_then(|x| x.as_u64())
            .unwrap_or(0);
        let total = u
            .get("total_tokens")
            .and_then(|x| x.as_u64())
            .unwrap_or(prompt + completion);
        self.usage.prompt_tokens = self.usage.prompt_tokens.max(prompt);
        self.usage.completion_tokens = self.usage.completion_tokens.max(completion);
        self.usage.total_tokens = self
            .usage
            .total_tokens
            .max(total)
            .max(self.usage.prompt_tokens + self.usage.completion_tokens);
    }

    pub(crate) fn streams(&mut self) -> &mut HashMap<String, StreamRestorer> {
        &mut self.session.streams
    }
}

#[cfg(test)]
mod mask_cache_metrics_tests {
    use super::*;
    use crate::traffic::{MaskCache, Span};

    fn fixture() -> State {
        State::new(
            Engine::builder([9; 32]).build().unwrap(),
            SqliteVault::open_in_memory(&[1; 32]).unwrap(),
            "test",
            ProxyConfig::default(),
        )
        .unwrap()
    }

    #[test]
    fn mask_cache_records_plain_text_hits_and_respects_session_and_rule_resets() {
        let st = fixture();
        let request = |session, screening| {
            let span = Span::new(st.traffic.clone(), "openai");
            let (_, usage) = st
                .with_mask_usage(session, &span, |cx| {
                    if screening {
                        cx.screening = true;
                        cx.mask("example")?;
                        cx.screening = false;
                    }
                    cx.mask("  ")?;
                    cx.mask("example")
                })
                .unwrap();
            assert_eq!(usage.replacements, 0);
            assert_eq!(usage.cached_replacements, 0);
            span.add(&usage);
            span.finish();
            usage.mask_cache
        };
        let miss = MaskCache {
            misses: 1,
            bypassed: 1,
            ..Default::default()
        };
        let hit = MaskCache {
            hits: 1,
            bypassed: 1,
            ..Default::default()
        };
        assert_eq!(request("first", true), miss);
        assert_eq!(request("first", false), hit);
        assert_eq!(request("second", false), miss);
        st.replace_engine(Engine::builder([9; 32]).build().unwrap());
        assert_eq!(request("first", false), miss);
        let t = st.traffic.snapshot().total.usage.mask_cache;
        assert_eq!(
            t,
            MaskCache {
                hits: 1,
                misses: 3,
                bypassed: 4,
                measured_requests: 4
            }
        );
    }

    #[test]
    fn rolled_back_attempts_count_once_and_do_not_prime_the_cache() {
        let st = fixture();
        let span = Span::new(st.traffic.clone(), "openai");
        let failed: anyhow::Result<((), Usage)> = st.with_mask_usage("s", &span, |cx| {
            cx.mask("example")?;
            anyhow::bail!("fixture rollback")
        });
        assert!(failed.is_err());
        drop(span);
        let span = Span::new(st.traffic.clone(), "openai");
        let (_, usage) = st
            .with_mask_usage("s", &span, |cx| cx.mask("example"))
            .unwrap();
        assert_eq!(usage.mask_cache.misses, 1);
        span.add(&usage);
        span.finish();
        drop(span);
        let t = st.traffic.snapshot().total.usage.mask_cache;
        assert_eq!((t.hits, t.misses, t.measured_requests), (0, 2, 2));
    }
}
