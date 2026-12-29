//! Bridge a scoped rule-file replacement and its SQLite effects.
//!
//! Persist a small encrypted intent first. Under BEGIN IMMEDIATE, verify that
//! nobody recovered or replaced it, stage the SQLite changes, then publish the
//! file. The SQLite commit consumes the intent. If the process stops in between,
//! only the exact published revision authorizes replay. Recovery never writes TOML.
use crate::{Control, RuleChange, RuleEditError, RuleSet, State, discovery, learning};
use anyhow::{Result, anyhow, ensure};
use kaponir_core::{
    Engine, Scope,
    discover::Profile,
    rules::{RuleAction, RuleFile},
};
use kaponir_vault::{JournalRow, SqliteVault};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

const PENDING: &str = "rule-decision:pending:v1";

/// The file-backed adapter computes this revision from the rendered TOML.
/// Adapters without persistent rule storage can omit it.
pub struct Prepared<'a> {
    pub revision: Option<String>,
    pub publish: Box<dyn FnOnce() -> Result<Engine, RuleEditError> + 'a>,
}

#[derive(Serialize, Deserialize)]
struct Intent {
    id: String,
    scope: Scope,
    revision: String,
    effect: Effect,
}

#[derive(Serialize, Deserialize)]
pub enum Effect {
    Journal(Vec<Update>),
    Discovery { before: String, after: Box<Profile> },
}

#[derive(Serialize, Deserialize)]
pub struct Update {
    id: i64,
    before: String,
    status: String,
    decision: Option<Value>,
    automatic: bool,
}

fn digest(value: &impl Serialize) -> Result<String> {
    Ok(blake3::hash(&serde_json::to_vec(value)?)
        .to_hex()
        .to_string())
}

impl Update {
    pub fn new(row: &JournalRow, status: &str) -> Result<Self> {
        Ok(Self {
            id: row.id,
            before: digest(row)?,
            status: status.into(),
            decision: None,
            automatic: false,
        })
    }

    pub(crate) fn reviewed(mut self, decision: Value, automatic: bool) -> Self {
        self.decision = Some(decision);
        self.automatic = automatic;
        self
    }

    fn apply(&self, v: &SqliteVault) -> Result<()> {
        ensure!(v.set_journal_status(self.id, &self.status)?, "review_stale");
        let key = format!("detector:{}", self.id);
        if let Some(decision) = &self.decision {
            v.put_app_record(
                &format!("review-decision:{key}"),
                "review-decision",
                &serde_json::to_vec(decision)?,
            )?;
            if self.automatic && decision["rule_id"].is_string() {
                learning::count_applied_rule(v)?;
            }
        }
        v.delete_app_record(&format!("review-deferred:{key}"))?;
        Ok(())
    }
}

impl Effect {
    pub fn journal(rows: &[JournalRow], status: &str) -> Result<Self> {
        Ok(Self::Journal(
            rows.iter()
                .map(|r| Update::new(r, status))
                .collect::<Result<_>>()?,
        ))
    }

    pub fn discovery(before: &Profile, after: Profile) -> Result<Self> {
        Ok(Self::Discovery {
            before: digest(before)?,
            after: Box::new(after),
        })
    }

    /// Unified review leaves the old rule disabled on rollback. A subsequent
    /// journal/CLI decision must keep it intact and own a distinct rule. Only
    /// the saved snapshot with exactly that one change authorizes this path.
    pub fn reapply_rolled_back(
        &mut self,
        scope: Scope,
        change: &mut RuleChange<'_>,
        file: impl FnOnce() -> Result<RuleFile>,
        record: impl Fn(&str) -> Result<Option<Vec<u8>>>,
    ) -> Result<Option<String>, RuleEditError> {
        let (Self::Journal(rows), RuleChange::Extend { rules, .. }) = (self, change) else {
            return Ok(None);
        };
        if rules.is_empty() || rows.iter().all(|row| row.decision.is_some()) {
            return Ok(None);
        }
        let file = file().map_err(RuleEditError::Internal)?;
        let disabled: HashMap<_, _> = file
            .rules
            .iter()
            .filter(|r| r.disabled)
            .map(|r| (r.id.as_str(), r))
            .collect();
        if disabled.is_empty() {
            return Ok(None);
        }
        let mut updates: HashMap<_, _> = rows
            .iter_mut()
            .filter(|r| r.decision.is_none())
            .map(|r| (format!("review-{}", r.id), r))
            .collect();
        let mut revision = None;
        for rule in rules {
            if !disabled.contains_key(rule.id.as_str()) {
                continue;
            }
            let Some(row) = updates.remove(&rule.id) else {
                continue;
            };
            let edited = || RuleEditError::Conflict(anyhow!("rule_was_edited"));
            let bytes = record(&format!("review-decision:detector:{}", row.id))
                .map_err(RuleEditError::Internal)?
                .ok_or_else(edited)?;
            let saved: Value = serde_json::from_slice(&bytes).map_err(|_| edited())?;
            let id = saved["rule_id"].as_str().ok_or_else(edited)?;
            let previous = disabled.get(id).ok_or_else(edited)?;
            let mut expected = saved["rule"].clone();
            if saved["scope"] != json!(scope)
                || !expected.is_object()
                || previous.value != rule.value
            {
                return Err(edited());
            }
            expected["disabled"] = json!(true);
            if json!(previous) != expected {
                return Err(edited());
            }
            if revision.is_none() {
                revision = Some(RuleSet::file_revision(&file).map_err(RuleEditError::Internal)?);
            }
            // A retry against the same prior decision gets the same replacement ID.
            let suffix = digest(&saved).map_err(RuleEditError::Internal)?;
            rule.id = format!("{}-{}", rule.id, &suffix[..32]);
            row.decision = Some(json!({
                "action":rule.action, "kind":rule.kind, "scope":scope, "rule_id":rule.id,
                "rule":rule, "created":crate::traffic::now_ms()
            }));
        }
        Ok(revision)
    }

