//! Build the replacement engine from the exact TOML that will be published.
use super::*;
use kaponir_proxy::{
    RuleChange, RuleEditError, RuleSet,
    decisions::{self, Effect, Prepared},
};

impl Home {
    /// Publish a complete template only when the scope is still absent.
    /// A concurrent initializer or editor may already have won the race.
    pub fn initialize_rules(&self, scope: Scope) -> Result<bool> {
        let path = self.rules_path(scope);
        if path.try_exists()? {
            return Ok(false);
        }
        match rule_files::publish(&path, None, &rules_template(scope)) {
            Ok(()) => Ok(true),
            Err(err)
                if matches!(
                    err.downcast_ref::<RuleEditError>(),
                    Some(RuleEditError::Conflict(_))
                ) && path.try_exists()? =>
            {
                Ok(false)
            }
            Err(err) => Err(err),
        }
    }

    pub(super) fn commit_rules<T>(
        &self,
        scope: Scope,
        revision: Option<&str>,
        edit: impl FnOnce(&str) -> Result<(String, T)>,
    ) -> Result<(T, Engine), RuleEditError> {
        let (outcome, prepared) = self.prepare_rules(scope, revision, edit)?;
        Ok((outcome, (prepared.publish)()?))
    }

    fn prepare_rules<T>(
        &self,
        scope: Scope,
        revision: Option<&str>,
        edit: impl FnOnce(&str) -> Result<(String, T)>,
    ) -> Result<(T, Prepared<'static>), RuleEditError> {
        let path = self.rules_path(scope);
        let before = rule_files::read(&path).map_err(RuleEditError::from_edit)?;
        let original = before.as_deref().unwrap_or_default();
        if let Some(expected) = revision {
            let file =
                RuleFile::parse(original).map_err(|e| RuleEditError::Edit(anyhow!("{e}")))?;
            let current =
                kaponir_proxy::RuleSet::file_revision(&file).map_err(RuleEditError::Internal)?;
            if current != expected {
                return Err(RuleEditError::revision_conflict());
            }
        }
        let (updated, outcome) = edit(original).map_err(RuleEditError::from_edit)?;
        let file = RuleFile::parse(&updated).map_err(|e| RuleEditError::Edit(anyhow!("{e}")))?;
        let next = RuleSet::file_revision(&file).map_err(RuleEditError::Internal)?;
        let rules = self
            .load_rules_with(Some(ScopedRules { scope, file }))
            .map_err(RuleEditError::Internal)?;
        let cfg = self.load_config().map_err(RuleEditError::configuration)?;
        // A pattern is compiled as part of the candidate engine. Return its
        // validation diagnostic only for the scope being edited.
        let engine = self.build_engine_with_rules(&cfg, &rules).map_err(|err| {
            if err
                .downcast_ref::<kaponir_recognizers::rules::RuleError>()
                .is_some_and(|rule| rule.scope == scope)
            {
                RuleEditError::Edit(err)
            } else {
                RuleEditError::Internal(err)
            }
        })?;
        let publish = Box::new(move || {
            rule_files::publish(&path, before.as_deref(), &updated)
                .map_err(RuleEditError::from_edit)?;
            Ok(engine)
        });
        Ok((
            outcome,
            Prepared {
                revision: Some(next),
                publish,
            },
        ))
    }

