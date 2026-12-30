//! An ID identifies a possible owner. Only a scoped, unchanged rule or a
//! managed domain with the original receipt can authorize a destructive edit.
use super::{decisions::matches_learning_rule, *};
use crate::RuleSet;
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Owner {
    Enabled(usize),
    Disabled,
    Domain,
    Missing,
    Edited,
}

pub(super) struct Owners<'a> {
    rules: HashMap<(Scope, &'a str), Option<(usize, &'a Rule)>>,
    domains: HashMap<(Scope, &'a str), Option<&'a String>>,
}

impl<'a> Owners<'a> {
    pub fn from_sets(sets: &'a [RuleSet]) -> Self {
        let mut rules = HashMap::new();
        let mut domains = HashMap::new();
        for set in sets {
            for (i, rule) in set.file.rules.iter().enumerate() {
                rules
                    .entry((set.scope, rule.id.as_str()))
                    .and_modify(|r| *r = None)
                    .or_insert(Some((i, rule)));
            }
            for domain in &set.file.corp.domains {
                domains.insert(
                    (set.scope, domain.as_str()),
                    set.file.corp.domain_rule_ids.get(domain),
                );
            }
        }
        Self { rules, domains }
    }

    pub fn owner(&self, e: &Entry) -> anyhow::Result<Owner> {
        if let Some(domain) = &e.domain {
            return Ok(match self.domains.get(&(e.scope, domain.as_str())) {
                Some(Some(id)) if **id == e.rule_id => Owner::Domain,
                Some(_) => Owner::Edited,
                None => Owner::Missing,
            });
        }
        Ok(match self.rules.get(&(e.scope, e.rule_id.as_str())) {
            None => Owner::Missing,
            Some(Some((i, rule))) if matches_learning_rule(e, rule)? => {
                if rule.disabled {
                    Owner::Disabled
                } else {
                    Owner::Enabled(*i)
                }
            }
            _ => Owner::Edited,
        })
    }

    pub fn owns(&self, e: &Entry) -> anyhow::Result<bool> {
        Ok(matches!(self.owner(e)?, Owner::Enabled(_) | Owner::Domain))
    }
}

fn hold_id(value: &str) -> String {
    format!("learning:manual:{}", digest(&value.trim().to_lowercase()))
}

pub(crate) fn manual_only(v: &SqliteVault, value: &str) -> anyhow::Result<bool> {
    Ok(v.app_record(&hold_id(value))?.is_some())
}

pub(super) fn confirm(v: &SqliteVault, e: &Entry) -> anyhow::Result<()> {
    if !e.automatic {
        v.delete_app_record(&hold_id(&e.value))?;
    }
    Ok(())
}

pub(super) fn detach(v: &SqliteVault, e: &mut Entry) -> anyhow::Result<()> {
    // Keep future observations reviewable even at high model confidence.
    // The operator removed a rule, but did not reject the value.
    put(
        v,
        &hold_id(&e.value),
        "learning-manual",
        &json!({"created":now_ms()}),
    )?;
    e.state = EntryState::Pending;
    e.automatic = false;
    e.reason = "rule_was_edited".into();
    e.domain = None;
    e.updated = now_ms();
    store_entry(v, e)
}

/// Called under rule_changes on the first verified snapshot and on later edits.
/// A substitute is projected by ActiveRules. It never inherits this receipt.
pub(crate) fn reconcile_coverage(st: &State, sets: &[RuleSet]) -> anyhow::Result<()> {
    let owners = Owners::from_sets(sets);
    for kind in ["learning-entry-active", "learning-entry-conflict"] {
        let mut cursor = 0;
        loop {
            let page = st.with_vault(|_, v| Ok(v.app_records_page(kind, &mut cursor, 256)?))?;
            if page.is_empty() {
                break;
            }
            let mut changes = Vec::new();
            for (_, bytes) in page {
                let entry = decode::<Entry>(&bytes)?;
                if (entry.state == EntryState::Active || entry.detached())
                    && !owners.owns(&entry)?
                {
                    changes.push((entry, bytes));
                }
            }
            if changes.is_empty() {
                continue;
            }
            st.with_vault(|_, v| {
                v.transaction(|| {
                    for (mut entry, bytes) in changes {
                        if v.app_record(&entry.id)?.as_ref() == Some(&bytes) {
                            detach(v, &mut entry)?;
                        }
                    }
                    Ok(())
                })
            })?;
        }
    }
    Ok(())
}
