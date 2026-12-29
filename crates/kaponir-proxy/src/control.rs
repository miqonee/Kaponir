//! Host interfaces. Only the server wiring needs the complete Control.
use crate::{
    DataPackSetting, RuleChange, RuleEditError, RuleEditFields, RulePattern, RuleSet, decisions,
};
use kaponir_core::{Engine, Scope, rules::Rule};

/// Read the scoped rule sets, without access to the application settings.
pub trait RuleReader: Send + Sync {
    fn rules(&self) -> anyhow::Result<Vec<RuleSet>>;
}

/// Prepare a journal or discovery decision against a known revision.
pub trait DecisionStore: RuleReader {
    /// Prepare a journal or discovery decision before taking the SQLite writer lock.
    fn prepare_decision<'a>(
        &'a self,
        scope: Scope,
        revision: Option<&'a str>,
        change: RuleChange<'a>,
    ) -> Result<decisions::Prepared<'a>, RuleEditError>;
}

/// Interactive edits and engine publication for the rule management API.
pub trait RuleEditor: DecisionStore {
    /// A cheap change hint for file-backed hosts. The server verifies the
    /// normalized content against the engine before acknowledging a new hint.
    fn rule_files_stamp(&self) -> anyhow::Result<Option<u64>> {
        Ok(None)
    }

    /// Проверяет (правило компилируется) и добавляет правило в конец контура.
    fn add_rule(&self, scope: Scope, rule: Rule) -> anyhow::Result<()>;
    fn append_email_rules(&self, _scope: Scope, _rules: Vec<Rule>) -> anyhow::Result<()> {
        anyhow::bail!("read_only")
    }
    /// Return the engine for this edit. File-backed controls must validate the
    /// entire candidate before committing. In-memory adapters can use the default.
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
}

/// Installed data packs, independent of the public exceptions in a rule file.
pub trait PackManager: Send + Sync {
    fn data_packs(&self) -> anyhow::Result<Option<Vec<DataPackSetting>>> {
        Ok(None)
    }
    fn toggle_pack(&self, _key: &str, _enabled: bool) -> anyhow::Result<Engine> {
        anyhow::bail!("pack management unavailable")
    }
}

/// Import and export the application settings bundle.
pub trait SettingsTransfer: Send + Sync {
    fn export_settings(&self, _include_secrets: bool) -> anyhow::Result<serde_json::Value> {
        anyhow::bail!("settings transfer is unavailable")
    }
    fn import_settings(&self, _bundle: serde_json::Value) -> anyhow::Result<()> {
        anyhow::bail!("settings transfer is unavailable")
    }
}

/// Model configuration and optional retraining after a rule change.
pub trait S1Settings: Send + Sync {
    fn s1_settings(&self) -> anyhow::Result<kaponir_s1::Settings> {
        anyhow::bail!("S1 settings unavailable")
    }
    fn s1_local_model_available(&self) -> anyhow::Result<bool> {
        Ok(false)
    }
    fn set_s1(&self, _settings: &kaponir_s1::Settings, _key: Option<&str>) -> anyhow::Result<()> {
        anyhow::bail!("S1 settings unavailable")
    }
    /// Автоматическое переобучение локальной модели S1 (ngram) при появлении новых меток.
    fn auto_train_s1(&self) -> anyhow::Result<bool> {
        Ok(false)
    }
}

// Adapters without persistent files can publish their edit in the current transaction.
impl<'a> decisions::Prepared<'a> {
    pub fn in_memory(
        editor: &'a dyn RuleEditor,
        scope: Scope,
        revision: Option<&'a str>,
        change: RuleChange<'a>,
    ) -> Self {
        Self {
            revision: None,
            publish: Box::new(move || editor.edit_rules(scope, revision, change)),
        }
    }
}

pub trait Control: RuleEditor + PackManager + SettingsTransfer + S1Settings {}
impl<T: RuleEditor + PackManager + SettingsTransfer + S1Settings> Control for T {}
