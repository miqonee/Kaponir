//! Coverage and permission to undo are independent. If the last effective
//! rule disappears, only reopen the finding. Never recreate the rule here.
use super::*;
use crate::{
    decisions::{stale, write_status},
    rule_policy::coverage::{ActiveRules, Coverage},
};
use kaponir_core::rules::RuleAction;
use serde::Serialize;
use std::collections::HashMap;

const INDEXED: &str = "journal:covered-index:v2";
// Bump when local matching semantics change. The proxy uses its own codec
// and verifies its engine snapshot independently.
const VERIFIED: &str = "journal:verified-coverage:cli:v1";
const PAGE_SIZE: usize = 256;
const ACTIVE: &str = "review-coverage-v2";
const PREFIX: &str = "review-covered:detector:";

#[derive(Serialize, Deserialize)]
pub(in crate::decisions) struct Link {
    domain: Option<String>,
    retired: bool,
    // Distinguish a stale retry from a new observation after a manual edit.
    pub(super) owned_at: Option<i64>,
}

impl Link {
    pub(in crate::decisions) fn record(
        v: &SqliteVault,
        id: i64,
        decision: Option<&SavedDecision>,
        count: i64,
    ) -> Result<()> {
        let link = Self {
            retired: false,
            domain: decision.and_then(|d| d.domain.clone()),
            owned_at: decision.filter(|d| d.rule_id.is_some()).map(|_| count),
        };
        link.store(v, id)
    }

    fn store(&self, v: &SqliteVault, id: i64) -> Result<()> {
        v.put_app_record(
            &Self::key(id),
            if self.retired {
                "review-retired"
            } else {
                ACTIVE
            },
            &serde_json::to_vec(self)?,
        )?;
        Ok(())
    }

    fn decode(records: Vec<(String, Vec<u8>)>, retired: bool) -> Result<HashMap<i64, Self>> {
        let mut links = HashMap::new();
        for (key, bytes) in records {
            let id = key
                .strip_prefix(PREFIX)
                .ok_or_else(|| anyhow!("invalid coverage key"))?
                .parse()?;
            let link: Self = serde_json::from_slice(&bytes)?;
            if link.retired == retired {
                links.insert(id, link);
            }
        }
        Ok(links)
    }

    fn key(id: i64) -> String {
        format!("{PREFIX}{id}")
    }
}

fn index_page(v: &SqliteVault, after: i64) -> Result<Option<i64>> {
    if v.private_setting(INDEXED)?.is_some() {
        return Ok(None);
    }
    v.transaction(|| {
        // v1 only indexed borrowed rules. Old templates had no saved
        // decision at all. Read status metadata without opening excerpts.
        // Indexing is not proof of ownership. A snapshot from a different
        // schema must not prevent startup or grant permission to undo.
        #[derive(Deserialize, Default)]
        struct Legacy {
            domain: Option<String>,
            rule_id: Option<String>,
        }
        let page = v.covered_journal_page(after, PAGE_SIZE)?;
        let next = page.last().map(|(id, _)| *id);
        for (id, count) in page {
            if let Some(data) = v.app_record(&Link::key(id))?
                && serde_json::from_slice::<Link>(&data).is_ok()
            {
                // A recovered intent may already have written a v2 link.
                continue;
            }
            let saved = v
                .app_record(&format!("review-decision:detector:{id}"))?
                .map(|data| serde_json::from_slice::<Legacy>(&data))
                .transpose()?
                .unwrap_or_default();
            Link {
                domain: saved.domain,
                retired: false,
                owned_at: saved.rule_id.map(|_| count),
            }
            .store(v, id)?;
        }
        if next.is_none() {
            v.delete_private_setting(VERIFIED)?;
            v.set_private_setting(INDEXED, b"1")?;
        }
        Ok(next)
    })
}

