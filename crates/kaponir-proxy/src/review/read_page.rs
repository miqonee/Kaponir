//! Page recent history from existing nonsecret IDs and clocks. Decrypt only the
//! displayed decided detector records; nothing duplicates raw finding evidence.
use super::*;

pub(super) struct Page {
    pub pending: usize,
    pub total: usize,
    pub model_count: usize,
    pub record_count: usize,
    pub snapshot: Option<String>,
    pub offset: usize,
    pub page: Vec<Value>,
}
pub(super) fn pin(
    st: &Shared,
    q: &Filters,
    total: usize,
    limit: usize,
    members: impl FnOnce() -> SavedSelection,
) -> anyhow::Result<Option<String>> {
    if q.stable != Some(true) || q.snapshot.is_some() || total <= limit {
        return Ok(q.snapshot.clone());
    }
    let saved = members();
    let id = blake3::hash(&serde_json::to_vec(&saved)?)
        .to_hex()
        .to_string();
    write(
        st,
        &format!("selection:{id}"),
        "review-selection",
        &selection_record(&saved),
    )?;
    Ok(Some(id))
}
pub(super) fn recent_history(q: &Filters) -> bool {
    let empty = |v: &Option<String>| v.as_deref().unwrap_or_default().is_empty();
    q.status.as_deref() == Some("history")
        && matches!(q.sort.as_deref(), None | Some("" | "recent"))
        && matches!(q.source.as_deref(), None | Some("all"))
        && empty(&q.q)
        && empty(&q.kind)
        && empty(&q.action)
        && q.keys.is_none()
        && q.job_id.is_none()
        && q.learning_job.is_none()
        && q.rule_id.is_none()
}
pub(super) fn history(st: &Shared, q: &Filters, limit: usize) -> anyhow::Result<Page> {
    let rules = active_rules(st)?;
    let saved = q
        .snapshot
        .as_deref()
        .map(|id| saved_selection(st, id))
        .transpose()?;
    let index::Catalog {
        pending,
        mut ordered,
        covered,
        ..
    } = index::catalog(st, &rules, index::View::History)?;
    let hydrate = |page: &mut [Value]| -> anyhow::Result<()> {
        enrich(st, page, true, &rules)?;
        for row in page {
            if row["key"].as_str().is_some_and(|k| covered.contains(k)) {
                row["state"] = json!("covered");
            }
        }
        Ok(())
    };
    if let Some(saved) = &saved {
        let order: HashMap<_, _> = saved
            .expanded(&HashSet::new())
            .into_iter()
            .enumerate()
            .map(|(i, k)| (k, i))
            .collect();
        ordered.retain(|(key, _)| order.contains_key(key));
        ordered.sort_by_key(|(key, _)| order[key]);
    } else {
        ordered.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
    }
    if q.compact == Some(true) {
        let layout = st
            .review_cache
            .history
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .selection(st, &rules, &ordered)?;
        let total = layout.keys.len();
        let record_count = ordered.len();
        let model_count = total
            + layout
                .path_targets
                .values()
                .map(|keys| keys.len() - 1)
                .sum::<usize>();
        let offset = q.offset.unwrap_or(0).min(total);
        let keys = layout.keys[offset..offset.saturating_add(limit).min(total)]
            .iter()
            .map(|key| (key.clone(), 0))
            .collect::<Vec<_>>();
        let mut page = index::page(st, &keys)?;
        hydrate(&mut page)?;
        for row in &mut page {
            compact::decorate(row, &layout);
        }
        let snapshot = pin(st, q, total, limit, || layout)?;
        return Ok(Page {
            pending,
            total,
            model_count,
            record_count,
            snapshot,
            offset,
            page,
        });
    }
    let offset = q.offset.unwrap_or(0).min(ordered.len());
    let keys = &ordered[offset..offset.saturating_add(limit).min(ordered.len())];
    let mut page = index::page(st, keys)?;
    let total = ordered.len();
    let snapshot = pin(st, q, total, limit, || SavedSelection {
        keys: ordered.into_iter().map(|(key, _)| key).collect(),
        ..Default::default()
    })?;
    hydrate(&mut page)?;
    Ok(Page {
        pending,
        total,
        model_count: total,
        record_count: total,
        snapshot,
        offset,
        page,
    })
}
