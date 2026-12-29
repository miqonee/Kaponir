//! Classification is separate from saving so the server can call the provider
//! off the async executor. Neither path may save a heuristic or expose a credential.
use super::rules::PlanRow;
use super::*;
use kaponir_core::{
    Category, Engine,
    s1::{self, CandidateView, Disclosure, RuleClassification},
};
use std::collections::HashMap;

/// Preserve the published threshold boundary and fallback of each interface.
#[derive(Clone, Copy)]
pub enum Policy {
    Cli,
    Api,
}

fn view(row: &JournalRow, disclosure: Disclosure, is_word: bool) -> CandidateView {
    let category = serde_json::from_value(json!(row.category)).unwrap_or(Category::Custom);
    let disclosure = if category == Category::Credential {
        Disclosure::L0
    } else {
        disclosure
    };
    CandidateView {
        features: s1::features(&row.value, is_word),
        kind: row.kind.clone(),
        category,
        recognizer: row.recognizer.clone(),
        surface: (disclosure >= Disclosure::L1).then(|| row.value.clone()),
        context: (disclosure >= Disclosure::L2).then(|| row.context.clone()),
    }
}

impl Policy {
    fn accepts(self, cls: &RuleClassification, threshold: f32) -> bool {
        cls.source != "heuristic"
            && cls.confidence.is_finite()
            && match self {
                Self::Cli => cls.confidence >= threshold,
                Self::Api => cls.confidence > threshold,
            }
    }

    pub fn classify(self, engine: &Engine, rows: &[JournalRow]) -> Result<Vec<RuleClassification>> {
        // Preserve the provider's batch limit for large explicit selections.
        let mut results = Vec::with_capacity(rows.len());
        for batch in rows.chunks(500) {
            results.extend(self.classify_batch(engine, batch)?);
        }
        Ok(results)
    }

    fn classify_batch(
        self,
        engine: &Engine,
        rows: &[JournalRow],
    ) -> Result<Vec<RuleClassification>> {
        let config = engine.s1_config();
        let disclosure = config.map_or(Disclosure::L0, |s| s.provider.max_disclosure());
        let views: Vec<_> = rows
            .iter()
            .map(|row| view(row, disclosure, engine.lexicon().is_word(&row.value)))
            .collect();
        let result = config
            .ok_or_else(|| anyhow!("categorization_disabled"))
            .and_then(|s| {
                let result = s
                    .provider
                    .classify(&views, &s1::disclosure_profile(&s.profile))
                    .map_err(|_| anyhow!("categorization_failed"))?;
                anyhow::ensure!(
                    result.len() == rows.len(),
                    "invalid_classification_response"
                );
                Ok(result)
            });
        match self {
            Self::Api => result,
            Self::Cli => result.or_else(|_| {
                Ok(rows
                    .iter()
                    .zip(&views)
                    .map(|(r, v)| s1::classify_from_score(v, r.probability as f32, "heuristic"))
                    .collect())
            }),
        }
    }
}

/// Public, bounded reason codes. Never serialize a path or a raw storage error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SaveReason {
    BelowThreshold,
    Heuristic,
    InvalidConfidence,
    ConflictingRecommendation,
    ReadOnly,
    ReviewStale,
    RuleConflict,
    RuleListChanged,
    InvalidRule,
    StorageError,
    InternalError,
}

impl SaveReason {
    fn failure(error: &RuleEditError) -> Self {
        match error {
            RuleEditError::ReadOnly => Self::ReadOnly,
            RuleEditError::Internal(e)
                if e.is::<std::io::Error>() || e.is::<kaponir_core::vault::VaultError>() =>
            {
                Self::StorageError
            }
            RuleEditError::Internal(_) => Self::InternalError,
            RuleEditError::Edit(e) | RuleEditError::Conflict(e) => {
                match e.downcast_ref::<DecisionError>() {
                    Some(DecisionError::Stale) => Self::ReviewStale,
                    Some(DecisionError::Edited) => Self::RuleConflict,
                    _ if e.is::<CoverageError>() => Self::RuleConflict,
                    _ if matches!(error, RuleEditError::Conflict(_)) => Self::RuleListChanged,
                    _ => Self::InvalidRule,
                }
            }
        }
    }
}

struct Group<'a> {
    decision: Decision<'a>,
    indices: Vec<usize>,
}

#[derive(serde::Serialize)]
pub struct Item<'a> {
    pub id: i64,
    pub value: &'a str,
    pub action: RuleAction,
    pub kind: &'a str,
    pub scope: Scope,
    pub confidence: f32,
    pub auto_saved: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub save_reason: Option<SaveReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sensitive: Option<bool>,
}