    // Validate the entire selection before updating any row. Journal IDs can be
    // reused after expiration, and a newer manual decision always takes priority.
    fn current(&self, v: &SqliteVault) -> Result<bool> {
        match self {
            Self::Journal(rows) => {
                let expected: HashMap<_, _> = rows.iter().map(|r| (r.id, &r.before)).collect();
                if expected.len() != rows.len() {
                    return Ok(false);
                }
                let ids: Vec<_> = expected.keys().copied().collect();
                for chunk in ids.chunks(256) {
                    let stored = v.journal_rows_by_id(chunk)?;
                    if stored.len() != chunk.len() {
                        return Ok(false);
                    }
                    for row in stored {
                        if digest(&row)? != *expected[&row.id] {
                            return Ok(false);
                        }
                    }
                }
                Ok(true)
            }
            Self::Discovery { before, .. } => Ok(digest(&discovery::load(v)?)? == *before),
        }
    }

    fn apply(&self, v: &SqliteVault) -> Result<()> {
        match self {
            Self::Journal(rows) => rows.iter().try_for_each(|r| r.apply(v)),
            Self::Discovery { after, .. } => discovery::save(v, after),
        }
    }

    pub fn save(&self, v: &SqliteVault) -> Result<()> {
        learning::transaction(v, || {
            ensure!(self.current(v)?, stale());
            self.apply(v)
        })
    }
}

fn stale() -> RuleEditError {
    RuleEditError::Conflict(anyhow!("review_stale"))
}

pub fn recover(v: &SqliteVault, revision: impl FnOnce(Scope) -> Result<String>) -> Result<()> {
    if v.app_record(PENDING)?.is_none() {
        return Ok(());
    }
    learning::transaction(v, || {
        let Some(bytes) = v.app_record(PENDING)? else {
            return Ok(());
        };
        let pending: Intent = serde_json::from_slice(&bytes)?;
        if revision(pending.scope)? == pending.revision && pending.effect.current(v)? {
            pending.effect.apply(v)?;
        }
        v.delete_app_record(PENDING)?;
        Ok(())
    })
}

pub fn commit(
    v: &SqliteVault,
    scope: Scope,
    prepared: Prepared<'_>,
    effect: Effect,
    published: &mut Option<Engine>,
) -> Result<()> {
    let intent = Intent {
        id: crate::review::random_id()?,
        scope,
        revision: prepared.revision.unwrap_or_default(),
        effect,
    };
    let bytes = if intent.revision.is_empty() {
        None
    } else {
        let bytes = serde_json::to_vec(&intent)?;
        learning::transaction(v, || {
            ensure!(v.app_record(PENDING)?.is_none(), stale());
            v.put_app_record(PENDING, "rule-decision-pending", &bytes)?;
            Ok(())
        })?;
        Some(bytes)
    };
    let result = learning::transaction(v, || {
        if let Some(bytes) = &bytes {
            ensure!(v.app_record(PENDING)?.as_ref() == Some(bytes), stale());
            v.delete_app_record(PENDING)?;
        }
        ensure!(intent.effect.current(v)?, stale());
        intent.effect.apply(v)?;
        *published = Some((prepared.publish)()?);
        Ok(())
    });
    if result.is_err()
        && published.is_none()
        && let Some(bytes) = bytes
    {
        // A failed publish cannot be completed by replay. Only remove our own intent.
        let _ = learning::transaction(v, || {
            if v.app_record(PENDING)?.as_ref() == Some(&bytes) {
                v.delete_app_record(PENDING)?;
            }
            Ok(())
        });
    }
    result
}

