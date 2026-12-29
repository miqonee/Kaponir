//! Plan an entire selection against one revision. Only a row that adds a rule
//! gets an ownership record. Reusing an existing rule cannot grant rollback.
use super::*;
use crate::{
    decisions::{digest, pending_rules},
    review::{self, coverage::ActiveRules},
    traffic::now_ms,
};
use kaponir_core::rules::MatchType;
use std::collections::HashMap;

#[derive(Debug, thiserror::Error)]
pub(crate) enum CoverageError {
    #[error("rule_misses_occurrence")]
    Unmatched(Value),
    #[error("rule_action_conflict")]
    Conflict {
        rule: Value,
        requested: &'static str,
    },
}

impl Action {
    /// UI rows are already projected. Standalone and journal requests project
    /// the stored occurrence against the same rule matcher before writing.
    pub(crate) fn check_coverage(self, item: &Value) -> EditResult<bool> {
        let requested = match self {
            Self::Dismiss => return Ok(false),
            Self::Keep => "keep",
            Self::Mask => "mask",
        };
        if !item["unmatched_rule"].is_null() {
            return Err(RuleEditError::Edit(
                CoverageError::Unmatched(item.clone()).into(),
            ));
        }
        if !item["structure"].is_null() {
            return Err(invalid("review_stale"));
        }
        let rule = &item["document_rule"];
        if rule.is_null() {
            return Ok(false);
        }
        if rule["action"] != requested {
            return Err(RuleEditError::Edit(
                CoverageError::Conflict {
                    rule: rule.clone(),
                    requested,
                }
                .into(),
            ));
        }
        Ok(true)
    }
}

impl Decision<'_> {
    fn checked_kind(self, row: &JournalRow) -> EditResult<String> {
        let kind = self.kind.unwrap_or(&row.kind).to_ascii_uppercase();
        if (self.action == Action::Mask || self.kind.is_some())
            && (kind.is_empty()
                || kind.len() > 32
                || !kind
                    .bytes()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
                || kaponir_core::kinds::type_conflict(&kind, &row.value))
        {
            return Err(invalid("type_format_conflict"));
        }
        Ok(kind)
    }

    fn literal(self, row: &JournalRow, kind: &str) -> Rule {
        if self.action == Action::Keep {
            return row.keep_rule();
        }
        // Assign the category from the same canonical spelling as the rule.
        let mut rule = row.mask_rule(Some(kind));
        if rule.kind == "EMAIL"
            && !row.value.starts_with('@')
            && kaponir_core::mail::selector(&row.value).is_some()
        {
            rule.match_type = MatchType::Email;
            rule.case_sensitive = false;
        }
        rule
    }
}

