//! Presentation only. Never synthesize a prefix action from these rows.
use super::*;

fn decision(item: &Value) -> String {
    let d = &item["decision"];
    let rule = &item["document_rule"];
    let prop = &item["proposal"];
    json!([
        item["origin"],
        item["kind"],
        paths::scope(item),
        item["state"],
        item["reason"],
        // Each draft has a preallocated id. It only identifies an effective
        // rule after activation. A covered draft uses document_rule below.
        (item["state"] == "active").then_some(&item["rule_id"]),
        d["action"],
        d["kind"],
        d["scope"],
        d["rule_id"],
        rule["id"],
        rule["index"],
        rule["scope"],
        rule["action"],
        item["public_pack"],
        prop["action"],
        prop["kind"],
        prop["scope"],
        prop["declined"],
        item["structure"],
        item["deferred_at"].is_u64()
    ])
    .to_string()
}

fn eligible(r: &Value) -> bool {
    r["protected"] != true
        && r["unmatched_rule"].is_null()
        && r["path_suffix"] != true
        && r["repeat_review"] != "requires_review"
        && r["review_evidence"].is_null()
        && r["proposal_conflict"] != true
        && r["state"] != "conflict"
}

// Keep only equality keys in memory between page requests. The directory
// shown to the operator is read from the representative on the current page.
#[derive(Clone, Copy)]
struct Shape {
    repeat: blake3::Hash,
    folder: Option<blake3::Hash>,
}

fn shape(r: &Value) -> Option<Shape> {
    if !eligible(r) {
        return None;
    }
    let value = r["value"].as_str()?;
    let decision = decision(r);
    let repeat = blake3::hash(json!([decision, value]).to_string().as_bytes());
    let folder = (|| {
        if r["kind"] != "PATH" {
            return None;
        }
        let parent = kaponir_core::mail::parent(value)?;
        let source = r["source"]
            .as_str()
            .or(r["session"].as_str())
            .or(r["job_id"].as_str())
            .filter(|s| !s.is_empty())?;
        let source = if r["source_type"] == "document" {
            // Imported documents use document/<id>/<start>/<end>. The
            // offsets identify the finding, not the source document.
            let job = r["job_id"].as_str().unwrap_or(source);
            job.strip_prefix("document/")
                .and_then(|_| job.rsplitn(3, '/').nth(2))
                .unwrap_or(job)
        } else {
            source.split_once(" · ").map_or(source, |(s, _)| s)
        };
        Some(blake3::hash(
            json!([decision, source, parent]).to_string().as_bytes(),
        ))
    })();
    Some(Shape { repeat, folder })
}

fn plan(rows: &[(&str, Option<Shape>)], history: bool) -> SavedSelection {
    let mut groups = SavedSelection::default();
    let mut folders = HashMap::<_, Vec<usize>>::new();
    for (i, (_, shape)) in rows.iter().enumerate() {
        if let Some(folder) = shape.and_then(|s| s.folder) {
            folders.entry(folder).or_default().push(i);
        }
    }
    let mut folded = vec![false; rows.len()];
    for indexes in folders.into_values() {
        let mut files = HashSet::new();
        let targets: Vec<_> = indexes
            .iter()
            .copied()
            .filter(|&i| files.insert(rows[i].1.unwrap().repeat))
            .map(|i| rows[i].0.to_owned())
            .collect();
        if targets.len() < 3 {
            continue;
        }
        let key = rows[indexes[0]].0.to_owned();
        groups.path_targets.insert(key.clone(), targets);
        groups.occurrences.insert(
            key,
            indexes
                .into_iter()
                .map(|i| {
                    folded[i] = true;
                    rows[i].0.to_owned()
                })
                .collect(),
        );
    }
    let mut repeats = HashMap::new();
    for (i, &(key, shape)) in rows.iter().enumerate() {
        if folded[i] {
            if !groups.path_targets.contains_key(key) {
                continue;
            }
        } else if history && let Some(s) = shape {
            let first = *repeats.entry(s.repeat).or_insert(key);
            if first != key {
                groups
                    .occurrences
                    .entry(first.to_owned())
                    .or_insert_with(|| vec![first.to_owned()])
                    .push(key.to_owned());
                continue;
            }
        }
        groups.keys.push(key.to_owned());
    }
    groups
}

pub(super) fn decorate(item: &mut Value, plan: &SavedSelection) {
    let key = item["key"].as_str().unwrap();
    let Some(members) = plan.occurrences.get(key) else {
        return;
    };
    if let Some(targets) = plan.path_targets.get(key) {
        let parent = item["value"].as_str().and_then(kaponir_core::mail::parent);
        item["folder_group"] = json!({"parent":parent,"files":targets.len(),"targets":targets});
        for key in [
            "account_directory",
            "proposal",
            "recommendation",
            "excerpt_id",
        ] {
            item.as_object_mut().unwrap().remove(key);
        }
    }
    item["occurrence_keys"] = json!(members);
}

pub(super) fn group(mut rows: Vec<Value>, history: bool) -> Vec<Value> {
    let groups = plan(
        &rows
            .iter()
            .map(|r| (r["key"].as_str().unwrap(), shape(r)))
            .collect::<Vec<_>>(),
        history,
    );
    let mut visible = groups.keys.iter().peekable();
    rows.retain_mut(|r| {
        if visible.peek().is_none_or(|key| r["key"] != key.as_str()) {
            return false;
        }
        visible.next();
        decorate(r, &groups);
        true
    });
    rows
}

