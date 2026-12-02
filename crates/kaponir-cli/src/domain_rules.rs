//! Keep legacy indexed edits and scoped domain tables in sync without rewriting shared files on read.
use anyhow::{Result, anyhow};
use kaponir_core::rules::{Rule, RuleFile};
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table};

pub(super) fn stored(original: &str) -> Result<String> {
    arrange(original, true)
}

pub(super) fn indexed(original: &str) -> Result<String> {
    arrange(original, false)
}

fn tables(item: Option<Item>) -> Result<ArrayOfTables> {
    match item {
        Some(item) if item.as_array().is_some_and(|a| a.is_empty()) => Ok(ArrayOfTables::new()),
        Some(item) => item
            .into_array_of_tables()
            .map_err(|_| anyhow!("invalid rule array")),
        None => Ok(ArrayOfTables::new()),
    }
}

fn arrange(original: &str, stored: bool) -> Result<String> {
    let raw: RuleFile = toml::from_str(original)?;
    if raw.corp.rules.is_empty() && !raw.rules.iter().any(Rule::is_domain_rule) {
        return Ok(original.to_owned());
    }
    let mut doc: DocumentMut = original.parse()?;
    let root = tables(doc.remove("rule"))?;
    let corp = doc
        .entry("corp")
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_like_mut()
        .ok_or_else(|| anyhow!("invalid corp section"))?;
    let nested = tables(corp.remove("rule"))?;
    let mut ordinary = ArrayOfTables::new();
    let mut rich = ArrayOfTables::new();
    let mut hosts = raw.corp.domains;
    let count = hosts.len();
    for (rule, mut table) in raw
        .rules
        .iter()
        .chain(&raw.corp.rules)
        .zip(root.into_iter().chain(nested))
    {
        table.set_position(None);
        if let Some(host) = rule.plain_domain() {
            if !hosts
                .iter()
                .any(|d| d.trim_matches('.').eq_ignore_ascii_case(host))
            {
                hosts.push(host.to_ascii_lowercase());
            }
        } else if rule.is_domain_rule() {
            rich.push(table);
        } else {
            ordinary.push(table);
        }
    }
    if count != hosts.len() {
        corp.insert(
            "domains",
            toml_edit::value(hosts.iter().collect::<toml_edit::Array>()),
        );
    }
    if stored && !rich.is_empty() {
        corp.insert("rule", Item::ArrayOfTables(rich));
    } else {
        for table in rich {
            ordinary.push(table);
        }
    }
    if !ordinary.is_empty() {
        doc.insert("rule", Item::ArrayOfTables(ordinary));
    }
    Ok(doc.to_string())
}
