//! Plan an entire selection against one revision. Only a row that adds a rule
//! gets an ownership record. Reusing an existing rule cannot grant rollback.
use super::*;
use crate::{
    decisions::{LiteralOwner, digest, stale},
    rule_policy::{
        self,
        coverage::{ActiveRules, Coverage, RuleMatch},
    },
    traffic::now_ms,
};
use kaponir_core::rules::MatchType;
use std::collections::HashMap;

#[derive(Debug, thiserror::Error)]
pub(crate) enum CoverageError {
    #[error("rule_misses_occurrence")]
    Unmatched {
        rule: Box<RuleMatch>,
        occurrence: Box<JournalRow>,
    },
    #[error("rule_action_conflict")]
    Conflict {
        rule: Box<RuleMatch>,
        requested: RuleAction,
    },
}

fn check_coverage(
    active: &ActiveRules,
    row: &JournalRow,
    requested: RuleAction,
) -> EditResult<bool> {
    let error = match active.detector(row) {
        Coverage::None | Coverage::Published(_) => return Ok(false),
        Coverage::Structural(_) => return Err(invalid(DecisionError::Stale)),
        Coverage::Unmatched(rule) => CoverageError::Unmatched {
            rule: Box::new(rule.clone()),
            occurrence: Box::new(row.clone()),
        },
        Coverage::Matched(rule) if rule.action == requested => return Ok(true),
        Coverage::Matched(rule) => CoverageError::Conflict {
            rule: Box::new(rule.clone()),
            requested,
        },
    };
    Err(RuleEditError::Edit(error.into()))
}

/// Only defaults that a journal decision itself can emit are interchangeable.
/// The index is built from the requested scope only. IDs and notes are audit data.
#[derive(PartialEq, Eq, Hash)]
struct LiteralKey {
    value: String,
    kind: String,
    email: bool,
    keep: bool,
}

impl LiteralKey {
    fn new(rule: &Rule) -> Option<Self> {
        if rule.disabled
            || rule.case_sensitive
            || rule.enforced
            || rule.strategy.is_some()
            || rule.form.is_some()
            || rule.regex.is_some()
            || rule.template.is_some()
            || rule
                .category
                .is_some_and(|c| c != kaponir_core::kinds::category(&rule.kind))
        {
            return None;
        }
        Some(Self {
            value: rule.value.as_deref()?.to_lowercase(),
            kind: rule.kind.to_ascii_uppercase(),
            email: rule.match_type == MatchType::Email,
            keep: rule.action == RuleAction::Keep,
        })
    }
}

impl Decision<'_> {
    /// Repeating a closed decision still requires the corresponding active
    /// rule in this scope. Check closed members before writing any open ones.
    fn pending(
        self,
        rows: &mut Vec<JournalRow>,
        file: &kaponir_core::rules::RuleFile,
        literals: &HashSet<LiteralKey>,
    ) -> EditResult<()> {
        let status = self.status();
        if rows.iter().any(|r| r.status == status) {
            let domains: HashSet<_> = file
                .corp
                .domains
                .iter()
                .map(String::as_str)
                .chain(file.rules.iter().filter_map(|r| r.domain_host()))
                .map(|host| host.trim_matches('.').to_ascii_lowercase())
                .collect();
            for row in rows.iter().filter(|r| r.status == status) {
                let found = if self.is_domain(row) {
                    row.domain_target()
                        .is_some_and(|host| domains.contains(&host.to_ascii_lowercase()))
                } else {
                    let kind = self.kind.unwrap_or(&row.kind).to_ascii_uppercase();
                    LiteralKey::new(&self.literal(row, &kind))
                        .is_some_and(|key| literals.contains(&key))
                };
                if !found {
                    return Err(stale());
                }
            }
        }
        only_open(rows, status)
    }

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
            return Err(invalid(DecisionError::InvalidKind));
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