impl Journal<'_> {
    /// An old disabled rule can be superseded after a verified rollback.
    /// The saved owner may itself have a suffix after an earlier rollback.
    fn replacement_id(
        &self,
        row: &JournalRow,
        scope: Scope,
        existing: &HashMap<&str, &Rule>,
    ) -> EditResult<String> {
        let edited = || RuleEditError::Conflict(anyhow!("rule_was_edited"));
        let saved = self.saved(row.id)?.ok_or_else(edited)?;
        let id = saved["rule_id"].as_str().ok_or_else(edited)?;
        let previous = existing.get(id).ok_or_else(edited)?;
        let mut expected = saved["rule"].clone();
        if saved["scope"] != json!(scope)
            || !expected.is_object()
            || !previous.disabled
            || previous.value.as_deref() != Some(&row.value)
        {
            return Err(edited());
        }
        expected["disabled"] = json!(true);
        if json!(previous) != expected {
            return Err(edited());
        }
        let suffix = digest(&saved).map_err(RuleEditError::Internal)?;
        Ok(format!("review-{}-{}", row.id, &suffix[..32]))
    }

    fn coverage(&self, sets: &[RuleSet], rows: &[JournalRow]) -> EditResult<Option<ActiveRules>> {
        // With no rules or anchored excerpts there is nothing to match.
        if sets
            .iter()
            .all(|s| s.file.rules.is_empty() && s.file.corp.domains.is_empty())
            && rows.iter().all(|r| r.context_span.is_none())
        {
            return Ok(None);
        }
        match self.0 {
            Backend::Proxy(st) => ActiveRules::with_codec(sets.to_vec(), st.engine().codec()),
            Backend::Local(..) => ActiveRules::new(sets.to_vec()),
        }
        .map(Some)
        .map_err(RuleEditError::Internal)
    }

    pub(super) fn apply_rules(
        &self,
        rows: &mut Vec<JournalRow>,
        decision: Decision<'_>,
        automatic: bool,
    ) -> EditResult<bool> {
        let scope = decision.scope;
        let action = if decision.action == Action::Mask {
            RuleAction::Mask
        } else {
            RuleAction::Keep
        };
        if let Some(row) = rows
            .iter()
            .find(|row| decision.is_domain(row) && row.domain_target().is_none())
        {
            return Err(RuleEditError::Edit(MissingDomain(row.id).into()));
        }
        let mut sets = self.control()?.rules().map_err(RuleEditError::Internal)?;
        let index = sets.iter().position(|s| s.scope == scope);
        let empty = kaponir_core::rules::RuleFile::default();
        pending_rules(rows, action, decision.kind, || {
            Ok(index.map(|i| &sets[i].file).unwrap_or(&empty))
        })?;
        if rows.is_empty() {
            return Ok(true);
        }
        let coverage = self.coverage(&sets, rows)?;
        let mut file = index.map(|i| sets.swap_remove(i).file).unwrap_or(empty);
        let revision = RuleSet::file_revision(&file).map_err(RuleEditError::Internal)?;
        let other_ids: HashSet<_> = sets
            .iter()
            .flat_map(|s| &s.file.rules)
            .map(|r| r.id.as_str())
            .collect();
        let existing: HashMap<_, _> = file
            .rules
            .iter()
            .filter(|r| !r.id.is_empty())
            .map(|r| (r.id.as_str(), r))
            .collect();
        let mut additions = Vec::new();
        let mut updates = Vec::with_capacity(rows.len());
        let mut seen = HashSet::new();
        let mut new_domains = false;
        for row in rows.iter() {
            let update = Update::new(row, decision.status()).map_err(RuleEditError::Internal)?;
            let kind = decision.checked_kind(row)?;
            let covered = if let Some(active) = &coverage {
                let mut item = review::detector_item(row).map_err(RuleEditError::Internal)?;
                active.project(&mut item);
                decision.action.check_coverage(&item)?
            } else {
                false
            };
            if decision.is_domain(row) {
                let domain = row
                    .domain_target()
                    .ok_or_else(|| invalid("use_domain_rules"))?
                    .to_ascii_lowercase();
                let id = format!(
                    "review-{}-{}",
                    row.id,
                    review::random_id().map_err(RuleEditError::Internal)?
                );
                let added = !covered && domains::insert(&mut file.corp, &file.rules, &domain, &id);
                new_domains |= added;
                updates.push(update.reviewed(
                    json!({
                        "action":action,"kind":kind,"scope":scope,"domain":domain,
                        "rule_id":added.then_some(id),"created":now_ms()
                    }),
                    automatic,
                ));
                continue;
            }
            // The same surface can legitimately have more than one type.
            // A retry must find the rule for every acknowledged (value, kind).
            let key = (
                &row.value,
                (action == RuleAction::Mask).then(|| kind.clone()),
            );
            if !seen.insert(key) {
                updates.push(update);
                continue;
            }
            let mut rule = decision.literal(row, &kind);
            if existing.get(rule.id.as_str()).is_some_and(|r| r.disabled) {
                rule.id = self.replacement_id(row, scope, &existing)?;
            }
            if let Some(old) = existing.get(rule.id.as_str()) {
                if json!(old) == json!(rule) {
                    // A legacy unsynced file already contains the rule.
                    updates.push(update);
                    continue;
                }
                return Err(RuleEditError::Conflict(anyhow!("rule_was_edited")));
            }
            if other_ids.contains(rule.id.as_str()) {
                rule.id = format!(
                    "{}-{}",
                    rule.id,
                    review::random_id().map_err(RuleEditError::Internal)?
                );
            }
            updates.push(update.reviewed(
                json!({
                    "action":action,"kind":kind,"scope":scope,"rule_id":rule.id,
                    "rule":rule,"created":now_ms()
                }),
                automatic,
            ));
            additions.push(rule);
        }
        let effect = Effect::Journal(updates);
        let change = match (new_domains, additions.is_empty()) {
            (false, true) => {
                self.vault(|v| effect.save(v))?;
                return Ok(true);
            }
            (false, false) => RuleChange::Extend {
                rules: additions,
                domains: &[],
            },
            (true, true) => RuleChange::ManagedDomains(&file.corp),
            (true, false) => RuleChange::WithManagedDomains {
                rules: additions,
                corp: &file.corp,
            },
        };
        self.publish(scope, &revision, change, effect)?;
        Ok(false)
    }
}