/// A matching journal status alone cannot confirm a retry. The requested
/// scope must still contain the active rule for this value and kind.
pub fn pending_rules(
    rows: &mut Vec<JournalRow>,
    action: RuleAction,
    kind: Option<&str>,
    file: impl FnOnce() -> Result<RuleFile>,
) -> Result<(), RuleEditError> {
    let status = match action {
        RuleAction::Mask => "masked",
        RuleAction::Keep => "kept",
    };
    if rows.iter().any(|row| row.status == status) {
        let file = file().map_err(RuleEditError::Internal)?;
        // A grouped decision can share a single rule across several IDs.
        let active: HashSet<_> = file
            .rules
            .iter()
            .filter(|rule| {
                !rule.disabled && rule.action == action && rule.id.starts_with("review-")
            })
            .filter_map(|rule| Some((rule.value.as_deref()?, rule.kind.as_str())))
            .collect();
        let domains: HashSet<_> = file
            .corp
            .domains
            .iter()
            .map(String::as_str)
            .chain(file.rules.iter().filter_map(|rule| rule.domain_host()))
            .map(|host| host.trim_matches('.').to_ascii_lowercase())
            .collect();
        for row in rows.iter().filter(|row| row.status == status) {
            let kind = match action {
                RuleAction::Mask => kind.unwrap_or(&row.kind).to_ascii_uppercase(),
                RuleAction::Keep => "KEEP".into(),
            };
            let matches = if kind == "DOM" {
                row.domain_target()
                    .is_some_and(|host| domains.contains(&host.to_ascii_lowercase()))
            } else {
                active.contains(&(row.value.as_str(), kind.as_str()))
            };
            if !matches {
                return Err(stale());
            }
        }
    }
    only_open(rows, status)
}

/// Explicit IDs also select closed rows. A contradictory action must go
/// through rollback or reopen first.
pub fn only_open(rows: &mut Vec<JournalRow>, status: &str) -> Result<(), RuleEditError> {
    let mut ids = HashSet::new();
    if rows
        .iter()
        .any(|r| r.status != "open" && r.status != status)
    {
        return Err(stale());
    }
    rows.retain(|r| r.status == "open" && ids.insert(r.id));
    Ok(())
}

pub fn has_template(
    file: &kaponir_core::rules::RuleFile,
    rule: &kaponir_core::rules::Rule,
) -> bool {
    file.rules.iter().any(|r| {
        !r.disabled
            && r.action == rule.action
            && r.kind == rule.kind
            && r.template == rule.template
            && r.case_sensitive == rule.case_sensitive
    })
}

pub fn scope_file(ctl: &dyn Control, scope: Scope) -> Result<kaponir_core::rules::RuleFile> {
    Ok(ctl
        .rules()?
        .into_iter()
        .find(|set| set.scope == scope)
        .map(|set| set.file)
        .unwrap_or_default())
}

impl State {
    pub(crate) fn recover_decisions(&self) -> Result<()> {
        let Some(ctl) = self.control.as_deref() else {
            return Ok(());
        };
        self.with_vault(|_, v| recover(v, |scope| RuleSet::file_revision(&scope_file(ctl, scope)?)))
    }

    /// The caller holds rule_changes. Building and installing an engine both
    /// take place outside the vault mutex. Only publication runs inside it.
    pub(crate) fn decide_locked(
        &self,
        scope: Scope,
        revision: Option<&str>,
        mut change: RuleChange<'_>,
        mut effect: Effect,
    ) -> Result<(), RuleEditError> {
        let ctl = self.control.as_deref().ok_or(RuleEditError::ReadOnly)?;
        self.recover_decisions().map_err(RuleEditError::Internal)?;
        let checked = effect.reapply_rolled_back(
            scope,
            &mut change,
            || scope_file(ctl, scope),
            |key| self.with_vault(|_, v| Ok(v.app_record(key)?)),
        )?;
        let prepared = ctl.prepare_decision(scope, revision.or(checked.as_deref()), change)?;
        let mut published = None;
        let result = self.with_vault(|_, v| commit(v, scope, prepared, effect, &mut published));
        if let Some(engine) = published {
            self.replace_engine(engine);
            if result.is_err() {
                // Publication succeeded but SQLite did not commit. Try now, then
                // leave any surviving intent to startup or periodic maintenance.
                let _ = self.recover_decisions();
            }
        }
        result.map_err(|e| {
            e.downcast::<RuleEditError>()
                .unwrap_or_else(RuleEditError::Internal)
        })
    }
}
