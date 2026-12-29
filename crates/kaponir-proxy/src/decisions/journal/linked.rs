//! A finding acknowledged through someone else's rule keeps no rollback right.
//! Recheck only those links when the scoped files change. Never modify a rule here.
use super::*;
use crate::{learning, rule_policy::coverage::Coverage};
use kaponir_core::rules::RuleAction;
use std::collections::HashMap;

const INDEXED: &str = "journal:covered-index:v1";
const PREFIX: &str = "review-covered:detector:";

fn linked_ids(v: &SqliteVault) -> Result<HashMap<i64, String>> {
    if v.private_setting(INDEXED)?.is_none() {
        learning::transaction(v, || {
            // Previous releases recorded a null owner, but did not index these links.
            let prefix = "review-decision:detector:";
            for key in v.app_record_ids("review-decision")? {
                let Some(id) = key.strip_prefix(prefix).and_then(|n| n.parse::<i64>().ok()) else {
                    continue;
                };
                let Some(bytes) = v.app_record(&key)? else {
                    continue;
                };
                if let Ok(saved) = serde_json::from_slice::<SavedDecision>(&bytes)
                    && saved.rule_id.is_none()
                    && v.journal_row(id)?
                        .is_some_and(|r| matches!(r.status.as_str(), "masked" | "kept"))
                {
                    v.put_app_record(
                        &format!("{PREFIX}{id}"),
                        "review-covered",
                        saved.domain.unwrap_or_default().as_bytes(),
                    )?;
                }
            }
            v.set_private_setting(INDEXED, b"1")?;
            Ok(())
        })?;
    }
    v.app_records("review-covered", i64::MAX as usize)?
        .into_iter()
        .map(|(key, bytes)| {
            let id = key
                .strip_prefix(PREFIX)
                .ok_or_else(|| anyhow!("invalid coverage key"))?
                .parse()?;
            Ok((id, String::from_utf8(bytes)?))
        })
        .collect()
}

impl Journal<'_> {
    /// Called once per CLI review or a changed rule snapshot on the server.
    pub fn reconcile_coverage(&self) -> EditResult<()> {
        let links = self.vault(linked_ids)?;
        let ids: Vec<_> = links.keys().copied().collect();
        if ids.is_empty() {
            return Ok(());
        }
        let sets = self.control()?.rules().map_err(RuleEditError::Internal)?;
        let mut rows = self.vault(|v| Ok(v.journal_rows_by_id(&ids)?))?;
        let active = self.coverage(&sets, rows.iter().any(|r| r.context_span.is_some()))?;
        rows.retain(|row| {
            let expected = match row.status.as_str() {
                "masked" => RuleAction::Mask,
                "kept" => RuleAction::Keep,
                _ => return false,
            };
            let Some(active) = active.as_ref() else {
                return true;
            };
            // An explicit DOM override can differ from the detector kind.
            let domain = &links[&row.id];
            if !domain.is_empty() {
                return !active
                    .covering_finding(domain, "", None, false, "DOM")
                    .is_some_and(|rule| rule.action == expected);
            }
            !matches!(active.detector(row),Coverage::Matched(rule) if rule.action==expected)
        });
        if rows.is_empty() {
            return Ok(());
        }
        let effect = Effect::journal(&rows, "open").map_err(RuleEditError::Internal)?;
        self.vault(|v| {
            learning::transaction(v, || {
                // A concurrent owner can replace a link without changing the status.
                if !effect.current(v)? {
                    return Err(super::super::stale().into());
                }
                for row in &rows {
                    if v.app_record(&format!("{PREFIX}{}", row.id))?.is_none() {
                        return Err(super::super::stale().into());
                    }
                }
                effect.apply(v)
            })
        })
    }
}