    pub(super) fn stage_decision(
        &self,
        scope: Scope,
        revision: Option<&str>,
        change: RuleChange<'_>,
    ) -> Result<Prepared<'static>, RuleEditError> {
        self.stage_rules(scope, revision, change, true)
    }

    pub(super) fn stage_rules(
        &self,
        scope: Scope,
        revision: Option<&str>,
        change: RuleChange<'_>,
        recorded: bool,
    ) -> Result<Prepared<'static>, RuleEditError> {
        if revision.is_none()
            && matches!(
                change,
                RuleChange::Disabled { .. }
                    | RuleChange::ManagedDomains(_)
                    | RuleChange::WithManagedDomains { .. }
            )
        {
            return Err(RuleEditError::revision_conflict());
        }
        let (_, prepared) = self.prepare_rules(scope, revision, |original| {
            // A previous file edit can survive a stale journal snapshot.
            // A retry may acknowledge its exact contents, never overwrite a manual edit.
            let change = match change {
                RuleChange::Extend { rules, domains } if recorded => {
                    let file = RuleFile::parse(original).map_err(|e| anyhow!("{e}"))?;
                    let existing: HashMap<_, _> = file
                        .rules
                        .iter()
                        .filter(|r| !r.id.is_empty())
                        .map(|r| (r.id.as_str(), r))
                        .collect();
                    let mut additions = Vec::new();
                    for rule in rules {
                        if let Some(old) = existing.get(rule.id.as_str()) {
                            if serde_json::to_value(old)? != serde_json::to_value(&rule)? {
                                return Err(
                                    RuleEditError::Conflict(anyhow!("rule_was_edited")).into()
                                );
                            }
                        } else {
                            additions.push(rule);
                        }
                    }
                    RuleChange::Extend {
                        rules: additions,
                        domains,
                    }
                }
                change => change,
            };
            Ok((render(scope, original, change)?, ()))
        })?;
        Ok(prepared)
    }

    pub fn scope_file(&self, scope: Scope) -> Result<RuleFile> {
        let text = rule_files::read(&self.rules_path(scope))?.unwrap_or_default();
        RuleFile::parse(&text).map_err(|e| anyhow!("{e}"))
    }

    pub fn recover_decisions(&self, vault: &kaponir_vault::SqliteVault) -> Result<()> {
        // Old profiles may contain rules created before ownership was recorded.
        // Do this once, even when the previous journal has already expired.
        const IMPORTED: &str = "journal:legacy-rule-ids:v1";
        if vault.private_setting(IMPORTED)?.is_none()
            && let Ok(sets) = self.load_rules()
        {
            let last = sets
                .iter()
                .flat_map(|s| {
                    s.file
                        .rules
                        .iter()
                        .map(|r| &r.id)
                        .chain(s.file.corp.domain_rule_ids.values())
                })
                .filter_map(|id| {
                    id.strip_prefix("review-")?
                        .split('-')
                        .next()?
                        .parse::<i64>()
                        .ok()
                })
                .max()
                .unwrap_or_default();
            vault.reserve_journal_ids_through(last)?;
            vault.set_private_setting(IMPORTED, b"1")?;
        }
        decisions::recover(vault, |scope| {
            RuleSet::file_revision(&self.scope_file(scope)?)
        })
    }

    pub fn decide(
        &self,
        vault: &kaponir_vault::SqliteVault,
        scope: Scope,
        revision: Option<&str>,
        change: RuleChange<'_>,
        effect: Effect,
    ) -> Result<PathBuf> {
        let prepared = self.stage_decision(scope, revision, change)?;
        decisions::commit(vault, scope, prepared, effect, &mut None)?;
        Ok(self.rules_path(scope))
    }
}

// Standalone CLI writes share the renderer and file commit. They do not require
// opening a running proxy or the vault to edit a team file.
impl Home {
    pub fn extend_rules(
        &self,
        scope: Scope,
        rules: Vec<Rule>,
        domains: &[String],
    ) -> Result<PathBuf> {
        self.write_rules(scope, RuleChange::Extend { rules, domains })
    }
    fn write_rules(&self, scope: Scope, change: RuleChange<'_>) -> Result<PathBuf> {
        let path = self.rules_path(scope);
        let original = rule_files::read(&path)?;
        let updated = render(scope, original.as_deref().unwrap_or_default(), change)?;
        RuleFile::parse(&updated).map_err(|e| anyhow!("{}: {e}", path.display()))?;
        rule_files::publish(&path, original.as_deref(), &updated)?;
        Ok(path)
    }
    pub fn add_rule(&self, scope: Scope, rule: Rule) -> Result<PathBuf> {
        self.write_rules(scope, RuleChange::add(rule))
    }
    pub fn append_rule(&self, scope: Scope, rule: Rule) -> Result<PathBuf> {
        self.add_rule(scope, rule)
    }
    pub fn set_corp_domains(&self, scope: Scope, domains: &[String]) -> Result<PathBuf> {
        self.write_rules(scope, RuleChange::Domains(domains))
    }
    pub fn remove_rule(&self, scope: Scope, index: usize) -> Result<Rule> {
        let path = self.rules_path(scope);
        let original =
            std::fs::read_to_string(&path).with_context(|| path.display().to_string())?;
        let (updated, removed) = remove_rule_block(&original, index)?;
        rule_files::publish(&path, Some(&original), &updated)?;
        Ok(removed)
    }
}

