//! Decisions on detector findings. The CLI and the two HTTP interfaces submit
//! the same journal rows here. HTTP authorization, presentation and learning
//! proposals stay with their callers.
pub mod automatic;
mod linked;
mod rules;
pub(crate) use rules::CoverageError;

#[derive(Debug, thiserror::Error)]
#[error("use_domain_rules")]
pub struct MissingDomain(pub i64);

use super::{Effect, SavedDecision, Update, commit, has_template, only_open, scope_file};
use crate::{DecisionStore, RuleChange, RuleEditError, RuleSet, State, rule_policy::domains};
use anyhow::{Result, anyhow};
use kaponir_core::{
    Scope,
    rules::{Rule, RuleAction},
};
use kaponir_vault::{JournalRow, SqliteVault};
use serde::Deserialize;
use serde_json::json;
use std::collections::HashSet;

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Mask,
    Keep,
    Dismiss,
}

#[derive(Clone, Copy)]
pub struct Decision<'a> {
    pub action: Action,
    pub scope: Scope,
    pub kind: Option<&'a str>,
}

impl Decision<'_> {
    fn status(self) -> &'static str {
        match self.action {
            Action::Mask => "masked",
            Action::Keep => "kept",
            Action::Dismiss => "dismissed",
        }
    }

    fn is_domain(self, row: &JournalRow) -> bool {
        self.action == Action::Mask && self.kind.unwrap_or(&row.kind).eq_ignore_ascii_case("DOM")
    }
}

#[derive(Clone, Copy)]
enum CoveragePolicy {
    Explicit,
    Occurrence,
}

pub struct Outcome {
    /// Includes acknowledged retries, as required by the journal API.
    pub closed: usize,
    /// Only newly handled rows are printed by the CLI.
    pub changed: Vec<JournalRow>,
    pub status: &'static str,
    pub(crate) already_covered: bool,
}

enum Backend<'a> {
    Local(&'a dyn DecisionStore, &'a SqliteVault),
    Proxy(&'a State),
}

pub struct Journal<'a>(Backend<'a>);

type EditResult<T> = Result<T, RuleEditError>;

#[derive(Debug, thiserror::Error, Clone, Copy)]
pub(super) enum DecisionError {
    #[error("review_stale")]
    Stale,
    #[error("rule_was_edited")]
    Edited,
    #[error("type_format_conflict")]
    InvalidKind,
    #[error("invalid_action")]
    InvalidAction,
    #[error("entry_not_active")]
    Inactive,
    #[error("invalid_classification_response")]
    InvalidResponse,
}

fn invalid(code: DecisionError) -> RuleEditError {
    RuleEditError::Edit(code.into())
}

impl<'a> Journal<'a> {
    /// The caller opens the vault and recovers pending decisions first.
    pub fn local(control: &'a dyn DecisionStore, vault: &'a SqliteVault) -> Self {
        Self(Backend::Local(control, vault))
    }

    /// The caller holds State::rule_changes for selection and publication.
    pub(crate) fn locked(state: &'a State) -> Self {
        Self(Backend::Proxy(state))
    }

    fn control(&self) -> EditResult<&dyn DecisionStore> {
        match self.0 {
            Backend::Local(ctl, _) => Ok(ctl),
            Backend::Proxy(st) => Ok(st.control.as_deref().ok_or(RuleEditError::ReadOnly)?),
        }
    }

    fn vault<T>(&self, f: impl FnOnce(&SqliteVault) -> Result<T>) -> EditResult<T> {
        match self.0 {
            Backend::Local(_, v) => f(v),
            Backend::Proxy(st) => st.with_vault(|_, v| f(v)),
        }
        .map_err(|e| {
            e.downcast::<RuleEditError>()
                .unwrap_or_else(RuleEditError::Internal)
        })
    }

    fn publish(
        &self,
        scope: Scope,
        revision: &str,
        change: RuleChange<'_>,
        effect: Effect,
    ) -> EditResult<()> {
        match self.0 {
            Backend::Proxy(st) => st.decide_locked(scope, Some(revision), change, effect),
            Backend::Local(ctl, _) => {
                let ready = ctl.prepare_decision(scope, Some(revision), change)?;
                self.vault(|v| commit(v, scope, ready, effect, &mut None))
            }
        }
    }

    fn saved(&self, id: i64) -> EditResult<Option<SavedDecision>> {
        self.vault(|v| {
            v.app_record(&format!("review-decision:detector:{id}"))?
                .map(|bytes| serde_json::from_slice(&bytes).map_err(Into::into))
                .transpose()
        })
    }

    /// An explicit ID may refer to a closed row. Shape selection never does.
    pub fn select(
        &self,
        ids: &[i64],
        shape: Option<&str>,
        of_kind: Option<&str>,
    ) -> EditResult<Vec<JournalRow>> {
        let mut seen = HashSet::new();
        let unique: Vec<_> = ids.iter().copied().filter(|id| seen.insert(*id)).collect();
        self.vault(|v| {
            let mut rows = v.journal_rows_by_id(&unique)?;
            if let Some(shape) = shape {
                rows.extend(
                    v.open_journal_by_shape(shape, of_kind)?
                        .into_iter()
                        .filter(|r| !seen.contains(&r.id)),
                );
            }
            rows.sort_by_key(|r| std::cmp::Reverse((r.count, r.last_seen)));
            Ok(rows)
        })
    }