#[derive(Clone, Copy)]
pub(super) struct PlanRow<'a> {
    pub row: &'a JournalRow,
    pub decision: Decision<'a>,
    pub automatic: bool,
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
        let edited = || RuleEditError::Conflict(DecisionError::Edited.into());
        let current = self
            .saved(row.id)?
            .as_ref()
            .map(LiteralOwner::from_decision)
            .transpose()
            .map_err(RuleEditError::Internal)?
            .flatten()
            .filter(|(s, _)| *s == scope);
        let mut history = self.vault(|v| LiteralOwner::history(v, row.id, scope))?;
        if let Some((_, owner)) = current {
            history.push(owner);
        }
        let owner = history.last().ok_or_else(edited)?;
        // A later suffix must not hide edits to a retained ancestor. Old
        // generations that have been deleted are never recreated or claimed.
        for saved in &history {
            let Some(previous) = existing.get(saved.rule_id.as_str()) else {
                if saved.rule_id == owner.rule_id {
                    return Err(edited());
                }
                continue;
            };
            if !previous.disabled
                || previous.value.as_deref() != Some(&row.value)
                || digest(previous).map_err(RuleEditError::Internal)? != saved.disabled_digest
            {
                return Err(edited());
            }
        }
        Ok(format!(
            "review-{}-{}",
            row.id,
            &owner.disabled_digest[..32]
        ))
    }

    pub(super) fn coverage(
        &self,
        sets: &[RuleSet],
        has_context: bool,
    ) -> EditResult<Option<ActiveRules>> {
        // With no rules or anchored excerpts there is nothing to match.
        if sets
            .iter()
            .all(|s| s.file.rules.is_empty() && s.file.corp.domains.is_empty())
            && !has_context
        {
            return Ok(None);
        }
        self.matcher(sets.to_vec()).map(Some)
    }

    pub(super) fn matcher(&self, sets: Vec<RuleSet>) -> EditResult<ActiveRules> {
        match self.0 {
            Backend::Proxy(st) => ActiveRules::with_codec(sets, st.engine().codec()),
            Backend::Local(..) => ActiveRules::new(sets),
        }
        .map_err(RuleEditError::Internal)
    }

    // A CLI writer can publish between HTTP admission and selection. In
    // particular, never acknowledge a retry against a file newer than the
    // running engine. The next request will reload the changed snapshot.
    pub(super) fn active_sets(&self) -> EditResult<Vec<RuleSet>> {
        let sets = self.control()?.rules().map_err(RuleEditError::Internal)?;
        if let Backend::Proxy(st) = self.0
            && let Some(bound) = st.engine().rule_revision()
            && RuleSet::combined_revision(sets.iter().map(|s| (s.scope, &s.file)))
                .map_err(RuleEditError::Internal)?
                != bound
        {
            return Err(RuleEditError::Conflict(anyhow!("rule_list_changed")));
        }
        Ok(sets)
    }

    pub(super) fn apply_rules(
        &self,
        rows: &mut Vec<JournalRow>,
        decision: Decision<'_>,
        automatic: bool,
        policy: CoveragePolicy,
    ) -> EditResult<bool> {
        let scope = decision.scope;
        if let Some(row) = rows
            .iter()
            .find(|row| decision.is_domain(row) && row.domain_target().is_none())
        {
            return Err(RuleEditError::Edit(MissingDomain(row.id).into()));
        }
        let sets = self.active_sets()?;
        let index = sets.iter().position(|s| s.scope == scope);
        let empty = kaponir_core::rules::RuleFile::default();
        let current = index.map(|i| &sets[i].file).unwrap_or(&empty);
        let literals: HashSet<_> = current.rules.iter().filter_map(LiteralKey::new).collect();
        decision.pending(rows, current, &literals)?;
        if rows.is_empty() {
            return Ok(true);
        }
        let items: Vec<_> = rows
            .iter()
            .map(|row| PlanRow {
                row,
                decision,
                automatic,
            })
            .collect();
        self.publish_selection(sets, &items, policy, literals)
    }

    /// S1 supplies one validated decision per row. Explicit reviews and S1
    /// share planning, revision checks, ownership and the same atomic commit.
    pub(super) fn save_classified(&self, items: &[PlanRow<'_>]) -> EditResult<()> {
        let sets = self.active_sets()?;
        let literals = sets
            .iter()
            .filter(|s| s.scope == items[0].decision.scope)
            .flat_map(|s| s.file.rules.iter().filter_map(LiteralKey::new))
            .collect();
        self.publish_selection(sets, items, CoveragePolicy::Classified, literals)?;
        Ok(())
    }

    fn publish_selection(
        &self,
        mut sets: Vec<RuleSet>,
        items: &[PlanRow<'_>],
        policy: CoveragePolicy,
        literals: HashSet<LiteralKey>,
    ) -> EditResult<bool> {
        let scope = items[0].decision.scope;
        let index = sets.iter().position(|s| s.scope == scope);
        let empty = kaponir_core::rules::RuleFile::default();
        let coverage = self.coverage(&sets, items.iter().any(|i| i.row.context_span.is_some()))?;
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
        // If another scope already owned the base ID, even the first rule
        // here has a suffix. Verify those disabled rules on return as well.
        let rolled_back: HashSet<i64> = file
            .rules
            .iter()
            .filter(|r| r.disabled)
            .filter_map(|r| {
                r.id.strip_prefix("review-")?
                    .split('-')
                    .next()?
                    .parse()
                    .ok()
            })
            .collect();
        let retired = self.retired(items.iter().map(|item| item.row.id))?;
        let mut additions = Vec::new();
        let mut updates = Vec::with_capacity(items.len());
        let mut seen = HashSet::new();
        let mut new_domains = false;
        for &PlanRow {
            row,
            decision,
            automatic,
        } in items
        {
            if row.status != "open" || decision.scope != scope {
                return Err(stale());
            }
            let prior = retired.get(&row.id);
            if let Some(link) = prior
                && (automatic
                    || matches!(policy, CoveragePolicy::Classified)
                    || matches!(policy, CoveragePolicy::Explicit)
                        && link.owned_at == Some(row.count))
            {
                return Err(stale());
            }
            let action = if decision.action == Action::Mask {
                RuleAction::Mask
            } else {
                RuleAction::Keep
            };
            let update = Update::new(row, decision.status()).map_err(RuleEditError::Internal)?;
            let kind = decision.checked_kind(row)?;
            let covered = coverage
                .as_ref()
                .map(|active| check_coverage(active, row, action))
                .transpose()?
                .unwrap_or(false);
            // A review confirms one occurrence. A broader existing rule can
            // cover it without being equivalent to an explicit scoped edit.
            if covered
                && matches!(policy, CoveragePolicy::Occurrence)
                && (decision.is_domain(row)
                    || !LiteralKey::new(&decision.literal(row, &kind))
                        .is_some_and(|key| literals.contains(&key)))
            {
                debug_assert_eq!(items.len(), 1);
                return Ok(true);
            }
            if decision.is_domain(row) {
                let domain = row
                    .domain_target()
                    .ok_or_else(|| RuleEditError::Edit(MissingDomain(row.id).into()))?
                    .to_ascii_lowercase();
                let id = format!(
                    "review-{}-{}",
                    row.id,
                    rule_policy::random_id().map_err(RuleEditError::Internal)?
                );
                let added = !covered && domains::insert(&mut file.corp, &file.rules, &domain, &id);
                new_domains |= added;
                updates.push(update.reviewed(
                    SavedDecision {
                        action,
                        kind,
                        scope,
                        domain: Some(domain),
                        rule_id: added.then_some(id),
                        rule: None,
                        created: now_ms(),
                    },
                    automatic,
                ));
                continue;
            }
            // The same surface can legitimately have more than one type.
            // A retry must find the rule for every acknowledged (value, kind).
            let key = (
                row.value.to_lowercase(),
                (action == RuleAction::Mask).then(|| kind.clone()),
            );
            if !seen.insert(key) {
                updates.push(update);
                continue;
            }
            let mut rule = decision.literal(row, &kind);
            if prior.is_some_and(|link| link.owned_at.is_some()) {
                // The old rule may have been repurposed by its editor.
                rule.id = format!(
                    "{}-{}",
                    rule.id,
                    rule_policy::random_id().map_err(RuleEditError::Internal)?
                );
            } else if rolled_back.contains(&row.id) {
                rule.id = self.replacement_id(row, scope, &existing)?;
            }
            if let Some(old) = existing.get(rule.id.as_str()) {
                if json!(old) == json!(rule) {
                    // A legacy unsynced file already contains the rule.
                    updates.push(update);
                    continue;
                }
                return Err(RuleEditError::Conflict(DecisionError::Edited.into()));
            }
            if LiteralKey::new(&rule).is_some_and(|key| literals.contains(&key)) {
                // Acknowledgement replaces any stale rollback pointer.
                updates.push(update.reviewed(
                    SavedDecision {
                        action,
                        kind,
                        scope,
                        domain: None,
                        rule_id: None,
                        rule: None,
                        created: now_ms(),
                    },
                    automatic,
                ));
                continue;
            }
            if other_ids.contains(rule.id.as_str()) {
                rule.id = format!(
                    "{}-{}",
                    rule.id,
                    rule_policy::random_id().map_err(RuleEditError::Internal)?
                );
            }
            updates.push(update.reviewed(
                SavedDecision {
                    action,
                    kind,
                    scope,
                    domain: None,
                    rule_id: Some(rule.id.clone()),
                    rule: Some(rule.clone()),
                    created: now_ms(),
                },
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

#[cfg(test)]
mod tests {
    use super::*;
    use kaponir_core::{Category, TokenForm, score::Strategy};

    #[test]
    fn only_rules_with_equivalent_matching_and_effect_are_reusable() {
        let rule = Rule {
            value: Some("BirchFixture".into()),
            kind: "PROJ".into(),
            ..Rule::default()
        };
        let original = LiteralKey::new(&rule).unwrap();
        let same = Rule {
            id: "manual".into(),
            note: "confirmed".into(),
            category: Some(Category::Infra),
            value: Some("birchfixture".into()),
            ..rule.clone()
        };
        assert!(LiteralKey::new(&same) == Some(original));
        for other in [
            Rule {
                action: RuleAction::Keep,
                ..rule.clone()
            },
            Rule {
                kind: "SVC".into(),
                ..rule.clone()
            },
            Rule {
                value: Some("PineFixture".into()),
                ..rule.clone()
            },
            Rule {
                category: Some(Category::Credential),
                ..rule.clone()
            },
            Rule {
                match_type: MatchType::Email,
                ..rule.clone()
            },
            Rule {
                enforced: true,
                ..rule.clone()
            },
            Rule {
                case_sensitive: true,
                ..rule.clone()
            },
            Rule {
                disabled: true,
                ..rule.clone()
            },
            Rule {
                strategy: Some(Strategy::Variable),
                ..rule.clone()
            },
            Rule {
                form: Some(TokenForm::Dns),
                ..rule.clone()
            },
            Rule {
                value: None,
                regex: Some("Birch.*".into()),
                ..rule.clone()
            },
        ] {
            assert!(
                LiteralKey::new(&other) != LiteralKey::new(&rule),
                "{other:?}"
            );
        }
    }
}
