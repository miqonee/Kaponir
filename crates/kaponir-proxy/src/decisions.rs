//! Bridge a scoped rule-file replacement and its SQLite effects.
//!
//! Persist a small encrypted intent first. Under BEGIN IMMEDIATE, verify that
//! nobody recovered or replaced it, stage the SQLite changes, then publish the
//! file. The SQLite commit consumes the intent. If the process stops in between,
//! only the exact published revision authorizes replay. Recovery never writes TOML.
pub mod journal;

use crate::{RuleChange, RuleEditError, RuleSet, State, discovery, learning};
use anyhow::{Result, ensure};
use kaponir_core::rules::RuleAction;
use kaponir_core::{Engine, Scope, discover::Profile, rules::Rule};
use kaponir_vault::{JournalRow, SqliteVault};
use serde::{Deserialize, Serialize};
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
    decision: Option<SavedDecision>,
    #[serde(default)]
    observations: i64,
    automatic: bool,
}

/// The on-disk JSON remains compatible with decisions and pending intents
/// written before these fields were typed. A null rule_id never grants undo.
#[derive(Serialize, Deserialize)]
struct SavedDecision {
    action: RuleAction,
    kind: String,
    scope: Scope,
    rule_id: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "read_snapshot"
    )]
    rule: Option<Rule>,
    #[serde(skip_serializing_if = "Option::is_none")]
    domain: Option<String>,
    created: u64,
}

// Do not silently drop unknown fields or fill absent ones when proving ownership.
fn read_snapshot<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<Rule>, D::Error> {
    use serde::de::Error;
    let raw = serde_json::Value::deserialize(d)?;
    let rule: Rule = serde_json::from_value(raw.clone()).map_err(D::Error::custom)?;
    if serde_json::to_value(&rule).map_err(D::Error::custom)? != raw {
        return Err(D::Error::custom("rule_was_edited"));
    }
    Ok(Some(rule))
}

fn digest(value: &impl Serialize) -> Result<String> {
    Ok(blake3::hash(&serde_json::to_vec(value)?)
        .to_hex()
        .to_string())
}

/// Only one current decision can be rolled back. When replacing it, retain
/// one proof per retired rule ID in its scope, including generated suffixes.
/// Old vaults already contain the current snapshot and need no migration.
#[derive(Serialize, Deserialize)]
struct LiteralOwner {
    rule_id: String,
    disabled_digest: String,
}

impl LiteralOwner {
    fn key(id: i64, scope: Scope) -> String {
        format!("review-owner:detector:{id}:{}", scope.as_str())
    }

    fn history(v: &SqliteVault, id: i64, scope: Scope) -> Result<Vec<Self>> {
        match v.app_record(&Self::key(id, scope))? {
            Some(bytes) => Ok(serde_json::from_slice(&bytes)?),
            None => Ok(Vec::new()),
        }
    }

    fn archive(self, v: &SqliteVault, id: i64, scope: Scope) -> Result<()> {
        let mut history = Self::history(v, id, scope)?;
        history.retain(|entry| entry.rule_id != self.rule_id);
        history.push(self);
        v.put_app_record(
            &Self::key(id, scope),
            "review-owner",
            &serde_json::to_vec(&history)?,
        )?;
        Ok(())
    }

    fn from_decision(decision: &SavedDecision) -> Result<Option<(Scope, Self)>> {
        let (Some(id), Some(mut disabled)) = (decision.rule_id.as_deref(), decision.rule.clone())
        else {
            return Ok(None);
        };
        ensure!(disabled.id == id, "rule_was_edited");
        disabled.disabled = true;
        Ok(Some((
            decision.scope,
            Self {
                rule_id: id.into(),
                disabled_digest: digest(&disabled)?,
            },
        )))
    }
}

impl Update {
    pub fn new(row: &JournalRow, status: &str) -> Result<Self> {
        Ok(Self {
            id: row.id,
            before: digest(row)?,
            status: status.into(),
            decision: None,
            observations: row.count,
            automatic: false,
        })
    }

    fn reviewed(mut self, decision: SavedDecision, automatic: bool) -> Self {
        self.decision = Some(decision);
        self.automatic = automatic;
        self
    }

    fn apply(&self, v: &SqliteVault) -> Result<()> {
        let key = format!("detector:{}", self.id);
        let current = format!("review-decision:{key}");
        let covered = matches!(self.status.as_str(), "masked" | "kept");
        if covered {
            // An external edit is not a verified rollback. Its previous
            // snapshot must never become proof for a retained generation.
            if v.app_record(&format!("review-covered:{key}"))?.is_none()
                && let Some(previous) = v.app_record(&current)?
                && let Some((scope, owner)) =
                    LiteralOwner::from_decision(&serde_json::from_slice(&previous)?)?
            {
                owner.archive(v, self.id, scope)?;
            }
            if self.decision.is_none() {
                // A shared template or duplicate has no individual undo action.
                v.delete_app_record(&current)?;
            }
        }
        if let Some(decision) = &self.decision {
            v.put_app_record(&current, "review-decision", &serde_json::to_vec(decision)?)?;
            if self.automatic && decision.rule_id.is_some() {
                learning::count_applied_rule(v)?;
            }
        }
        set_status(v, self.id, &self.status)?;
        if covered {
            journal::Link::record(v, self.id, self.decision.as_ref(), self.observations)?;
        }
        Ok(())
    }
}

