//! Classification is separate from saving so the server can call the provider
//! off the async executor. Neither path may save a heuristic or expose a credential.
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
            return Err(invalid("invalid_classification_response"));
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
                sensitive: matches!(policy, Policy::Api).then_some(cls.action == RuleAction::Mask),
            });
        }
        Ok(Self {
            items,
            auto_saved: 0,
        })
    }
}

impl Journal<'_> {
    pub fn candidates(&self, ids: &[i64]) -> EditResult<Vec<JournalRow>> {
        if ids.is_empty() {
            return self.vault(|v| Ok(v.journal(Some("open"), 500)?));
        }
        let mut rows = self.select(ids, None, None)?;
        rows.retain(|row| row.status == "open");
        Ok(rows)
    }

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
        if !save || self.control().is_err() {
            return Ok(report);
        }
        let threshold = threshold.clamp(0.5, 0.99);
        let mut grouped: HashMap<_, (usize, _)> = HashMap::new();
        let mut batches: Vec<(Decision<'_>, Vec<usize>)> = Vec::new();
        for (index, (row, cls)) in rows.iter().zip(results).enumerate() {
            let action = match cls.action {
                RuleAction::Mask => Action::Mask,
                RuleAction::Keep => Action::Keep,
            };
            if !policy.accepts(cls, threshold) {
                continue;
            }

            let decision = Decision {
                action,
                scope: cls.scope,
                kind: (action == Action::Mask).then_some(cls.kind.as_str()),
            };
            // Different occurrences of a label can denote different full domains.
            // Literals, however, must validate every linked row in one transaction.
            if !decision.is_domain(row) {
                let key = (cls.scope, row.value.as_str());
                let target = (cls.action, decision.kind.map(str::to_ascii_uppercase));
                if let Some((batch, previous)) = grouped.get(&key) {
                    if *previous == target {
                        let (_, indices) = &mut batches[*batch];
                        indices.push(index);
                    }
                    continue;
                }
                grouped.insert(key, (batches.len(), target));
            }
            batches.push((decision, vec![index]));
        }

        for (decision, indices) in batches {
            let count_domain =
                matches!(policy, Policy::Api) && decision.is_domain(&rows[indices[0]]);
            let selection = indices.iter().map(|&i| rows[i].clone()).collect();
            if self
                .apply(selection, decision, count_domain, CoveragePolicy::Explicit)
                .is_ok()
            {
                report.auto_saved += indices.len();
                for index in indices {
                    report.items[index].auto_saved = true;
                }
            }
        }
        Ok(report)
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
