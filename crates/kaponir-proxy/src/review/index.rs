//! One matcher and a bounded set of projections per proxy. Membership is read
//! from SQLite each time: external edits, deletions, status-only changes and
//! repeated observations in the same second must all be visible.
use super::*;
use kaponir_vault::SqliteVault;
use std::sync::{Arc, Mutex, Weak};

pub(super) const MAX_ROWS: usize = 32_768;

#[derive(Default)]
pub(crate) struct Cache {
    rules: Mutex<Option<Compiled>>,
    index: Mutex<Index>,
    pub(super) history: Mutex<compact::History>,
    jobs: Mutex<HashMap<String, JobStamp>>,
}

struct Compiled {
    revisions: Vec<(Scope, String)>,
    rules: Arc<ActiveRules>,
}

#[derive(Default)]
struct Index {
    rules: Weak<ActiveRules>,
    rows: HashMap<String, Row>,
}

#[derive(Clone, Copy)]
struct Row {
    version: [u8; 12],
    updated: u64,
    // pending_id may itself be the sensitive value. Keep only a digest.
    pending: Option<blake3::Hash>,
    count: u64,
    replaces: Option<blake3::Hash>,
}

impl Row {
    fn new(value: &Value, version: [u8; 12]) -> Self {
        let pending = needs_decision(value).then(|| {
            let id = paths::pending_id(
                value["kind"].as_str().unwrap_or_default(),
                paths::scope(value),
                value["value"].as_str().unwrap_or_default(),
            );
            blake3::hash(id.as_bytes())
        });
        Self {
            version,
            updated: value["updated"].as_u64().unwrap_or(0),
            pending,
            count: multiplicity(value),
            replaces: link(value),
        }
    }
}

fn link(value: &Value) -> Option<blake3::Hash> {
    let source = value["detector_match"]["key"].as_str()?;
    // A rejection, rollback, expired proof or KEEP is never mask coverage.
    (needs_decision(value)
        || matches!(value["state"].as_str(), Some("active" | "covered"))
            && value["document_rule"]["action"] == "mask")
        .then(|| blake3::hash(source.as_bytes()))
}

fn multiplicity(value: &Value) -> u64 {
    value["journal_count"].as_u64().unwrap_or(1)
}

// The queue, history and cached counters must all use the same test. One
// excerpt cannot prove that a broader rule covers every repeat in the journal.
#[derive(Default)]
pub(super) struct Links(HashMap<blake3::Hash, (u64, u64)>);

pub(super) struct Projection {
    pub rows: Vec<Value>,
    // Frozen selections and journal links still refer to the original bounds.
    pub originals: Vec<Value>,
}

impl Links {
    fn add(&mut self, key: Option<blake3::Hash>, pending: bool) {
        if let Some(key) = key {
            let (total, masked) = self.0.entry(key).or_default();
            *total += 1;
            *masked += u64::from(!pending);
        }
    }
    fn covered(&self, key: &str, count: u64) -> Option<bool> {
        let &(total, masked) = self.0.get(&blake3::hash(key.as_bytes()))?;
        (total == count).then_some(masked == count)
    }
    pub(super) fn fold(mut self, mut rows: Vec<Value>) -> Projection {
        let mut originals = Vec::new();
        for row in &rows {
            self.add(link(row), needs_decision(row));
        }
        if self.0.is_empty() {
            return Projection { rows, originals };
        }
        rows.retain_mut(|row| {
            if needs_decision(row)
                && let Some(key) = row["key"].as_str()
                && let Some(masked) = self.covered(key, multiplicity(row))
            {
                if !masked {
                    originals.push(row.take());
                    return false;
                }
                row["state"] = json!("covered");
            }
            true
        });
        Projection { rows, originals }
    }
}

