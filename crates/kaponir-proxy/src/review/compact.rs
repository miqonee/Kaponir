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

fn merge(rows: &mut [Value], ids: &[usize], folder: Option<(String, usize)>) {
    if ids.len() < 2 {
        return;
    }
    let mut keys = Vec::new();
    let mut file_keys = BTreeMap::new();
    for &i in ids {
        let r = &mut rows[i];
        if folder.is_some() {
            file_keys
                .entry(r["value"].as_str().unwrap().to_owned())
                .or_insert_with(|| r["key"].clone());
        }
        if let Some(members) = r["occurrence_keys"].as_array() {
            keys.extend(members.iter().cloned());
        } else {
            keys.push(r["key"].clone());
        }
        if i != ids[0] {
            *r = Value::Null;
        }
    }
    let first = &mut rows[ids[0]];
    first["occurrence_keys"] = Value::Array(keys);
    if let Some((parent, files)) = folder {
        first["folder_group"] = json!({"parent":parent,"files":files,"targets":file_keys.into_values().collect::<Vec<_>>()});
        for key in [
            "account_directory",
            "proposal",
            "recommendation",
            "excerpt_id",
        ] {
            first.as_object_mut().unwrap().remove(key);
        }
    }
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

pub(super) fn group(mut rows: Vec<Value>, history: bool) -> Vec<Value> {
    let mut folders = HashMap::<_, Vec<usize>>::new();
    for (i, r) in rows.iter().enumerate() {
        if r["kind"] != "PATH" || !eligible(r) {
            continue;
        }
        let Some(parent) = r["value"].as_str().and_then(kaponir_core::mail::parent) else {
            continue;
        };
        let Some(source) = r["source"]
            .as_str()
            .or(r["session"].as_str())
            .or(r["job_id"].as_str())
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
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
        folders
            .entry((source.to_owned(), parent.to_owned(), decision(r)))
            .or_default()
            .push(i);
    }
    for ((_, parent, _), ids) in folders {
        let files = ids
            .iter()
            .filter_map(|&i| rows[i]["value"].as_str())
            .collect::<HashSet<_>>()
            .len();
        if files >= 3 {
            merge(&mut rows, &ids, Some((parent, files)));
        }
    }
    if history {
        let mut repeats = HashMap::<_, Vec<usize>>::new();
        for (i, r) in rows.iter().enumerate() {
            if !r.is_null()
                && eligible(r)
                && r["folder_group"].is_null()
                && let Some(value) = r["value"].as_str()
            {
                repeats
                    .entry((decision(r), value.to_owned()))
                    .or_default()
                    .push(i);
            }
        }
        for ids in repeats.values() {
            merge(&mut rows, ids, None);
        }
    }
    rows.retain(|r| !r.is_null());
    rows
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
