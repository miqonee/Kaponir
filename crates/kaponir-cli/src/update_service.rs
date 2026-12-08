//! One release check per server. Browser polling only reads the local snapshot.
use crate::{update, update_manifest as releases};
use anyhow::{Context, Result, ensure};
use kaponir_core::OFFICIAL_RELEASE_VERSION as RELEASE;
use kaponir_proxy::updates::{AgentOutcome, AgentPoll, CheckMode, SettingsChange, UpdateManager};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::watch;

pub(crate) const OPERATION: &str = "community-update-operation.json";
pub(crate) const AGENT_KEY: &str = "community-update-agent.key";
const SETTINGS: &str = "community-update-settings.json";
const HOUR: Duration = Duration::from_secs(3600);
const AGENT_TTL: Duration = Duration::from_secs(45);

pub(crate) fn nonce() -> Result<String> {
    let mut bytes = [0u8; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("random generator unavailable"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

pub(crate) fn read<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(
            serde_json::from_slice(&bytes).context("invalid saved update state")?,
        )),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

// Only installation-local state lives here. Settings exports never transfer a host registration.
pub(crate) fn save(path: &Path, value: &impl Serialize) -> Result<()> {
    let dir = path.parent().context("missing update state directory")?;
    let tmp = dir.join(format!(".update-{}.tmp", nonce()?));
    let mut options = fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    let result = (|| -> Result<()> {
        file.write_all(&serde_json::to_vec(value)?)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)?;
        #[cfg(unix)]
        fs::File::open(dir)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub(crate) struct Operation {
    pub id: String,
    pub version: String,
    pub previous: String,
    pub phase: Phase,
    pub detail: Option<String>,
}
#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Phase {
    Queued,
    Cancelled,
    Installing,
    Restarting,
    Succeeded,
    RolledBack,
    Failed,
    RecoveryRequired,
}
impl Phase {
    fn active(self) -> bool {
        matches!(self, Self::Queued | Self::Installing | Self::Restarting)
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct UpdatePolicy {
    mode: CheckMode,
    enabled: bool,
}
impl Default for UpdatePolicy {
    fn default() -> Self {
        Self {
            mode: CheckMode::Hourly,
            enabled: true,
        }
    }
}
impl UpdatePolicy {
    fn scheduled_mode(self) -> CheckMode {
        if self.enabled {
            self.mode
        } else {
            CheckMode::Manual
        }
    }
}
#[derive(Default, Clone, Serialize, Deserialize)]
struct Settings {
    #[serde(flatten)]
    policy: UpdatePolicy,
    latest: Option<String>,
    last_check: Option<u64>,
    last_success: Option<u64>,
    last_error: Option<String>,
    changelog: Option<CachedNotes>,
}
#[derive(Clone, Serialize, Deserialize)]
struct CachedNotes {
    version: String,
    body: String,
}
#[derive(Serialize)]
struct NotesStatus<'a> {
    version: &'a str,
    body: Option<&'a str>,
    cached: bool,
}
impl Settings {
    fn notes_version<'a>(&'a self, installed: Option<&'a str>) -> Option<&'a str> {
        self.latest
            .as_deref()
            .or(installed)
            .filter(|version| releases::parse_version(version).is_ok())
    }

    fn remember_notes(&mut self, installed: Option<&str>, body: Option<String>) -> bool {
        if let Some((version, body)) = self.notes_version(installed).zip(body) {
            self.changelog = Some(CachedNotes {
                version: version.to_owned(),
                body,
            });
            true
        } else {
            // Keep only the previously fetched copy for this exact release.
            if let Some(notes) = &self.changelog
                && self.notes_version(installed) != Some(notes.version.as_str())
            {
                self.changelog = None;
            }
            false
        }
    }

    fn notes<'a>(&'a self, installed: Option<&'a str>, fresh: bool) -> Option<NotesStatus<'a>> {
        let version = self.notes_version(installed)?;
        let body = self
            .changelog
            .as_ref()
            .filter(|notes| notes.version == version)
            .map(|notes| notes.body.as_str());
        Some(NotesStatus {
            version,
            body,
            cached: body.is_some() && !fresh,
        })
    }
}

struct ReleaseCheck {
    latest: Option<String>,
    reason: &'static str,
    notes: Option<String>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Deployment {
    Source,
    Standalone,
    Compose,
    Manual,
}
struct State {
    settings: Settings,
    check: Option<tokio::task::JoinHandle<()>>,
    reason: &'static str,
    error: Option<String>,
    notes_fresh: bool,
    heartbeat: Option<Instant>,
}
impl State {
    fn agent_connected(&self) -> bool {
        self.heartbeat
            .is_some_and(|time| time.elapsed() < AGENT_TTL)
    }
}
pub(crate) struct Service {
    home: PathBuf,
    deployment: Deployment,
    state: Mutex<State>,
    mode: watch::Sender<CheckMode>,
    restart: watch::Sender<bool>,
}
async fn schedule(mut rx: watch::Receiver<CheckMode>, interval: Duration, check: impl Fn()) {
    loop {
        let mode = *rx.borrow_and_update();
        if mode != CheckMode::Manual {
            check();
        }
        if mode == CheckMode::Hourly {
            tokio::select! {
                _ = tokio::time::sleep(interval) => continue,
                changed = rx.changed() => if changed.is_err() { return; },
            }
        } else if rx.changed().await.is_err() {
            return;
        }
    }
}

impl Service {
    pub(crate) fn new(
        home: PathBuf,
        supervised: bool,
    ) -> Result<(Arc<Self>, watch::Receiver<bool>)> {
        let (mut settings, initial_error) = match read::<Settings>(&home.join(SETTINGS)) {
            Ok(settings) => (settings.unwrap_or_default(), None),
            Err(e) => (
                Settings {
                    policy: UpdatePolicy {
                        mode: CheckMode::Manual,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                Some(format!("Could not read update settings: {e}")),
            ),
        };
        let initial_error = initial_error.or_else(|| settings.last_error.clone());
        let mut reason = if initial_error.is_some() {
            "check_failed"
        } else {
            "unchecked"
        };
        if let (Some(current), Some(latest)) = (RELEASE, settings.latest.as_deref())
            && releases::parse_version(latest)
                .ok()
                .zip(releases::parse_version(current).ok())
                .is_some_and(|(a, b)| a <= b)
        {
            settings.latest = None;
            if initial_error.is_none() {
                reason = "current";
            }
        }
        let deployment = if RELEASE.is_none() {
            Deployment::Source
        } else if update::inside_container() {
            Deployment::Compose
        } else if supervised {
            Deployment::Standalone
        } else {
            Deployment::Manual
        };
        let (mode, rx) = watch::channel(settings.policy.scheduled_mode());
        let (restart, shutdown) = watch::channel(false);
        let service = Arc::new(Self {
            home,
            deployment,
            mode,
            restart,
            state: Mutex::new(State {
                settings,
                check: None,
                reason,
                error: initial_error,
                notes_fresh: false,
                heartbeat: None,
            }),
        });
        let controller = Arc::clone(&service);
        tokio::spawn(async move {
            schedule(rx, HOUR, || {
                let mut st = controller.lock();
                if st.settings.policy.scheduled_mode() != CheckMode::Manual {
                    controller.start_check(&mut st);
                }
            })
            .await;
        });
        Ok((service, shutdown))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    fn lock_operation(&self) -> Result<fs::File> {
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(self.home.join("community-update-operation.lock"))?;
        file.try_lock()
            .context("another update request is being processed")?;
        Ok(file)
    }
    fn operation(&self) -> Result<Option<Operation>> {
        read(&self.home.join(OPERATION))
    }

    fn start_check(self: &Arc<Self>, st: &mut State) {
        if st.check.is_some() {
            return;
        }
        let controller = Arc::clone(self);
        st.check = Some(tokio::spawn(async move {
            let result = controller.discover().await;
            let mut st = controller.lock();
            // A disabled check may have completed while waiting for the settings lock.
            if st.check.as_ref().map(|task| task.id()) != Some(tokio::task::id()) {
                return;
            }
            st.check = None;
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            st.settings.last_check = Some(now);
            match result {
                Ok(check) => {
                    st.settings.latest = check.latest;
                    st.settings.last_success = Some(now);
                    st.notes_fresh = st.settings.remember_notes(RELEASE, check.notes);
                    st.reason = check.reason;
                    st.error = None;
                }
                Err(e) => {
                    st.notes_fresh = false;
                    st.error = Some(format!("{e:#}"));
                    st.reason = "check_failed";
                }
            }
            st.settings.last_error = st.error.clone();
            if let Err(e) = save(&controller.home.join(SETTINGS), &st.settings) {
                st.error = Some(format!("Could not save update check: {e}"));
            }
        }));
    }
    async fn discover(&self) -> Result<ReleaseCheck> {
        let key = update::verification_trust(None)?;
        let current = RELEASE.unwrap_or("0.0.0");
        let discovery = releases::discover_release(&key, current, RELEASE.is_some()).await?;
        let Some(new) = discovery.update else {
            return Ok(ReleaseCheck {
                latest: None,
                reason: "current",
                notes: discovery.installed_notes,
            });
        };
        let m = new.manifest;
        let reason = match self.deployment {
            Deployment::Source => "source",
            Deployment::Manual => "manual",
            _ if option_env!("KAPONIR_UPDATE_COMPAT_EPOCH").and_then(|s| s.parse().ok())
                != Some(m.data_compat) =>
            {
                "migration"
            }
            Deployment::Compose => "ready",
            Deployment::Standalone => {
                #[cfg(target_os = "linux")]
                {
                    let base = releases::installed_release(&key, current).await?;
                    if base.data_compat != m.data_compat {
                        "migration"
                    } else {
                        let asset = update::host_asset(&base)?.clone();
                        tokio::task::spawn_blocking(move || {
                            crate::update_binary::verify_installed(
                                &std::env::current_exe()?,
                                &asset,
                            )
                        })
                        .await??;
                        "ready"
                    }
                }
                #[cfg(not(target_os = "linux"))]
                {
                    "manual"
                }
            }
        };
        Ok(ReleaseCheck {
            latest: Some(m.version),
            reason,
            notes: new.changelog,
        })
    }
    fn reason(&self, state: &State) -> &'static str {
        if !state.settings.policy.enabled {
            return "disabled";
        }
        // A cached release still has a manual update path after a restart in manual-check mode.
        // Managed installs must verify the current deployment again before offering installation.
        if state.reason == "unchecked" && state.settings.latest.is_some() {
            match self.deployment {
                Deployment::Source => return "source",
                Deployment::Manual => return "manual",
                _ => {}
            }
        }
        if self.deployment == Deployment::Compose
            && state.reason == "ready"
            && !state.agent_connected()
        {
            "agent"
        } else {
            state.reason
        }
    }
    fn snapshot(&self, state: &State) -> Result<Value> {
        let reason = self.reason(state);
        Ok(json!({
            "installed": RELEASE.unwrap_or(kaponir_core::PRODUCT_VERSION),
            "official": RELEASE.is_some(),
            "agent_connected": state.agent_connected(),
            "mode": state.settings.policy.mode,
            "enabled": state.settings.policy.enabled,
            "latest": state.settings.latest,
            "changelog": state.settings.notes(RELEASE, state.notes_fresh),
            "last_check": state.settings.last_check,
            "last_success": state.settings.last_success,
            "checking": state.check.is_some(),
            "error": state.error,
            "reason": reason,
            "can_install": reason == "ready",
            "operation": self.operation()?,
        }))
    }

    #[cfg(target_os = "linux")]
    async fn install_standalone(&self, op: &Operation, exe: &Path) -> Result<()> {
        let key = update::verification_trust(None)?;
        let next = releases::installed_release(&key, &op.version).await?;
        ensure!(
            releases::parse_version(&next.version)? > releases::parse_version(&op.previous)?,
            "expected a newer release"
        );
        let epoch = option_env!("KAPONIR_UPDATE_COMPAT_EPOCH")
            .context("missing data epoch")?
            .parse()?;
        update::install_binary(&key, &op.previous, epoch, &next, exe, |old, new| {
            save(
                &self.home.join("community-update-recovery.json"),
                &(op.id.clone(), old, new),
            )
        })
        .await?;
        let mut restarting = op.clone();
        restarting.phase = Phase::Restarting;
        save(&self.home.join(OPERATION), &restarting)?;
        self.restart.send_replace(true);
        Ok(())
    }
}

impl UpdateManager for Service {
    fn status(&self) -> Result<Value> {
        self.snapshot(&self.lock())
    }
    fn configure(self: Arc<Self>, change: SettingsChange) -> Result<Value> {
        ensure!(
            change.mode.is_some() || change.enabled.is_some(),
            "missing update setting"
        );
        let mut st = self.lock();
        let old = st.settings.policy;
        let policy = UpdatePolicy {
            mode: change.mode.unwrap_or(old.mode),
            enabled: change.enabled.unwrap_or(old.enabled),
        };
        if old != policy {
            let mut next = st.settings.clone();
            next.policy = policy;
            let enable_changed = old.enabled != policy.enabled;
            let _operation_guard = enable_changed.then(|| self.lock_operation()).transpose()?;
            // A queued request must not survive a disable/re-enable cycle, even after a restart.
            if enable_changed
                && let Some(mut op) = self.operation()?
                && op.phase == Phase::Queued
            {
                op.phase = Phase::Cancelled;
                save(&self.home.join(OPERATION), &op)?;
            }
            if !policy.enabled {
                next.latest = None;
                next.last_error = None;
            }
            save(&self.home.join(SETTINGS), &next)?;
            st.settings = next;
            if old.scheduled_mode() != policy.scheduled_mode() {
                self.mode.send_replace(policy.scheduled_mode());
            }
            if old.enabled && !policy.enabled {
                if let Some(check) = st.check.take() {
                    check.abort();
                }
                st.reason = "unchecked";
                st.error = None;
                st.notes_fresh = false;
            }
        }
        self.snapshot(&st)
    }
    fn check(self: Arc<Self>) -> Result<Value> {
        let mut st = self.lock();
        ensure!(st.settings.policy.enabled, "Community updates are disabled");
        self.start_check(&mut st);
        self.snapshot(&st)
    }
    fn install(self: Arc<Self>, version: String) -> Result<Value> {
        releases::parse_version(&version)?;
        let st = self.lock();
        ensure!(st.settings.policy.enabled, "Community updates are disabled");
        let _guard = self.lock_operation()?;
        if let Some(op) = self.operation()? {
            ensure!(
                op.phase != Phase::RecoveryRequired,
                "Inspect the interrupted update before retrying"
            );
            if op.phase.active() {
                ensure!(op.version == version, "another update is in progress");
                return self.snapshot(&st);
            }
        }
        ensure!(
            self.reason(&st) == "ready" && st.settings.latest.as_ref() == Some(&version),
            "Check the release and installation status before updating"
        );
        let op = Operation {
            id: nonce()?,
            version,
            previous: RELEASE.context("official release required")?.to_owned(),
            phase: if self.deployment == Deployment::Compose {
                Phase::Queued
            } else {
                Phase::Installing
            },
            detail: None,
        };
        #[cfg(target_os = "linux")]
        let target = (self.deployment == Deployment::Standalone)
            .then(std::env::current_exe)
            .transpose()?;
        save(&self.home.join(OPERATION), &op)?;
        #[cfg(target_os = "linux")]
        if let Some(target) = target {
            let service = Arc::clone(&self);
            tokio::spawn(async move {
                if let Err(e) = service.install_standalone(&op, &target).await {
                    let mut failed = op;
                    // A failure after the rename can leave the on-disk binary ahead of this process.
                    failed.phase = if crate::update_binary::preflight(&target).is_ok() {
                        Phase::Failed
                    } else {
                        Phase::RecoveryRequired
                    };
                    failed.detail = Some(format!("{e:#}"));
                    if let Err(e) = save(&service.home.join(OPERATION), &failed) {
                        eprintln!("kaponir: cannot record update result: {e}");
                    }
                }
            });
        }
        self.snapshot(&st)
    }
    fn agent_authorized(&self, token: &str) -> bool {
        if self.deployment != Deployment::Compose || token.len() != 64 {
            return false;
        }
        let Ok(Some(expected)) = read::<String>(&self.home.join(AGENT_KEY)) else {
            return false;
        };
        let Ok(expected) = blake3::Hash::from_hex(expected.trim()) else {
            return false;
        };
        blake3::hash(token.as_bytes()) == expected
    }
    fn poll(&self, agent: AgentPoll) -> Result<Value> {
        ensure!(
            Some(agent.installed.as_str()) == RELEASE,
            "host and running proxy version differ"
        );
        let mut st = self.lock();
        st.heartbeat = Some(Instant::now());
        let _guard = self.lock_operation()?;
        let mut op = self.operation()?;
        if let Some(op) = op.as_mut() {
            if let Some(report) = agent.report {
                if op.id == report.id && op.phase.active() {
                    op.phase = match report.outcome {
                        AgentOutcome::Installed if op.version == agent.installed => {
                            Phase::Succeeded
                        }
                        AgentOutcome::RolledBack if op.previous == agent.installed => {
                            Phase::RolledBack
                        }
                        AgentOutcome::Failed => Phase::Failed,
                        _ => Phase::RecoveryRequired,
                    };
                    save(&self.home.join(OPERATION), op)?;
                }
            } else if op.phase == Phase::Queued {
                op.phase = if st.settings.policy.enabled {
                    Phase::Installing
                } else {
                    Phase::Cancelled
                };
                save(&self.home.join(OPERATION), op)?;
            }
        }
        Ok(json!({"job":op.filter(|op|op.phase==Phase::Installing)}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[test]
    fn notes_cache_survives_old_settings_and_remains_bound_to_the_target_release() {
        let mut settings: Settings = serde_json::from_value(json!({
            "mode":"manual", "latest":"1.2.4", "last_success":1733640000,
        }))
        .unwrap();
        let notes = settings.notes(Some("1.2.3"), false).unwrap();
        assert_eq!(notes.version, "1.2.4");
        assert_eq!(notes.body, None);
        assert!(!notes.cached);

        assert!(settings.remember_notes(Some("1.2.3"), Some("Release notes".into())));
        assert!(!settings.notes(Some("1.2.3"), true).unwrap().cached);
        let mut settings: Settings =
            serde_json::from_value(serde_json::to_value(&settings).unwrap()).unwrap();
        assert!(!settings.remember_notes(Some("1.2.3"), None));
        let notes = settings.notes(Some("1.2.3"), false).unwrap();
        assert_eq!(notes.body, Some("Release notes"));
        assert!(notes.cached);

        // Installed the offered version, then restarted without a live check.
        settings.latest = None;
        let notes = settings.notes(Some("1.2.4"), false).unwrap();
        assert_eq!(notes.body, Some("Release notes"));
        assert!(notes.cached);
        assert_eq!(settings.notes(Some("1.2.3"), false).unwrap().body, None);
        assert!(settings.notes(None, false).is_none()); // Not an official build.

        // A failed notes fetch for a new tag must not reuse the previous text.
        settings.latest = Some("1.2.5".into());
        assert!(!settings.remember_notes(Some("1.2.4"), None));
        let notes = settings.notes(Some("1.2.4"), false).unwrap();
        assert_eq!(notes.version, "1.2.5");
        assert_eq!(notes.body, None);
        assert!(!notes.cached);
        assert!(settings.remember_notes(Some("1.2.4"), Some(String::new())));
        assert_eq!(settings.notes(Some("1.2.4"), true).unwrap().body, Some(""));
    }

    #[tokio::test(start_paused = true)]
    async fn disabling_cancels_a_check_and_queued_install_and_preserves_the_schedule() {
        let home = std::env::temp_dir().join(format!("kaponir-checks-{}", nonce().unwrap()));
        fs::create_dir(&home).unwrap();
        // The original persisted settings have a schedule and no enable flag.
        save(&home.join(SETTINGS), &json!({"mode":"startup"})).unwrap();
        let (service, _) = Service::new(home.clone(), false).unwrap();
        assert_eq!(service.status().unwrap()["enabled"], true);
        let pending = tokio::spawn(std::future::pending());
        let check = pending.abort_handle();
        service.lock().check = Some(pending);
        save(
            &home.join(OPERATION),
            &Operation {
                id: nonce().unwrap(),
                version: "2.0.0".into(),
                previous: "1.0.0".into(),
                phase: Phase::Queued,
                detail: None,
            },
        )
        .unwrap();
        let s = service
            .clone()
            .configure(SettingsChange {
                enabled: Some(false),
                mode: None,
            })
            .unwrap();
        assert_eq!(s["operation"]["phase"], "cancelled");
        assert_eq!(s["checking"], false);
        assert!(service.clone().check().is_err());
        assert!(service.clone().install("2.0.0".into()).is_err());
        tokio::task::yield_now().await;
        assert!(check.is_finished());
        let (restarted, _) = Service::new(home.clone(), false).unwrap();
        tokio::time::advance(HOUR * 2).await;
        let s = restarted.status().unwrap();
        assert_eq!(s["enabled"], false);
        assert_eq!(s["mode"], "startup");
        assert_eq!(s["checking"], false);
        assert_eq!(s["last_check"], Value::Null);
        let mut queued = restarted.operation().unwrap().unwrap();
        queued.phase = Phase::Queued;
        save(&home.join(OPERATION), &queued).unwrap();
        let s = restarted
            .configure(SettingsChange {
                enabled: Some(true),
                mode: Some(CheckMode::Manual),
            })
            .unwrap();
        assert_eq!(s["operation"]["phase"], "cancelled");
        fs::remove_dir_all(home).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn changes_of_mode_and_hourly_checks_run_without_a_browser() {
        let checks = Arc::new(AtomicU32::new(0));
        let (mode, rx) = watch::channel(CheckMode::Manual);
        let count = checks.clone();
        let task = tokio::spawn(schedule(rx, HOUR, move || {
            count.fetch_add(1, Ordering::Relaxed);
        }));
        tokio::task::yield_now().await;
        mode.send_replace(CheckMode::Startup);
        tokio::task::yield_now().await;
        assert_eq!(checks.load(Ordering::Relaxed), 1);
        tokio::time::advance(HOUR).await;
        assert_eq!(checks.load(Ordering::Relaxed), 1);
        mode.send_replace(CheckMode::Hourly);
        tokio::task::yield_now().await;
        assert_eq!(checks.load(Ordering::Relaxed), 2);
        tokio::time::advance(HOUR).await;
        tokio::task::yield_now().await;
        assert_eq!(checks.load(Ordering::Relaxed), 3);
        mode.send_replace(CheckMode::Manual);
        tokio::task::yield_now().await;
        tokio::time::advance(HOUR * 2).await;
        assert_eq!(checks.load(Ordering::Relaxed), 3);
        drop(mode);
        task.await.unwrap();
    }
}