impl Cache {
    pub(crate) fn rules(
        &self,
        sets: Vec<crate::RuleSet>,
        codec: &kaponir_core::TokenCodec,
    ) -> anyhow::Result<Arc<ActiveRules>> {
        let revisions = sets
            .iter()
            .map(|set| Ok((set.scope, set.revision()?)))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let mut current = self.rules.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = &*current
            && revisions == hit.revisions
            && codec.prefix() == hit.rules.prefix()
        {
            return Ok(hit.rules.clone());
        }
        let rules = Arc::new(ActiveRules::with_codec(sets, codec)?);
        *current = Some(Compiled {
            revisions,
            rules: rules.clone(),
        });
        Ok(rules)
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum View {
    Count,
    LearningCount,
    Queue,
    History,
}

#[derive(Default)]
pub(super) struct Catalog {
    pub pending: usize,
    pub ordered: Vec<(String, u64)>,
    pub queue: Vec<Value>,
    pub links: Links,
    pub covered: HashSet<String>,
}

enum Evidence {
    Detector(Box<kaponir_vault::JournalRow>),
    Learning(Vec<u8>),
}

impl Evidence {
    fn item(self) -> anyhow::Result<Value> {
        match self {
            Self::Detector(row) => detector_item(&row),
            Self::Learning(bytes) => Ok(learning_item(serde_json::to_value(
                serde_json::from_slice::<learning::Entry>(&bytes)?,
            )?)),
        }
    }
}

fn fetch<'a>(
    v: &SqliteVault,
    keys: impl Iterator<Item = &'a str>,
) -> anyhow::Result<HashMap<String, Evidence>> {
    let mut ids = Vec::new();
    let mut entries = Vec::new();
    for key in keys {
        if let Some(id) = key.strip_prefix("detector:") {
            ids.push(id.parse()?);
        } else if let Some(id) = key.strip_prefix("learning:") {
            entries.push(id);
        }
    }
    let mut rows = HashMap::new();
    for row in v.journal_rows_by_id(&ids)? {
        rows.insert(
            format!("detector:{}", row.id),
            Evidence::Detector(Box::new(row)),
        );
    }
    for (id, bytes) in v.app_records_by_id(&entries)? {
        rows.insert(format!("learning:{id}"), Evidence::Learning(bytes));
    }
    Ok(rows)
}

pub(super) fn page(st: &Shared, keys: &[(String, u64)]) -> anyhow::Result<Vec<Value>> {
    let mut rows = st.with_vault(|_, v| fetch(v, keys.iter().map(|(key, _)| key.as_str())))?;
    keys.iter()
        .map(|(key, _)| {
            rows.remove(key)
                .ok_or_else(|| anyhow::anyhow!("review_stale"))?
                .item()
        })
        .collect()
}

// Only entered by read endpoints, outside with_vault. Serialize cold fills so
// simultaneous info and list requests do not classify the same records twice.
pub(super) fn catalog(
    st: &Shared,
    rules: &Arc<ActiveRules>,
    view: View,
) -> anyhow::Result<Catalog> {
    let mut cache = st
        .review_cache
        .index
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if !cache.rules.ptr_eq(&Arc::downgrade(rules)) {
        cache.rows.clear();
        cache.rules = Arc::downgrade(rules);
    }
    let mut result = Catalog::default();
    let (versions, mut raw) = st.with_vault(|_, v| {
        if view == View::History {
            for (id, t) in v.decided_journal_clocks()? {
                result
                    .ordered
                    .push((format!("detector:{id}"), t.saturating_mul(1000) as u64));
            }
        }
        let mut versions = Vec::new();
        if view != View::LearningCount {
            versions.extend(
                v.open_journal_versions()?
                    .into_iter()
                    .map(|(id, nonce)| (format!("detector:{id}"), nonce)),
            );
        }
        for &state in learning::ENTRY_STATES {
            if view != View::History
                && !matches!(
                    state,
                    learning::EntryState::Pending
                        | learning::EntryState::Conflict
                        | learning::EntryState::Active
                )
            {
                continue;
            }
            versions.extend(
                v.app_record_versions(&format!("learning-entry-{state}"))?
                    .into_iter()
                    .filter(|(id, _)| {
                        view == View::History
                            || state != learning::EntryState::Active
                            || id.starts_with("learning:entry:v126:")
                    })
                    .map(|(id, nonce)| (format!("learning:{id}"), nonce)),
            );
        }
        let raw = fetch(
            v,
            versions.iter().filter_map(|(key, version)| {
                let hit = cache.rows.get(key).filter(|r| r.version == *version);
                (hit.is_none() || view == View::Queue && hit.is_some_and(|r| r.pending.is_some()))
                    .then_some(key.as_str())
            }),
        )?;
        Ok((versions, raw))
    })?;

    // Parsing and matching run outside the shared vault lock.
    let mut pending = Vec::new();
    let mut tracked = Vec::new();
    if cache.rows.len() >= MAX_ROWS && view == View::History {
        let current: HashSet<_> = versions.iter().map(|(key, _)| key.as_str()).collect();
        cache.rows.retain(|key, _| current.contains(key.as_str()));
    }
    for (key, version) in versions {
        let mut item = raw.remove(&key).map(Evidence::item).transpose()?;
        // A session receipt depends on recommendations, declines and the
        // learning revision. These can change without rewriting the entry.
        // Let enrich handle queue candidates in their original order.
        if item.as_ref().is_some_and(remember::observes_finding) {
            let item = item.expect("observed finding");
            if view == View::Queue {
                result.queue.push(item);
            } else {
                tracked.push(item);
            }
            continue;
        }
        let row = if let Some(hit) = cache.rows.get(&key).filter(|r| r.version == version) {
            *hit
        } else {
            let value = item
                .as_mut()
                .ok_or_else(|| anyhow::anyhow!("review_stale"))?;
            if needs_decision(value)
                || value["state"] == "conflict" && value["reason"] == "existing_rule"
                || value["detector_match"]["key"].is_string()
            {
                rules.project(value);
            }
            let row = Row::new(value, version);
            if cache.rows.len() < MAX_ROWS {
                cache.rows.insert(key.clone(), row);
            }
            row
        };
        if row.pending.is_some() {
            if view == View::Queue {
                result
                    .queue
                    .push(item.ok_or_else(|| anyhow::anyhow!("review_stale"))?);
            } else {
                pending.push((key, row));
            }
        } else {
            result.links.add(row.replaces, false);
            if view == View::History {
                result.ordered.push((key, row.updated));
            }
        }
    }
    if !tracked.is_empty() {
        let revision = st.learning.snapshot().revision;
        st.with_vault(|_, v| project_listing_batch(v, &mut tracked, rules, revision))?;
        for item in tracked {
            let row = Row::new(&item, [0; 12]);
            let key = item["key"].as_str().unwrap().to_owned();
            if row.pending.is_some() {
                pending.push((key, row));
            } else {
                result.links.add(row.replaces, false);
                if view == View::History {
                    result.ordered.push((key, row.updated));
                }
            }
        }
    }
    // Queue candidates receive their final policy projection in enrich().
    for (_, row) in &pending {
        result.links.add(row.replaces, true);
    }
    let mut visible = HashSet::new();
    for (key, row) in pending {
        match result.links.covered(&key, row.count) {
            Some(true) if view == View::History => {
                result.covered.insert(key.clone());
                result.ordered.push((key, row.updated));
            }
            Some(_) => (),
            None => {
                visible.insert(row.pending.unwrap());
            }
        }
    }
    result.pending = visible.len();
    Ok(result)
}

// A two-second indicator poll needs ordering, totals and the first few rows.
// Cache only terminal sorting metadata, never questions, names or targets.
struct JobStamp {
    version: [u8; 12],
    order: Value,
}

fn job_row(
    bytes: &[u8],
    learning: bool,
    queue_wait: Option<learning::QueueWait>,
) -> anyhow::Result<Value> {
    let j: Value = serde_json::from_slice(bytes)?;
    let mut row = json!({
        "family": if learning { "learning" } else { "review" }, "id":j["id"],"kind":j["kind"],
        "name":j["name"],"question":j["question"],"state":j["state"],"created":j["created"],"updated":j["updated"],
        "started":j["started"],"progress":j["progress"],"last_call":j["last_call"],"source":j["source"],"model":j["model"],"scenario":j["scenario"],
        "total":j["total"].as_u64().or_else(||j["targets"].as_array().map(|x|x.len() as u64)),
        "completed":j.get("processed").unwrap_or(&j["completed"]),"extracted":j["extracted"],
        "active":j["active"],"failed":j["failed"],"manual":j["manual"],"retryable":j["retryable"],"error":j["error"],
        "automatic":j["automatic"],"applied":j["applied"]
    });
    if learning {
        learning_job_source(&mut row, queue_wait);
    }

    Ok(row)
}

pub(super) fn jobs(
    st: &Shared,
    queue_wait: Option<learning::QueueWait>,
) -> anyhow::Result<Vec<Value>> {
    let mut cache = st
        .review_cache
        .jobs
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (records, mut raw) = st.with_vault(|_, v| {
        let mut records = Vec::new();
        for kind in [
            "review-job-running",
            "review-job-queued",
            "review-job-failed",
            "review-job-succeeded",
            "review-job-cancelled",
            "learning-job-meta",
        ] {
            records.extend(
                v.app_record_versions(kind)?
                    .into_iter()
                    .map(|(id, nonce)| (id, nonce, kind == "learning-job-meta")),
            );
        }
        let missing: Vec<_> = records
            .iter()
            .filter(|(id, nonce, _)| cache.get(id).is_none_or(|stamp| stamp.version != *nonce))
            .map(|(id, _, _)| id.as_str())
            .collect();
        let data: HashMap<_, _> = v.app_records_by_id(&missing)?.into_iter().collect();
        Ok((records, data))
    })?;
    let mut rows = Vec::with_capacity(records.len());
    let mut next = HashMap::new();
    for (id, version, learning) in records {
        if let Some(hit) = cache.remove(&id).filter(|stamp| stamp.version == version) {
            rows.push(hit.order.clone());
            if next.len() < 4096 {
                next.insert(id, hit);
            }
            continue;
        }
        let Some(bytes) = raw.remove(&id) else {
            continue;
        };
        let row = job_row(&bytes, learning, queue_wait)?;
        if next.len() < 4096
            && matches!(
                row["state"].as_str(),
                Some("succeeded" | "completed" | "failed" | "cancelled" | "expired" | "evicted")
            )
        {
            let order = json!({"record":id,"id":row["id"],"family":row["family"],"state":row["state"],
                "created":row["created"],"updated":row["updated"]});
            next.insert(id, JobStamp { version, order });
        }
        rows.push(row);
    }
    *cache = next;
    Ok(rows)
}

pub(super) fn hydrate_jobs(
    st: &Shared,
    rows: &mut [Value],
    offset: usize,
    limit: usize,
    queue_wait: Option<learning::QueueWait>,
) -> anyhow::Result<()> {
    let visible: Vec<_> = rows
        .iter_mut()
        .enumerate()
        .filter(|(i, row)| {
            (*i < 4 || (*i >= offset && i - offset < limit)) && row["record"].is_string()
        })
        .map(|(_, row)| row)
        .collect();
    if visible.is_empty() {
        return Ok(());
    }
    let ids: Vec<_> = visible
        .iter()
        .filter_map(|row| row["record"].as_str())
        .collect();
    let records: HashMap<_, _> = st
        .with_vault(|_, v| Ok(v.app_records_by_id(&ids)?))?
        .into_iter()
        .collect();
    for row in visible {
        let bytes = records
            .get(row["record"].as_str().unwrap())
            .ok_or_else(|| anyhow::anyhow!("job_not_found"))?;
        *row = job_row(bytes, row["family"] == "learning", queue_wait)?;
    }
    Ok(())
}

#[cfg(test)]
mod occurrence_tests {
    use super::*;

    #[test]
    fn aggregate_returns_when_a_new_observation_has_no_proposal() {
        let detector = json!({"key":"detector:1","state":"open","journal_count":2});
        let first =
            json!({"key":"learning:first","state":"pending","detector_match":{"key":"detector:1"}});
        let mut second = first.clone();
        second["key"] = json!("learning:second");
        let all = Links::default().fold(vec![detector.clone(), first.clone(), second.clone()]);
        assert_eq!(all.rows, [first.clone(), second.clone()]);
        assert_eq!(all.originals, std::slice::from_ref(&detector));
        let mut partial = vec![detector, first, second];
        partial[0]["journal_count"] = json!(3);
        let mut partial = Links::default().fold(partial).rows;
        assert_eq!(partial.len(), 3);
        partial[0]["journal_count"] = json!(2);
        partial[2]["state"] = json!("rejected");
        assert_eq!(Links::default().fold(partial).rows.len(), 3);
    }
}
