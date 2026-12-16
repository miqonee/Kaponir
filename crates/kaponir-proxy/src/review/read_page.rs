//! Page recent history from existing nonsecret IDs and clocks. Decrypt only the
//! displayed decided detector records; nothing duplicates raw finding evidence.
use super::*;

pub(super) struct Page {
    pub pending: usize,
    pub total: usize,
    pub model_count: usize,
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
    let (pending, ordered, offset, mut page) = st.with_vault(|_, v| {
        let mut ordered: Vec<_> = v
            .decided_journal_clocks()?
            .into_iter()
            .map(|(id, t)| (format!("detector:{id}"), t.saturating_mul(1000) as u64))
            .collect();
        let mut pending = HashSet::new();
        let revision = st.learning.snapshot().revision;
        let mut classify = |item: Value| {
            if needs_decision(&item) {
                pending.insert(paths::pending_id(
                    item["kind"].as_str().unwrap_or_default(),
                    paths::scope(&item),
                    item["value"].as_str().unwrap_or_default(),
                ));
            } else {
                ordered.push((
                    item["key"].as_str().unwrap().to_owned(),
                    item["updated"].as_u64().unwrap_or(0),
                ));
            }
        };
        for row in v.journal(Some("open"), i64::MAX as usize)? {
            let mut item = detector_item(&row)?;
            rules.project(&mut item);
            classify(item);
        }
        // For legacy learning records the sort clock is encrypted with the record.
        let mut learning: Vec<_> = learning::review_entries(v, false)?
            .into_iter()
            .map(learning_item)
            .collect();
        project_listing_batch(v, &mut learning, &rules, revision)?;
        for item in learning {
            classify(item);
        }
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
        let offset = q.offset.unwrap_or(0).min(ordered.len());
        let keys = &ordered[offset..offset.saturating_add(limit).min(ordered.len())];
        let ids: Vec<i64> = keys
            .iter()
            .filter_map(|(key, _)| key.strip_prefix("detector:")?.parse().ok())
            .collect();
        let mut rows = HashMap::new();
        for row in v.journal_rows_by_id(&ids)? {
            rows.insert(format!("detector:{}", row.id), detector_item(&row)?);
        }
        let page: Vec<Value> = keys
            .iter()
            .map(|(key, _)| -> anyhow::Result<_> {
                if let Some(row) = rows.remove(key) {
                    return Ok(row);
                }
                if let Some(id) = key.strip_prefix("learning:")
                    && let Some(data) = v.app_record(id)?
                {
                    return Ok(learning_item(serde_json::to_value(
                        serde_json::from_slice::<learning::Entry>(&data)?,
                    )?));
                }
                anyhow::bail!("review_stale")
            })
            .collect::<anyhow::Result<_>>()?;
        Ok((pending.len(), ordered, offset, page))
    })?;
    let total = ordered.len();
    let snapshot = pin(st, q, total, limit, || SavedSelection {
        keys: ordered.into_iter().map(|(key, _)| key).collect(),
        ..Default::default()
    })?;
    enrich(st, &mut page, true, &rules)?;
    Ok(Page {
        pending,
        total,
        model_count: total,
        snapshot,
        offset,
        page,
    })
}
