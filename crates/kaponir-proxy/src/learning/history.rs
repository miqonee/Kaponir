//! Learning history and retention of sources and decisions.
use super::*;

pub(super) fn routes() -> Router<Shared> {
    Router::new().route("/api/v1/ui/learning", get(history))
}

#[derive(Deserialize)]
struct HistoryQuery {
    #[serde(default)]
    summary_only: bool,
}

async fn history(
    AxumState(st): AxumState<Shared>,
    h: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<HistoryQuery>,
) -> Result<Json<Value>, ApiError> {
    authorized(&st, &h, true)?;
    tokio::task::spawn_blocking(move || history_sync(st, q.summary_only))
        .await
        .map_err(|e| internal(e.into()))?
}

fn history_sync(st: Shared, summary_only: bool) -> Result<Json<Value>, ApiError> {
    let rules = crate::rule_policy::active_rules(&st).map_err(internal)?;
    let pending = crate::review::learning_pending(&st, &rules).map_err(internal)?;
    let (mut value, jobs, mut entries) = st
        .with_vault(|_, v| {
            let collecting = v.app_record_count("learning-job-collecting")?;
            let queued = v.app_record_count("learning-job-queued")? + collecting;
            let running = v.app_record_count("learning-job-running")?;
            let totals: Counters = private(v, "learning:counters")?;
            let value = json!({
                "summary": {
                    "queued": queued,
                    "collecting": collecting,
                    "running": running,
                    "queue_bytes": queue_bytes(v)?,
                    "queue_limit_bytes": MAX_QUEUE_BYTES,
                    "pending": pending,
                    "totals": totals,
                    "activity": queue_activity(v, now_ms())?,
                    "activity_since_ms": st.learning.activity_since_ms,
                },
                "settings_revision": st.learning.snapshot().revision,
            });
            if summary_only {
                return Ok((value, Vec::new(), Vec::new()));
            }
            Ok((
                value,
                v.app_records_recent("learning-job-meta", 100)?,
                learning_entries(v, 500, true)?,
            ))
        })
        .map_err(internal)?;
    if !summary_only {
        let mut jobs = jobs
            .into_iter()
            .map(|(_, b)| decode::<Value>(&b))
            .collect::<anyhow::Result<Vec<_>>>()
            .map_err(internal)?;
        jobs.sort_by_key(|j| std::cmp::Reverse(j["created"].as_u64().unwrap_or(0)));
        entries.sort_by_key(|e| std::cmp::Reverse(e.created));
        let mut projected = Vec::with_capacity(entries.len());
        for entry in entries {
            let mut item = serde_json::to_value(entry).map_err(|e| internal(e.into()))?;
            let fields = item.as_object_mut().expect("entry object");
            fields.remove("review_ingress");
            fields.remove("review_evidence");
            rules.project(&mut item);
            projected.push(item);
        }
        let (mut open, history): (Vec<_>, Vec<_>) =
            projected.into_iter().partition(|e| e["state"] == "pending");
        open.truncate(500);
        open.extend(history.into_iter().take(500));
        value["jobs"] = Value::Array(jobs);
        value["entries"] = Value::Array(open);
    }
    Ok(Json(value))
}
pub(super) fn cleanup(v: &SqliteVault, now: u64) -> anyhow::Result<()> {
    for meta in list::<Value>(v, "learning-job-meta", 20_000)? {
        let id = meta["id"].as_str().unwrap_or_default();
        let retained_since = if meta["question"].is_object() {
            &meta["updated"]
        } else {
            &meta["created"]
        };
        let age = now.saturating_sub(retained_since.as_u64().unwrap_or(0));
        if age > MONTH {
            forget_alias(v, id, meta["request_key"].as_str())?;
            if !meta["question"].is_null() {
                v.set_question_deadline(id, None)?;
            }
            v.delete_app_record(id)?;
            v.delete_app_record(&format!("meta:{id}"))?;
            v.delete_app_record(&format!("learning:index:{id}"))?;
        } else if age > WEEK
            && matches!(
                meta["state"].as_str(),
                Some("collecting" | "queued" | "running" | "failed")
            )
            && let Some(mut j) = record::<Job>(v, id)?
            && (!j.source.is_empty() || j.question.is_some())
        {
            j.state = "expired".into();
            j.clear_input();
            j.updated = now;
            store_job(v, &j)?;
            counter(v, |c| c.expired += 1)?;
        }
    }
    for e in learning_entries(v, 1000, false)? {
        if now.saturating_sub(e.created) > MONTH
            && !matches!(e.state, EntryState::Applying | EntryState::RollingBack)
        {
            v.delete_app_record(&e.id)?;
        }
    }
    for (id, bytes) in v.app_records("learning-cursor", 20_000)? {
        let c: Cursor = decode(&bytes)?;
        if now.saturating_sub(c.updated) > MONTH {
            v.delete_app_record(&id)?;
        }
    }
    for (id, bytes) in v.app_records("learning-text", 20_000)? {
        let item: Value = decode(&bytes)?;
        if now.saturating_sub(item["created"].as_u64().unwrap_or(0)) > MONTH {
            v.delete_app_record(&id)?;
        }
    }
    Ok(())
}