impl Journal<'_> {
    fn ensure_index(&self) -> EditResult<()> {
        let mut cursor = 0;
        while let Some(next) = self.vault(|v| index_page(v, cursor))? {
            cursor = next;
        }
        Ok(())
    }

    /// Only open rows can have a retired link. Read the selected keys in
    /// batches, never scan closed history for an explicit edit.
    pub(super) fn retired(&self, ids: impl Iterator<Item = i64>) -> EditResult<HashMap<i64, Link>> {
        let keys: Vec<_> = ids.map(Link::key).collect();
        self.vault(|v| {
            let keys: Vec<_> = keys.iter().map(String::as_str).collect();
            Link::decode(v.app_records_by_id(&keys)?, true)
        })
    }

    /// Called once per CLI review or a changed rule snapshot on the server.
    pub fn reconcile_coverage(&self) -> EditResult<()> {
        self.ensure_index()?;
        let local = matches!(self.0, Backend::Local(..));
        let version = if local {
            let Some(revision) = self.vault(|v| Ok(v.journal_link_revision(ACTIVE, PREFIX)?))?
            else {
                return Ok(());
            };
            Some(revision)
        } else {
            None
        };
        if !local && self.vault(|v| Ok(v.app_record_count(ACTIVE)?))? == 0 {
            return Ok(());
        }
        let sets = self.control()?.rules().map_err(RuleEditError::Internal)?;
        let stamp = if let Some(version) = version {
            let rules = RuleSet::combined_revision(sets.iter().map(|s| (s.scope, &s.file)))
                .map_err(RuleEditError::Internal)?;
            let stamp = [rules, version].concat();
            if self.vault(|v| Ok(v.private_setting(VERIFIED)?))?.as_ref() == Some(&stamp) {
                return Ok(());
            }
            Some(stamp)
        } else {
            None
        };
        let active = self.matcher(sets)?;
        let mut cursor = 0;
        let mut reopened = false;
        loop {
            let page = self.vault(|v| Ok(v.app_records_page(ACTIVE, &mut cursor, PAGE_SIZE)?))?;
            if page.is_empty() {
                break;
            }
            let links = Link::decode(page, false).map_err(RuleEditError::Internal)?;
            reopened |= self.check_links(&active, links)?;
        }
        // Publish only a fully checked, unchanged snapshot. A concurrent
        // observation or link replacement must force the next full pass.
        if !reopened && let Some(stamp) = stamp {
            self.vault(|v| {
                v.transaction(|| {
                    if v.journal_link_revision(ACTIVE, PREFIX)? == version {
                        v.set_private_setting(VERIFIED, &stamp)?;
                    }
                    Ok(())
                })
            })?;
        }
        Ok(())
    }

    /// The dirty set is shared with other writers. An interrupted or failed
    /// pass leaves unacknowledged observations for the next request.
    pub(crate) fn reconcile_observations(&self, active: &ActiveRules) -> EditResult<()> {
        let mut page = self.vault(|v| Ok(v.journal_rechecks(0, PAGE_SIZE)?))?;
        if page.is_empty() {
            return Ok(());
        }
        self.ensure_index()?;
        while let Some(&(cursor, _)) = page.last() {
            let keys: Vec<_> = page.iter().map(|(id, _)| Link::key(*id)).collect();
            let links = self.vault(|v| {
                let keys: Vec<_> = keys.iter().map(String::as_str).collect();
                Link::decode(v.app_records_by_id(&keys)?, false)
            })?;
            self.check_links(active, links)?;
            self.vault(|v| Ok(v.finish_journal_rechecks(&page)?))?;
            page = self.vault(|v| Ok(v.journal_rechecks(cursor, PAGE_SIZE)?))?;
        }
        Ok(())
    }

    fn check_links(&self, active: &ActiveRules, links: HashMap<i64, Link>) -> EditResult<bool> {
        let ids: Vec<_> = links.keys().copied().collect();
        if !active.has_covering_rules() {
            // No matcher needs the excerpts. Read and authenticate the rows
            // once under the page's writer lock, so they cannot go stale.
            return self.vault(|v| {
                v.transaction(|| {
                    let mut rows = v.journal_rows_by_id(&ids)?;
                    rows.retain(|row| covered_action(row).is_some());
                    reopen(v, &rows, links)
                })
            });
        }
        // Matching arbitrary rules must stay outside the vault lock.
        let mut rows = self.vault(|v| Ok(v.journal_rows_by_id(&ids)?))?;
        rows.retain(|row| {
            let Some(expected) = covered_action(row) else {
                return false;
            };
            // An explicit DOM override can differ from the detector kind.
            if let Some(domain) = &links[&row.id].domain {
                return !active
                    .covering_finding(domain, "", None, false, "DOM")
                    .is_some_and(|r| r.action == expected);
            }
            !matches!(active.detector(row),Coverage::Matched(rule) if rule.action==expected)
        });
        if rows.is_empty() {
            return Ok(false);
        }
        let effect = Effect::journal(&rows, "open").map_err(RuleEditError::Internal)?;
        self.vault(|v| {
            v.transaction(|| {
                if !effect.current(v)? {
                    return Err(stale().into());
                }
                reopen(v, &rows, links)
            })
        })
    }
}

