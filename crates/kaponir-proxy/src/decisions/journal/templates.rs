//! A template match selects candidates. Only an effective mask of the
//! recorded occurrence closes the row, just as for a literal decision.
use super::*;
use crate::rule_policy::coverage::Coverage;
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct TemplateOutcome {
    pub closed: usize,
    pub closed_ids: Vec<i64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<SkippedTemplateRow>,
    #[serde(skip)]
    pub added: bool,
}

#[derive(Debug, Serialize)]
pub struct SkippedTemplateRow {
    pub id: i64,
    pub reason: &'static str,
}

impl Journal<'_> {
    /// Preserve the original library result for callers that only need counts.
    pub fn template(&self, scope: Scope, template: &str, note: &str) -> EditResult<(usize, bool)> {
        let report = self.apply_template(scope, template, note)?;
        Ok((report.closed, report.added))
    }

    pub fn apply_template(
        &self,
        scope: Scope,
        template: &str,
        note: &str,
    ) -> EditResult<TemplateOutcome> {
        let (re, _) = kaponir_recognizers::rules::compile_template(template)
            .map_err(|e| RuleEditError::Edit(anyhow!("template: {e}")))?;
        let re = regex::RegexBuilder::new(&format!("^(?:{re})$"))
            .case_insensitive(true)
            .build()
            .map_err(|e| RuleEditError::Edit(e.into()))?;
        let rule = Rule {
            template: Some(template.into()),
            note: note.into(),
            ..Rule::default()
        };
        let mut rows = self.vault(|v| Ok(v.journal(Some("open"), i64::MAX as usize)?))?;
        rows.retain(|row| row.covered_by(|word| re.is_match(word)));
        let mut sets = self.active_sets()?;
        let standalone = RuleSet {
            scope,
            location: String::new(),
            file: kaponir_core::rules::RuleFile {
                rules: vec![rule.clone()],
                ..Default::default()
            },
        };
        // Require a sensitive slot covering the occurrence even if an unrelated
        // mask already covers some other part of the same word.
        let proposed = self.matcher(vec![standalone])?;
        let index = match sets.iter().position(|set| set.scope == scope) {
            Some(index) => index,
            None => {
                sets.push(RuleSet {
                    scope,
                    location: String::new(),
                    file: Default::default(),
                });
                sets.len() - 1
            }
        };
        let file = &mut sets[index].file;
        let revision = RuleSet::file_revision(file).map_err(RuleEditError::Internal)?;
        let added = !has_template(file, &rule);
        if added {
            file.rules.push(rule.clone());
        }
        let effective = self.matcher(sets)?;
        let mut skipped = Vec::new();
        rows.retain(|row| {
            let reason = match (proposed.detector(row), effective.detector(row)) {
                (Coverage::Matched(_), Coverage::Matched(winner))
                    if winner.action == RuleAction::Mask =>
                {
                    return true;
                }
                (Coverage::Matched(_), Coverage::Matched(_)) => "rule_action_conflict",
                _ => "rule_misses_occurrence",
            };
            skipped.push(SkippedTemplateRow { id: row.id, reason });
            false
        });
        let effect = Effect::journal(&rows, "masked").map_err(RuleEditError::Internal)?;
        if added {
            self.publish(scope, &revision, RuleChange::add(rule), effect)?;
        } else {
            self.vault(|v| effect.save(v))?;
        }
        Ok(TemplateOutcome {
            closed: rows.len(),
            closed_ids: rows.iter().map(|row| row.id).collect(),
            added,
            skipped,
        })
    }
}
