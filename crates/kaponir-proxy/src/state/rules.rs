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

impl RuleEditError {
    pub fn from_edit(err: anyhow::Error) -> Self {
        // A vault transaction or a legacy Control method may wrap a typed error.
        match err.downcast::<Self>() {
            Ok(typed) => typed,
            Err(err) if err.to_string() == "rule_list_changed" => Self::Conflict(err),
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
            return Err(RuleEditError::Conflict(anyhow::anyhow!(
                "rule_list_changed"
            )));
        }
    }
    Ok(())
}

impl State {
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