/// Also used inside an existing grouped review transaction.
pub(crate) fn set_status(v: &SqliteVault, id: i64, status: &str) -> Result<()> {
    write_status(v, id, status)?;
    v.delete_app_record(&format!("review-covered:detector:{id}"))?;
    Ok(())
}

// The caller either deletes the old coverage link or replaces it in the
// same transaction. Both transitions invalidate any outstanding deferral.
fn write_status(v: &SqliteVault, id: i64, status: &str) -> Result<()> {
    ensure!(
        v.set_journal_status(id, status)?,
        journal::DecisionError::Stale
    );
    v.delete_app_record(&format!("review-deferred:detector:{id}"))?;
    Ok(())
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

    // IDs survive expiration without reuse. A newer observation or manual
    // decision still invalidates the snapshot of the entire selection.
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
        v.transaction(|| {
            ensure!(self.current(v)?, stale());
            self.apply(v)
        })
    }
}

fn stale() -> RuleEditError {
    RuleEditError::Conflict(journal::DecisionError::Stale.into())
}

const LAST_SKIPPED: &str = "rule-decision:last-skipped:v1";

/// Keep one encrypted notice. Its schema deliberately excludes finding IDs,
/// values, rule paths, error strings, revisions and the original intent.
#[derive(Debug, Serialize, Deserialize)]
pub struct RecoveryNotice {
    scope: Scope,
    operation: Operation,
    reason: SkipReason,
    at_ms: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Operation {
    Journal,
    Discovery,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SkipReason {
    RevisionChanged,
    SourceChanged,
}

impl std::fmt::Display for RecoveryNotice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let operation = match self.operation {
            Operation::Journal => "journal",
            Operation::Discovery => "discovery",
        };
        let reason = match self.reason {
            SkipReason::RevisionChanged => "rule revision changed",
            SkipReason::SourceChanged => "source changed",
        };
        write!(
            f,
            "{operation} recovery skipped in {} at {} ms ({reason})",
            self.scope.as_str(),
            self.at_ms
        )
    }
}

pub fn last_skipped_recovery(v: &SqliteVault) -> Result<Option<RecoveryNotice>> {
    v.app_record(LAST_SKIPPED)?
        .map(|bytes| serde_json::from_slice(&bytes).map_err(Into::into))
        .transpose()
}

pub fn recover(v: &SqliteVault, revision: impl FnOnce(Scope) -> Result<String>) -> Result<()> {
    if v.app_record(PENDING)?.is_none() {
        return Ok(());
    }
    let notice = v.transaction(|| -> anyhow::Result<_> {
        let Some(bytes) = v.app_record(PENDING)? else {
            return Ok(None);
        };
        let pending: Intent = serde_json::from_slice(&bytes)?;
        let reason = if revision(pending.scope)? != pending.revision {
            Some(SkipReason::RevisionChanged)
        } else if !pending.effect.current(v)? {
            Some(SkipReason::SourceChanged)
        } else {
            pending.effect.apply(v)?;
            None
        };
        let notice = reason.map(|reason| RecoveryNotice {
            scope: pending.scope,
            operation: match pending.effect {
                Effect::Journal(_) => Operation::Journal,
                Effect::Discovery { .. } => Operation::Discovery,
            },
            reason,
            at_ms: crate::traffic::now_ms(),
        });
        if let Some(notice) = &notice {
            v.put_app_record(
                LAST_SKIPPED,
                "rule-decision-skipped",
                &serde_json::to_vec(notice)?,
            )?;
        }
        v.delete_app_record(PENDING)?;
        Ok(notice)
    })?;
    if let Some(notice) = notice {
        eprintln!("Kaponir: {notice}");
    }
    Ok(())
}

pub fn commit(
    v: &SqliteVault,
    scope: Scope,
    prepared: Prepared<'_>,
    effect: Effect,
    published: &mut Option<Engine>,
) -> Result<()> {
    let intent = Intent {
        id: crate::rule_policy::random_id()?,
        scope,
        revision: prepared.revision.unwrap_or_default(),
        effect,
    };
    let bytes = if intent.revision.is_empty() {
        None
    } else {
        let bytes = serde_json::to_vec(&intent)?;
        v.transaction(|| {
            ensure!(v.app_record(PENDING)?.is_none(), stale());
            v.put_app_record(PENDING, "rule-decision-pending", &bytes)?;
            Ok(())
        })?;
        Some(bytes)
    };
    let result = v.transaction(|| {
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
        let _ = v.transaction(|| -> anyhow::Result<_> {
            if v.app_record(PENDING)?.as_ref() == Some(&bytes) {
                v.delete_app_record(PENDING)?;
            }
            Ok(())
        });
    }
    result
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

pub use crate::rule_policy::scope_file;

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
        change: RuleChange<'_>,
        effect: Effect,
    ) -> Result<(), RuleEditError> {
        let ctl = self.control.as_deref().ok_or(RuleEditError::ReadOnly)?;
        self.recover_decisions().map_err(RuleEditError::Internal)?;
        let prepared = ctl.prepare_decision(scope, revision, change)?;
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