fn covered_action(row: &JournalRow) -> Option<RuleAction> {
    match row.status.as_str() {
        "masked" => Some(RuleAction::Mask),
        "kept" => Some(RuleAction::Keep),
        _ => None,
    }
}

// Both paths hold the page transaction. A concurrent decision can replace
// a link without changing the status. Verify the complete stored payload
// before overwriting it, including fields this reader may not understand.
fn reopen(v: &SqliteVault, rows: &[JournalRow], mut links: HashMap<i64, Link>) -> Result<bool> {
    for row in rows {
        let mut link = links.remove(&row.id).ok_or_else(stale)?;
        if v.app_record(&Link::key(row.id))? != Some(serde_json::to_vec(&link)?) {
            return Err(stale().into());
        }
        write_status(v, row.id, "open")?;
        // Upsert in place with a new nonce and the retired record kind.
        // The marker grants no right to roll back a previous decision.
        link.retired = true;
        link.store(v, row.id)?;
    }
    Ok(!rows.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use kaponir_core::{Category, Vault, Verdict, journal::JournalEntry};

    #[test]
    fn replacing_a_link_with_the_same_status_rolls_back_the_whole_page() -> Result<()> {
        let mut v = SqliteVault::open_in_memory(&[17; 32])?;
        let mut rows = Vec::new();
        for value in ["birch", "maple"] {
            v.record(&JournalEntry {
                kind: "PROJ".into(),
                category: Category::Infra,
                recognizer: "fixture".into(),
                value: value.into(),
                shape: "x".into(),
                context: value.into(),
                context_span: None,
                probability: 0.5,
                applied: Verdict::Uncertain,
                evidence: vec![],
            })?;
            let id = v.journal_id("PROJ", value)?.unwrap();
            assert!(v.set_journal_status(id, "masked")?);
            Link::record(&v, id, None, 1)?;
            rows.push(v.journal_row(id)?.unwrap());
        }
        let links = Link::decode(v.app_records(ACTIVE, PAGE_SIZE)?, false)?;
        // A decision was published after the links were read, before BEGIN.
        Link {
            domain: Some("example.net".into()),
            retired: false,
            owned_at: Some(1),
        }
        .store(&v, rows[1].id)?;
        let latest = v.app_record_versions(ACTIVE)?;
        let result = v.transaction(|| reopen(&v, &rows, links));
        assert!(matches!(
            result.unwrap_err().downcast_ref::<RuleEditError>(),
            Some(RuleEditError::Conflict(_))
        ));
        assert_eq!(v.app_record_versions(ACTIVE)?, latest);
        assert_eq!(v.app_record_count("review-retired")?, 0);
        assert_eq!(v.stats()?.journal_open, 0);
        Ok(())
    }
}