    pub fn decide(&self, rows: Vec<JournalRow>, decision: Decision<'_>) -> EditResult<Outcome> {
        self.apply(rows, decision, false, CoveragePolicy::Explicit)
    }

    pub(crate) fn review(
        &self,
        row: JournalRow,
        decision: Decision<'_>,
        automatic: bool,
    ) -> EditResult<Outcome> {
        self.apply(vec![row], decision, automatic, CoveragePolicy::Occurrence)
    }

    fn apply(
        &self,
        mut rows: Vec<JournalRow>,
        decision: Decision<'_>,
        automatic: bool,
        policy: CoveragePolicy,
    ) -> EditResult<Outcome> {
        let closed = rows.len();
        let status = decision.status();
        let already_covered = match decision.action {
            Action::Dismiss => {
                only_open(&mut rows, status)?;
                if !rows.is_empty() {
                    self.vault(|v| Effect::journal(&rows, status)?.save(v))?;
                }
                false
            }
            Action::Mask | Action::Keep => {
                self.apply_rules(&mut rows, decision, automatic, policy)?
            }
        };
        Ok(Outcome {
            closed,
            changed: rows,
            status,
            already_covered,
        })
    }

    pub(crate) fn reopen(&self, row: &JournalRow) -> EditResult<()> {
        if row.status == "open" && self.saved(row.id)?.is_some_and(|d| d.rule_id.is_none()) {
            return Ok(());
        }
        if row.status != "dismissed" {
            return Err(invalid(DecisionError::InvalidAction));
        }
        self.vault(|v| Effect::journal(std::slice::from_ref(row), "open")?.save(v))
    }

    /// Undo only the exact rule owned by this row. A repeated rollback must
    /// not touch a rule subsequently enabled by hand.
    pub(crate) fn rollback(&self, row: &JournalRow) -> EditResult<()> {
        let edited = || invalid(DecisionError::Edited);
        let saved = self.saved(row.id)?.ok_or_else(edited)?;
        let id = saved.rule_id.as_deref().ok_or_else(edited)?;
        if row.status == "open" {
            return Ok(());
        }
        if !matches!(row.status.as_str(), "masked" | "kept") {
            return Err(invalid(DecisionError::Inactive));
        }
        let scope = saved.scope;
        let mut file = scope_file(self.control()?, scope).map_err(RuleEditError::Internal)?;
        let revision = RuleSet::file_revision(&file).map_err(RuleEditError::Internal)?;
        let effect =
            Effect::journal(std::slice::from_ref(row), "open").map_err(RuleEditError::Internal)?;
        if let Some(domain) = saved.domain.as_deref() {
            if !domains::remove(&mut file.corp, domain, id).map_err(RuleEditError::Edit)? {
                return self.vault(|v| effect.save(v));
            }
            self.publish(
                scope,
                &revision,
                RuleChange::ManagedDomains(&file.corp),
                effect,
            )
        } else {
            let (index, rule) = file
                .rules
                .iter()
                .enumerate()
                .find(|(_, r)| r.id == id)
                .ok_or_else(edited)?;
            if Some(json!(rule)) != saved.rule.as_ref().map(|r| json!(r)) {
                return Err(edited());
            }
            self.publish(
                scope,
                &revision,
                RuleChange::Disabled {
                    indices: &[index],
                    disabled: true,
                },
                effect,
            )
        }
    }

    /// Return the number of matching open rows and whether a rule was added.
    pub fn template(&self, scope: Scope, template: &str, note: &str) -> EditResult<(usize, bool)> {
        let (re, _) = kaponir_recognizers::rules::compile_template(template)
            .map_err(|e| RuleEditError::Edit(anyhow!("template: {e}")))?;
        let re = regex::RegexBuilder::new(&format!("^(?:{re})$"))
            .case_insensitive(true)
            .build()
            .map_err(|e| RuleEditError::Edit(e.into()))?;
        let rule = Rule {
            template: Some(template.into()),
            note: note.into(),
            ..Rule::default()
        };
        let mut rows = self.vault(|v| Ok(v.journal(Some("open"), usize::MAX >> 1)?))?;
        rows.retain(|row| row.covered_by(|word| re.is_match(word)));
        let effect = Effect::journal(&rows, "masked").map_err(RuleEditError::Internal)?;
        let file = scope_file(self.control()?, scope).map_err(RuleEditError::Internal)?;
        let add = !has_template(&file, &rule);
        if add {
            let revision = RuleSet::file_revision(&file).map_err(RuleEditError::Internal)?;
            self.publish(scope, &revision, RuleChange::add(rule), effect)?;
        } else {
            self.vault(|v| effect.save(v))?;
        }
        Ok((rows.len(), add))
    }
}
