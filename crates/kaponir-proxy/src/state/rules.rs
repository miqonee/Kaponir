//! Serializing rule writers is separate from the short engine swap. Never publish
//! a candidate until the control has committed its matching file.
use super::State;
use crate::{RuleEditFields, RuleEditor, RulePattern, RuleReader, RuleSet};
use kaponir_core::{
    Scope,
    rules::{PublicPack, Rule},
};

/// One change to a single scope. `Extend` preserves existing corporate domains.
pub enum RuleChange<'a> {
    Extend {
        rules: Vec<Rule>,
        domains: &'a [String],
    },
    ManagedDomains(&'a kaponir_core::rules::CorpSection),
    /// Journal approval of both literals and owned domains in one file revision.
    WithManagedDomains {
        rules: Vec<Rule>,
        corp: &'a kaponir_core::rules::CorpSection,
    },
    Emails(Vec<Rule>),
    Domains(&'a [String]),
    Packs(&'a [PublicPack]),
    Disabled {
        indices: &'a [usize],
        disabled: bool,
    },
}

impl RuleChange<'_> {
    pub fn add(rule: Rule) -> Self {
        Self::Extend {
            rules: vec![rule],
            domains: &[],
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RuleEditError {
    #[error("read_only")]
    ReadOnly,
    #[error(transparent)]
    Conflict(anyhow::Error),
    #[error(transparent)]
    Internal(anyhow::Error),
    #[error(transparent)]
    Edit(anyhow::Error),
}

#[derive(Debug, thiserror::Error)]
#[error("could not load config.toml")]
struct ConfigurationFailure;

impl RuleEditError {
    pub fn configuration(err: anyhow::Error) -> Self {
        Self::Internal(err.context(ConfigurationFailure))
    }

    /// Keep actionable context without exposing a path or a TOML excerpt.
    pub(crate) fn internal_message(err: &anyhow::Error) -> String {
        match err.downcast_ref::<ConfigurationFailure>() {
            Some(config) => config.to_string(),
            None => "rule_edit_failed".into(),
        }
    }

    pub fn revision_conflict() -> Self {
        Self::Conflict(kaponir_decisions::DecisionError::RevisionConflict.into())
    }

    pub fn from_edit(err: anyhow::Error) -> Self {
        // A vault transaction or a legacy Control method may wrap a typed error.
        match err.downcast::<Self>() {
            Ok(typed) => typed,
            Err(err) if err.is::<std::io::Error>() => Self::Internal(err),
            Err(err) => Self::Edit(err),
        }
    }
}

fn check_rule_revision(
    ctl: &dyn RuleReader,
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
            return Err(RuleEditError::revision_conflict());
        }
    }
    Ok(())
}

impl State {
    fn pending_rule_refresh(&self) -> anyhow::Result<bool> {
        let Some(ctl) = self.control.as_deref() else {
            return Ok(false);
        };
        let Some(stamp) = ctl.rule_files_stamp()? else {
            return Ok(false);
        };
        let Some(revision) = self.engine().rule_revision() else {
            return Ok(false);
        };
        Ok(*self
            .verified_rules
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            != Some((stamp, revision)))
    }

    /// The common case only stats the three scoped files. File reads and engine
    /// compilation happen off the executor, serialized with other publishers.
    pub(crate) async fn ensure_current_rules(self: &std::sync::Arc<Self>) -> anyhow::Result<()> {
        if !self.pending_rule_refresh()? {
            return Ok(());
        }
        let state = self.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = state.rule_changes.blocking_lock();
            if !state.pending_rule_refresh()? {
                return Ok(());
            }
            let ctl = state
                .control
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("read_only"))?;
            state.recover_decisions()?;
            for _ in 0..3 {
                let Some(before) = ctl.rule_files_stamp()? else {
                    return Ok(());
                };
                let sets = ctl.rules()?;
                let revision = RuleSet::combined_revision(sets.iter().map(|s| (s.scope, &s.file)))?;
                let replacement = (state.engine().rule_revision() != Some(revision))
                    .then(|| ctl.build_engine())
                    .transpose()?;
                if ctl.rule_files_stamp()? != Some(before)
                    || replacement
                        .as_ref()
                        .is_some_and(|e| e.rule_revision() != Some(revision))
                {
                    continue;
                }
                if let Some(engine) = replacement {
                    state.replace_engine(engine);
                }
                crate::learning::reconcile_coverage(&state, &sets)?;
                crate::decisions::journal::Journal::locked(&state).reconcile_coverage()?;
                if ctl.rule_files_stamp()? != Some(before) {
                    continue;
                }
                *state
                    .verified_rules
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((before, revision));
                return Ok(());
            }
            anyhow::bail!(RuleEditError::revision_conflict())
        })
        .await?
    }

    /// Only consumers of the journal need to check the observation queue.
    /// Keep SQLite and rule compilation off the forwarding path.
    pub(crate) async fn ensure_current_observations(
        self: &std::sync::Arc<Self>,
    ) -> anyhow::Result<()> {
        if self.control.is_none() || !self.with_vault(|_, v| Ok(v.has_journal_rechecks()?))? {
            return Ok(());
        }
        let state = self.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = state.rule_changes.blocking_lock();
            let active = crate::rule_policy::active_rules(&state)?;
            crate::decisions::journal::Journal::locked(&state).reconcile_observations(&active)?;
            Ok(())
        })
        .await?
    }

    pub(crate) fn reload_rules(&self, ctl: &dyn RuleEditor) -> anyhow::Result<()> {
        self.replace_engine(ctl.build_engine()?);
        Ok(())
    }

    /// For callers already holding rule_changes (including review and learning).
    /// Call outside with_vault, since replace_engine invalidates session caches.
    pub(crate) fn publish_rules(
        &self,
        scope: Scope,
        revision: Option<&str>,
        change: RuleChange<'_>,
    ) -> Result<(), RuleEditError> {
        let ctl = self.control.as_deref().ok_or(RuleEditError::ReadOnly)?;
        check_rule_revision(ctl, scope, revision)?;
        let engine = ctl.edit_rules(scope, revision, change)?;
        self.replace_engine(engine);
        Ok(())
    }

    pub(crate) fn add_rule_locked(&self, scope: Scope, rule: Rule) -> anyhow::Result<()> {
        self.publish_rules(scope, None, RuleChange::add(rule))?;
        Ok(())
    }

    pub(crate) fn set_rule_disabled_locked(
        &self,
        scope: Scope,
        index: usize,
        revision: &str,
        disabled: bool,
    ) -> anyhow::Result<()> {
        self.publish_rules(
            scope,
            Some(revision),
            RuleChange::Disabled {
                indices: &[index],
                disabled,
            },
        )?;
        Ok(())
    }

    // Training is optional. A failed refresh must not turn a committed rule into an
    // apparent failure; the already-published engine still has all the new rules.
    pub(crate) fn train_after_rules(&self) {
        if let Some(ctl) = self.control.as_deref()
            && matches!(ctl.auto_train_s1(), Ok(true))
            && self.reload_rules(ctl).is_err()
        {
            eprintln!("Kaponir: S1 refresh failed after rule change");
        }
    }

    async fn edit_rules(
        &self,
        scope: Scope,
        revision: Option<&str>,
        change: RuleChange<'_>,
    ) -> Result<(), RuleEditError> {
        let _rules = self.rule_changes.lock().await;
        self.publish_rules(scope, revision, change)
    }

    pub(crate) async fn add_rule(&self, scope: Scope, rule: Rule) -> Result<(), RuleEditError> {
        self.edit_rules(scope, None, RuleChange::add(rule)).await
    }

    pub(crate) async fn add_emails(
        &self,
        scope: Scope,
        rules: Vec<Rule>,
        revision: Option<&str>,
    ) -> Result<(), RuleEditError> {
        self.edit_rules(scope, revision, RuleChange::Emails(rules))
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
        self.edit_rules(scope, revision, RuleChange::Domains(domains))
            .await
    }

    pub(crate) async fn set_public_packs(
        &self,
        scope: Scope,
        packs: &[PublicPack],
        revision: &str,
    ) -> Result<(), RuleEditError> {
        self.edit_rules(scope, Some(revision), RuleChange::Packs(packs))
            .await
    }

    pub(crate) async fn set_rules_disabled(
        &self,
        scope: Scope,
        indices: &[usize],
        revision: &str,
        disabled: bool,
    ) -> Result<(), RuleEditError> {
        self.edit_rules(
            scope,
            Some(revision),
            RuleChange::Disabled { indices, disabled },
        )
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
}