pub(super) fn render(scope: Scope, original: &str, change: RuleChange<'_>) -> Result<String> {
    match change {
        RuleChange::Extend { rules, domains } => {
            let updated = append(scope, original, rules)?;
            if domains.is_empty() {
                Ok(updated)
            } else {
                add_corp_domains(&updated, domains)
            }
        }
        RuleChange::ManagedDomains(corp) => write_corp_section(original, corp),
        RuleChange::WithManagedDomains { rules, corp } => {
            write_corp_section(&append(scope, original, rules)?, corp)
        }
        RuleChange::Emails(rules) => {
            use kaponir_core::{mail::selector, rules::MatchType};
            let file = RuleFile::parse(original).map_err(|e| anyhow!("{e}"))?;
            let mut saved: std::collections::HashSet<_> = file
                .rules
                .iter()
                .filter(|r| r.match_type == MatchType::Email && !r.disabled)
                .filter_map(|r| Some((selector(r.value.as_deref()?)?, r.enforced)))
                .collect();
            let additions = rules
                .into_iter()
                .filter(|r| saved.insert((r.value.clone().unwrap_or_default(), r.enforced)))
                .collect();
            append(scope, original, additions)
        }
        RuleChange::Domains(domains) => set_corp_domains(original, domains),
        RuleChange::Packs(packs) => {
            let mut doc = original.parse::<toml_edit::DocumentMut>()?;
            let mut names = toml_edit::Array::new();
            for pack in kaponir_core::rules::PublicPack::ALL {
                if packs.contains(&pack) {
                    names.push(
                        serde_json::to_value(pack)?
                            .as_str()
                            .context("invalid public pack")?,
                    );
                }
            }
            doc["public_packs"] = toml_edit::value(names);
            Ok(doc.to_string())
        }
        RuleChange::Disabled { indices, disabled } => {
            let mut doc = domain_rules::indexed(original)?.parse::<toml_edit::DocumentMut>()?;
            let tables = doc
                .get_mut("rule")
                .and_then(|r| r.as_array_of_tables_mut())
                .context("rules not found")?;
            for &i in indices {
                tables
                    .get_mut(i)
                    .context("rule not found")?
                    .insert("disabled", toml_edit::value(disabled));
            }
            domain_rules::stored(&doc.to_string())
        }
    }
}

fn append(scope: Scope, original: &str, rules: Vec<Rule>) -> Result<String> {
    if rules.is_empty() {
        return Ok(original.to_owned());
    }
    #[derive(Serialize)]
    struct Batch<'a> {
        rule: &'a [Rule],
    }
    let text = toml::to_string(&Batch { rule: &rules })?;
    let domains = rules.iter().any(Rule::is_domain_rule);
    // Reject invalid patterns as user input before the full engine build.
    kaponir_recognizers::RulesRecognizer::new(&[ScopedRules {
        scope,
        file: RuleFile {
            rules,
            ..Default::default()
        },
    }])?;
    let updated = format!("{original}\n{text}");
    if domains {
        domain_rules::stored(&updated)
    } else {
        Ok(updated)
    }
}

pub(super) fn pattern(
    original: &str,
    index: usize,
    pattern: kaponir_proxy::RulePattern,
    fields: Option<kaponir_proxy::RuleEditFields>,
) -> Result<String> {
    use kaponir_proxy::RulePattern;
    use toml_edit::{Item, TableLike, Value};

    let (field, text) = match pattern {
        RulePattern::Value(text) => ("value", text),
        RulePattern::Template(text) => ("template", text),
        RulePattern::Regex(text) => ("regex", text),
    };
    anyhow::ensure!(!text.trim().is_empty(), "empty rule pattern");

    let mut doc = domain_rules::indexed(original)?.parse::<toml_edit::DocumentMut>()?;
    let table: &mut dyn TableLike = match doc.get_mut("rule") {
        Some(Item::ArrayOfTables(rules)) => rules.get_mut(index).map(|rule| rule as _),
        Some(Item::Value(Value::Array(rules))) => rules
            .get_mut(index)
            .and_then(Value::as_inline_table_mut)
            .map(|rule| rule as _),
        _ => None,
    }
    .ok_or_else(|| anyhow!("no rule #{index}"))?;
    for other in ["value", "template", "regex"] {
        if other != field {
            table.remove(other);
        }
    }
    table.insert(field, toml_edit::value(text));
    if let Some(fields) = fields {
        let action = match fields.action {
            kaponir_core::rules::RuleAction::Mask => "mask",
            kaponir_core::rules::RuleAction::Keep => "keep",
        };
        table.insert("action", toml_edit::value(action));
        table.insert("kind", toml_edit::value(fields.kind));
        table.insert("case_sensitive", toml_edit::value(fields.case_sensitive));
        table.insert("enforced", toml_edit::value(fields.enforced));
        table.insert("note", toml_edit::value(fields.note));
        if let Some(strategy) = fields.strategy {
            let name = serde_json::to_value(strategy)?;
            let name = name.as_str().ok_or_else(|| anyhow!("invalid strategy"))?;
            table.insert("strategy", toml_edit::value(name));
        } else {
            table.remove("strategy");
        }
    }
    domain_rules::stored(&doc.to_string())
}