pub struct Report<'a> {
    pub items: Vec<Item<'a>>,
    pub auto_saved: usize,
}

impl<'a> Report<'a> {
    /// A preview has no handle to the vault or the rule editor.
    pub(crate) fn preview(
        rows: &'a [JournalRow],
        results: &'a [RuleClassification],
        policy: Policy,
    ) -> EditResult<Self> {
        if rows.len() != results.len() {
            return Err(invalid(DecisionError::InvalidResponse));
        }
        let mut items = Vec::with_capacity(rows.len());
        for (row, cls) in rows.iter().zip(results) {
            items.push(Item {
                id: row.id,
                value: &row.value,
                action: cls.action,
                kind: &cls.kind,
                scope: cls.scope,
                confidence: cls.confidence,
                auto_saved: false,
                save_reason: None,
                sensitive: matches!(policy, Policy::Api).then_some(cls.action == RuleAction::Mask),
            });
        }
        Ok(Self {
            items,
            auto_saved: 0,
        })
    }
}

/// Consumed at the save boundary. An in-process engine can change even
/// when its scoped files stay the same (for example after retraining).
pub struct ClassificationSnapshot {
    revision: Option<[u8; 32]>,
    running: Option<std::sync::Arc<Engine>>,
}

impl Journal<'_> {
    fn classification_revision(&self) -> EditResult<Option<[u8; 32]>> {
        if matches!(self.0, Backend::Proxy(st) if st.control.is_none()) {
            return Ok(None);
        }
        let sets = self.control()?.rules().map_err(RuleEditError::Internal)?;
        RuleSet::combined_revision(sets.iter().map(|s| (s.scope, &s.file)))
            .map(Some)
            .map_err(RuleEditError::Internal)
    }

    /// Take the revision from the engine that will actually classify the rows.
    /// Hosts with an unbound engine still check their rule store on both sides.
    pub fn classification_snapshot(&self, engine: &Engine) -> EditResult<ClassificationSnapshot> {
        let running = match self.0 {
            Backend::Local(..) => None,
            Backend::Proxy(st) => Some(st.engine()),
        };
        if running
            .as_ref()
            .is_some_and(|e| !std::ptr::eq(e.as_ref(), engine))
        {
            return Err(RuleEditError::Conflict(anyhow!("rule_list_changed")));
        }
        let revision = match engine.rule_revision() {
            Some(bound) => Some(bound),
            None => self.classification_revision()?,
        };
        Ok(ClassificationSnapshot { revision, running })
    }

    /// Call after the provider returns and, on the server, under the writer
    /// lock. No group can be published from a stale classification.
    pub fn finish_classification<'a>(
        &self,
        rows: &'a [JournalRow],
        results: &'a [RuleClassification],
        policy: Policy,
        before: Option<ClassificationSnapshot>,
        threshold: f32,
    ) -> EditResult<Report<'a>> {
        let Some(before) = before else {
            return Report::preview(rows, results, policy);
        };
        if matches!(self.0, Backend::Proxy(st) if before.running.as_ref().is_none_or(|old| !std::sync::Arc::ptr_eq(old,&st.engine())))
            || before.revision != self.classification_revision()?
        {
            return Err(RuleEditError::Conflict(anyhow!("rule_list_changed")));
        }
        self.classified(rows, results, policy, true, threshold)
    }

    pub fn candidates(&self, ids: &[i64]) -> EditResult<Vec<JournalRow>> {
        if ids.is_empty() {
            return self.vault(|v| Ok(v.journal(Some("open"), 500)?));
        }
        let mut rows = self.select(ids, None, None)?;
        rows.retain(|row| row.status == "open");
        Ok(rows)
    }

    /// For synchronous, already validated decisions. Call finish_classification
    /// with the original snapshot when a provider was consulted.
    /// Independent classifications may target different scopes. Count success
    /// only after the row is committed. Never acknowledge a conflicting duplicate.
    pub fn classified<'a>(
        &self,
        rows: &'a [JournalRow],
        results: &'a [RuleClassification],
        policy: Policy,
        save: bool,
        threshold: f32,
    ) -> EditResult<Report<'a>> {
        let mut report = Report::preview(rows, results, policy)?;
        if !save {
            return Ok(report);
        }
        let threshold = threshold.clamp(0.5, 0.99);
        let mut literals: HashMap<_, (usize, _)> = HashMap::new();
        let mut groups: Vec<Group<'_>> = Vec::new();
        let mut scopes = HashMap::new();
        let mut ordered = false;
        let mut has_domain = false;
        for (index, (row, cls)) in rows.iter().zip(results).enumerate() {
            if !policy.accepts(cls, threshold) {
                report.items[index].save_reason = Some(if cls.source == "heuristic" {
                    SaveReason::Heuristic
                } else if !cls.confidence.is_finite() {
                    SaveReason::InvalidConfidence
                } else {
                    SaveReason::BelowThreshold
                });
                continue;
            }
            let action = match cls.action {
                RuleAction::Mask => Action::Mask,
                RuleAction::Keep => Action::Keep,
            };
            let decision = Decision {
                action,
                scope: cls.scope,
                kind: (action == Action::Mask).then_some(cls.kind.as_str()),
            };
            scopes.entry(cls.scope).or_insert(index);
            // Equal literals form indivisible groups. A domain label may
            // refer to different hosts depending on its surrounding text.
            if decision.is_domain(row) {
                has_domain = true;
            } else {
                let key = (cls.scope, row.value.to_lowercase());
                let target = (cls.action, decision.kind.map(str::to_ascii_uppercase));
                if let Some((group, previous)) = literals.get(&key) {
                    if *previous == target {
                        groups[*group].indices.push(index);
                    } else {
                        report.items[index].save_reason =
                            Some(SaveReason::ConflictingRecommendation);
                    }
                    continue;
                }
                // A later MASK must not jump ahead of an earlier KEEP for
                // the same value just because its scope was seen first.
                ordered |= scopes.keys().any(|scope| {
                    *scope != cls.scope && literals.contains_key(&(*scope, key.1.clone()))
                });
                literals.insert(key, (groups.len(), target));
            }
            groups.push(Group {
                decision,
                indices: vec![index],
            });
        }
        // Only independent scopes can be reordered. A domain can overlap
        // a literal or its parent in another scope, so retain input order.
        if !ordered && !has_domain {
            groups.sort_by_key(|g| scopes[&g.decision.scope]);
        }
        for batch in groups.chunk_by(|a, b| {
            a.decision.scope == b.decision.scope
                && (!has_domain || a.decision.action == b.decision.action)
        }) {
            self.save_groups(batch, rows, policy, &mut report);
        }
        Ok(report)
    }

    fn save_groups(
        &self,
        groups: &[Group<'_>],
        rows: &[JournalRow],
        policy: Policy,
        report: &mut Report<'_>,
    ) {
        let selection: Vec<_> = groups
            .iter()
            .flat_map(|g| {
                g.indices.iter().map(move |&i| PlanRow {
                    row: &rows[i],
                    decision: g.decision,
                    automatic: matches!(policy, Policy::Api) && g.decision.is_domain(&rows[i]),
                })
            })
            .collect();
        let failure = self
            .save_classified(&selection)
            .err()
            .as_ref()
            .map(SaveReason::failure);
        // Only a row-local validation failure can be isolated. Never retry
        // publication, a failed store or a changed file as a smaller batch.
        if groups.len() > 1
            && matches!(
                failure,
                Some(SaveReason::ReviewStale | SaveReason::RuleConflict | SaveReason::InvalidRule)
            )
        {
            let (left, right) = groups.split_at(groups.len() / 2);
            self.save_groups(left, rows, policy, report);
            self.save_groups(right, rows, policy, report);
            return;
        }
        for &i in groups.iter().flat_map(|g| &g.indices) {
            report.items[i].save_reason = failure;
            if failure.is_none() {
                report.items[i].auto_saved = true;
                report.auto_saved += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kaponir_core::{Vault, journal::JournalEntry, score::Verdict};

    #[test]
    fn credentials_stay_at_l0_even_when_the_provider_supports_context() {
        let mut vault = SqliteVault::open_in_memory(&[4; 32]).unwrap();
        vault
            .record(&JournalEntry {
                kind: "SECRET".into(),
                category: Category::Credential,
                recognizer: "fixture".into(),
                shape: "x".into(),
                value: "fixture".into(),
                context: "Synthetic fixture".into(),
                context_span: None,
                probability: 0.5,
                applied: Verdict::Uncertain,
                evidence: vec![],
            })
            .unwrap();
        let mut row = vault.journal(Some("open"), 1).unwrap().pop().unwrap();
        let protected = view(&row, Disclosure::L2, false);
        assert_eq!(protected.category, Category::Credential);
        assert!(protected.surface.is_none() && protected.context.is_none());
        row.category = "infra".into();
        let ordinary = view(&row, Disclosure::L2, false);
        assert_eq!(ordinary.surface.as_deref(), Some(row.value.as_str()));
        assert_eq!(ordinary.context.as_deref(), Some(row.context.as_str()));
    }
}
