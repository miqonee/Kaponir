//! Build the replacement engine from the exact TOML that will be published.
use super::*;
use kaponir_proxy::{RuleChange, RuleEditError};

impl HomeControl {
    pub(super) fn commit_rules<T>(
        &self,
        scope: Scope,
        revision: Option<&str>,
        edit: impl FnOnce(&str) -> Result<(String, T)>,
    ) -> Result<(T, Engine), RuleEditError> {
        let path = self.home.rules_path(scope);
        let before = rule_files::read(&path).map_err(RuleEditError::from_edit)?;
        let original = before.as_deref().unwrap_or_default();
        if let Some(expected) = revision {
            let file =
                RuleFile::parse(original).map_err(|e| RuleEditError::Edit(anyhow!("{e}")))?;
            let current =
                kaponir_proxy::RuleSet::file_revision(&file).map_err(RuleEditError::Internal)?;
            if current != expected {
                return Err(RuleEditError::Conflict(anyhow!("rule_list_changed")));
            }
        }
        let (updated, outcome) = edit(original).map_err(RuleEditError::from_edit)?;
        let file = RuleFile::parse(&updated).map_err(|e| RuleEditError::Edit(anyhow!("{e}")))?;
        let rules = self
            .home
            .load_rules_with(Some(ScopedRules { scope, file }))
            .map_err(RuleEditError::Internal)?;
        let cfg = self.home.load_config().map_err(RuleEditError::Internal)?;
        let engine = self
            .home
            .build_engine_with_rules(&cfg, &rules)
            .map_err(RuleEditError::Internal)?;
        rule_files::publish(&path, before.as_deref(), &updated)
            .map_err(RuleEditError::from_edit)?;
        Ok((outcome, engine))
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