// A record can change without advancing the timestamp. Include the versions
// of its independently written decision, recommendation and decline too.
#[derive(Default, PartialEq, Eq)]
struct Stamp {
    nonce: [u8; 12],
    status: String,
    review: [Option<[u8; 12]>; 3],
    event: Option<u64>,
}

#[derive(Default)]
pub(super) struct History {
    rules: std::sync::Weak<ActiveRules>,
    revision: u64,
    rows: HashMap<String, (Stamp, Option<Shape>)>,
}

impl History {
    pub(super) fn selection(
        &mut self,
        st: &Shared,
        rules: &std::sync::Arc<ActiveRules>,
        ordered: &[(String, u64)],
    ) -> anyhow::Result<SavedSelection> {
        let revision = st.learning.snapshot().revision;
        let current = std::sync::Arc::downgrade(rules);
        if !self.rules.ptr_eq(&current) || self.revision != revision {
            self.rows.clear();
            self.rules = current;
            self.revision = revision;
        }
        let mut stamps = st.with_vault(|_, v| {
            let mut versions = HashMap::new();
            for (id, status, nonce) in v.journal_finding_versions()? {
                versions.insert(
                    format!("detector:{id}"),
                    Stamp {
                        nonce,
                        status,
                        ..Stamp::default()
                    },
                );
            }
            for state in learning::ENTRY_STATES {
                for (id, nonce) in v.app_record_versions(&format!("learning-entry-{state}"))? {
                    versions.insert(
                        format!("learning:{id}"),
                        Stamp {
                            nonce,
                            status: state.to_string(),
                            ..Stamp::default()
                        },
                    );
                }
            }
            for (i, (kind, prefix)) in [
                ("review-decision", "review-decision:"),
                ("review-recommendation", "review-rec:"),
                ("review-declined", "review-declined:"),
            ]
            .into_iter()
            .enumerate()
            {
                for (id, nonce) in v.app_record_versions(kind)? {
                    if let Some(stamp) = id
                        .strip_prefix(prefix)
                        .and_then(|key| versions.get_mut(key))
                    {
                        stamp.review[i] = Some(nonce);
                    }
                }
            }
            Ok(versions)
        })?;
        for event in st.traffic.summary_snapshot().events {
            for id in event.usage.review_ids {
                if let Some(stamp) = stamps.get_mut(&format!("detector:{id}")) {
                    stamp.event.get_or_insert(event.id);
                }
            }
        }
        self.rows
            .retain(|key, (stamp, _)| stamps.get(key) == Some(stamp));
        let changed: Vec<_> = ordered
            .iter()
            .filter(|(k, _)| !self.rows.contains_key(k))
            .cloned()
            .collect();
        let mut page = index::page(st, &changed)?;
        enrich(st, &mut page, true, rules)?;
        for ((key, _), item) in changed.into_iter().zip(page) {
            let version = stamps
                .remove(&key)
                .ok_or_else(|| anyhow::anyhow!("review_stale"))?;
            self.rows.insert(key, (version, shape(&item)));
        }
        let groups = plan(
            &ordered
                .iter()
                .map(|(key, _)| (key.as_str(), self.rows[key].1))
                .collect::<Vec<_>>(),
            true,
        );
        if self.rows.len() > index::MAX_ROWS {
            self.rows.clear();
        }
        Ok(groups)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn folders_keep_exact_members_and_separate_decisions() {
        let rows: Vec<_> = ["a", "a", "b", "c", "d", "e"]
            .iter()
            .enumerate()
            .map(|(i, name)| {
                json!({
                    "key":i.to_string(),"rule_id":format!("learn-{i}"),"kind":"PATH","state":if i==4 {"kept"}else{"masked"},
                    "source":"same-name.txt","source_type":"document",
                    "job_id":format!("document/{}/{i}/{}",if i==5 {"other"}else{"doc"},i+10),
                    "value":format!("/home/zoe/prj/{name}")
                })
            })
            .collect();
        assert_eq!(group(rows[..3].to_vec(), false).len(), 3);
        let pending: Vec<_> = rows
            .iter()
            .cloned()
            .map(|mut row| {
                row["state"] = json!("pending");
                row["origin"] = json!("learning");
                row["account_directory"] = json!("/home/zoe/");
                row
            })
            .collect();
        let pending = paths::group(group(pending, false));
        assert_eq!(pending.len(), 2);
        assert!(pending[0]["account_directory"].is_null());
        assert_eq!(pending[0]["folder_group"]["files"], 4);
        let grouped = group(rows, true);
        assert_eq!(grouped.len(), 3);
        assert_eq!(grouped[0]["folder_group"]["files"], 3);
        assert_eq!(paths::group(grouped.clone()), grouped);
        let saved = SavedSelection::from_items(&grouped);
        assert!(saved.prefixes.is_empty());
        assert_eq!(saved.path_targets["0"].len(), 3);
        assert!(saved.for_masking(grouped[..1].to_vec()).is_empty());
        assert_eq!(saved.expanded(&HashSet::new()).len(), 6);
    }
}
