//! Encrypted persistent discovery shortlist and explicit human training labels.
use kaponir_core::discover::Profile;
use kaponir_vault::SqliteVault;

const SETTING: &str = "discover:profile:v1";

pub fn load(vault: &SqliteVault) -> anyhow::Result<Profile> {
    Ok(vault
        .private_setting(SETTING)?
        .map(|b| serde_json::from_slice(&b))
        .transpose()?
        .unwrap_or_default())
}

pub fn save(vault: &SqliteVault, profile: &Profile) -> anyhow::Result<()> {
    vault.set_private_setting(SETTING, &serde_json::to_vec(profile)?)?;
    Ok(())
}

/// Atomic across the web process and separate CLI workers sharing SQLite.
pub fn update<T>(
    vault: &SqliteVault,
    change: impl FnOnce(&mut Profile) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    vault.begin()?;
    let result = (|| {
        let mut profile = load(vault)?;
        let value = change(&mut profile)?;
        save(vault, &profile)?;
        vault.commit()?;
        Ok(value)
    })();
    if result.is_err() {
        let _ = vault.rollback();
    }
    result
}

/// A selection validated against a fresh server report or saved suggestions.
/// A previously confirmed ID can only acknowledge an existing rule. It never
/// authorizes a new rule based on values supplied by the caller.
#[derive(Default)]
pub struct Approval {
    pub rules: Vec<kaponir_core::rules::Rule>,
    pub domains: Vec<String>,
    pub accepted: usize,
}

pub fn approve(
    profile: &mut Profile,
    report: &kaponir_core::discover::Report,
    ids: &[String],
    scope: kaponir_core::Scope,
    file: &kaponir_core::rules::RuleFile,
) -> anyhow::Result<Approval> {
    use std::collections::{HashMap, HashSet};
    let mut batch = Approval::default();
    let mut seen = HashSet::new();
    let mut fresh = Vec::new();
    let existing: HashMap<_, _> = file.rules.iter().map(|r| (r.id.as_str(), r)).collect();
    let labels: HashMap<_, _> = profile
        .feedback
        .iter()
        .filter(|f| f.sensitive)
        .map(|f| (f.id.as_str(), f))
        .collect();
    for id in ids {
        anyhow::ensure!(seen.insert(id), "duplicate suggestion ids");
        let rule_id = format!("discovery-{scope}-{id}");
        let old = existing.get(rule_id.as_str());
        if let Some(label) = labels.get(id.as_str()) {
            let present = if label.kind == "DOM" {
                file.corp
                    .domains
                    .iter()
                    .any(|d| d.eq_ignore_ascii_case(&label.value))
            } else {
                old.is_some_and(|r| {
                    !r.disabled
                        && r.action == kaponir_core::rules::RuleAction::Mask
                        && r.kind == label.kind
                        && r.value.as_ref() == Some(&label.value)
                })
            };
            if present {
                continue;
            }
        }
        let suggestion = report
            .suggestions
            .iter()
            .find(|s| s.id == *id)
            .ok_or_else(|| anyhow::anyhow!("unknown suggestion id `{id}`"))?;
        if let Some(host) = suggestion.mask_domain().map_err(anyhow::Error::msg)? {
            batch.domains.push(host);
        } else {
            let mut rule = suggestion.mask_rule();
            rule.id = rule_id;
            if let Some(old) = old {
                anyhow::ensure!(
                    serde_json::to_value(old)? == serde_json::to_value(&rule)?,
                    "rule_was_edited"
                );
            } else {
                batch.rules.push(rule);
            }
        }
        fresh.push(id.clone());
    }
    batch.accepted = fresh.len();
    profile
        .decide(report, &fresh, true)
        .map_err(anyhow::Error::msg)?;
    Ok(batch)
}
