use super::*;
use kaponir_vault::SqliteVault;
use std::{sync::Arc, time::Duration};

pub(super) fn start(st: &Shared) {
    if st.control.is_none() {
        return;
    }
    let weak = Arc::downgrade(st);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let Some(st) = weak.upgrade() else {
                break;
            };
            if !*st.learning.automatic_review_signal.borrow() {
                continue;
            }
            let settings = st.learning.snapshot();
            if settings.analysis.provider == "local"
                && matches!(
                    st.learning.queue_wait(),
                    Some(
                        learning::QueueWait::WorkerOffline
                            | learning::QueueWait::WorkerPaused
                            | learning::QueueWait::DetectionModel
                    )
                )
            {
                continue;
            }
            if let Ok(Some((job, targets))) = next_job(&st).await {
                run(st, job, targets).await;
            }
        }
    });
}

pub(super) fn finding(v: &SqliteVault, key: &str) -> anyhow::Result<Option<Value>> {
    match key.split_once(':') {
        Some((origin, id)) => raw_finding(v, origin, id),
        None => Ok(None),
    }
}

fn targets(st: &Shared, keys: &[String], skip_reviewed: bool) -> anyhow::Result<Vec<Target>> {
    let rules = active_rules(st)?;
    st.with_vault(|_, v| {
        let mut targets = Vec::new();
        for key in keys {
            let Some(mut item) = finding(v, key)? else {
                continue;
            };
            rules.project(&mut item);
            if !needs_decision(&item) || !item["structure"].is_null() || item["protected"] == true {
                continue;
            }
            let fingerprint = fingerprint(&item);
            if skip_reviewed && let Some(bytes) = v.app_record(&format!("review-rec:{key}"))? {
                let rec: Value = serde_json::from_slice(&bytes)?;
                if rec["fingerprint"] == fingerprint
                    && rec["state"] != "failed"
                    && recommendation_revision(&rec) == Some(st.learning.snapshot().revision)
                {
                    continue;
                }
            }
            targets.push(Target {
                key: key.clone(),
                fingerprint,
            });
        }
        Ok(targets)
    })
}

pub(crate) async fn review_question(
    st: &Shared,
    id: &str,
    settings: &learning::Settings,
    keys: Vec<String>,
) -> anyhow::Result<()> {
    let _queue = st.review_queue.lock().await;
    let policy = st.learning.snapshot().analysis;
    if !policy.enabled || !policy.review_after_answer() {
        return Ok(());
    }
    let targets = {
        let _rules = st.rule_changes.lock().await;
        targets(st, &keys, true)?
    };
    if targets.is_empty() {
        return Ok(());
    }
    let source = learning::automatic_review_source(settings)?;
    let mut job = json!({
        "id": id, "revision": source["revision"], "source": source,
        "automatic": true, "total": targets.len(), "error": ""
    });
    run_packets(st, &mut job, &targets, false).await?;
    if let Some(error) = job["error"].as_str().filter(|e| !e.is_empty()) {
        anyhow::bail!(error.to_owned());
    }
    Ok(())
}

async fn next_job(st: &Shared) -> anyhow::Result<Option<(Value, Vec<Target>)>> {
    let _settings = st.learning_changes.lock().await;
    let settings = st.learning.snapshot();
    if !settings.analysis.enabled
        || !settings.analysis.auto_review
        || settings.analysis.provider == "none"
    {
        return Ok(None);
    }
    let keys = st.with_vault(|_, v| Ok(v.pending_finding_reviews(32)?))?;
    if keys.is_empty() {
        return Ok(None);
    }
    let source = learning::automatic_review_source(&settings)?;
    let _rules = st.rule_changes.lock().await;
    let targets = targets(st, &keys, false)?;
    st.with_vault(|_, v| {
        v.transaction(|| {
            let job = if targets.is_empty() {
                None
            } else {
                let job = json!({
                    "id":random_id()?,"state":"queued","created":now_ms(),"updated":now_ms(),
                    "revision":source["revision"],"source":source,"automatic":true,"applied":0,
                    "total":targets.len(),"skipped":keys.len() - targets.len(),"processed":0,
                    "completed":0,"failed":0,"manual":0,"active":0,"error":""
                });
                store_queued_job(v, &job, &targets)?;
                Some((job, targets))
            };
            v.dequeue_finding_reviews(&keys)?;
            Ok(job)
        })
    })
}

pub(crate) fn apply_session_mask(
    st: &Shared,
    entry: Value,
    score: f64,
    threshold: f64,
) -> anyhow::Result<bool> {
    let item = learning_item(entry);
    let key = item["key"].as_str().unwrap_or_default();
    let rec = json!({"state":"succeeded","action":"mask","s1_score":score,
        "kind":item["kind"],"scope":"personal","fingerprint":fingerprint(&item)});
    apply(st, key, &rec, threshold, true)
}

pub(super) fn apply(
    st: &Shared,
    key: &str,
    rec: &Value,
    threshold: f64,
    post_review: bool,
) -> anyhow::Result<bool> {
    let keep = post_review && rec["action"] == "keep";
    let score = if post_review {
        "s1_score"
    } else {
        "confidence"
    };
    if key.starts_with("learning:learning:entry:gliner:")
        || rec["state"] != "succeeded"
        || (!keep && rec["action"] != "mask")
        || rec["redacted_git_revision"] == true
        || !rec[score]
            .as_f64()
            .is_some_and(|score| (0.0..=1.0).contains(&score) && score > threshold)
    {
        return Ok(false);
    }
    let Some((origin, id)) = key.split_once(':') else {
        return Ok(false);
    };
    let Some(item) = action_item(st, origin, id)? else {
        return Ok(false);
    };
    if !needs_decision(&item)
        || (post_review && origin == "detector" && item["journal_count"] != 1)
        || (post_review && key.starts_with("detector:") && item["context_span"] != rec["s1_span"])
        || !item["structure"].is_null()
        || rec["fingerprint"] != fingerprint(&item)
        || item["protected"] == true
        || item["proposal"]["declined"] == true
        || !item["unmatched_rule"].is_null()
        || item["reason"] == "analysis_partial"
        || matches!(
            item["validation_reason"].as_str(),
            Some(
                "email_component"
                    | "numeric_type_corrected"
                    | "type_format_conflict"
                    | "type_rechecked"
            )
        )
        || item["extraction_confidence"]
            .as_f64()
            .is_some_and(|score| score <= threshold)
    {
        return Ok(false);
    }

    let kind = rec["kind"].as_str().unwrap_or_default();
    let value = item["value"].as_str().unwrap_or_default();
    let context = item["context"].as_str().unwrap_or_default();
    let span: Option<[usize; 2]> = serde_json::from_value(item["context_span"].clone())?;
    let candidate = if !keep && kind == "DOM" {
        let Some(host) = super::finding_domain(&item) else {
            return Ok(false);
        };
        host
    } else {
        value
    };
    if !keep && !learning::verified_mask_candidate(context, candidate, kind) {
        return Ok(false);
    }
    let matches_source = match span {
        Some([start, end]) => context.get(start..end) == Some(value),
        None => context.match_indices(value).take(2).count() == 1,
    };
    if !matches_source {
        return Ok(false);
    }
    let held = st.with_vault(|_, v| {
        Ok(learning::rejected_value(v, value)?
            || learning::manual_only(v, value)?
            || v.app_record(&format!("review-deferred:{key}"))?.is_some())
    })?;
    if held {
        return Ok(false);
    }

    if keep {
        // Do not call the ordinary Keep action. That writes a lasting exception.
        return st.with_vault(|_, v| {
            v.transaction(|| match origin {
                "detector" => {
                    let id = id.parse()?;
                    let Some(row) = v.journal_row(id)? else {
                        return Ok(false);
                    };
                    if row.status != "open"
                        || row.count != 1
                        || row.context_span != span
                        || rec["fingerprint"] != fingerprint(&detector_item(&row)?)
                    {
                        return Ok(false);
                    }
                    crate::decisions::set_status(v, id, "dismissed")?;
                    v.put_app_record(&format!("review-once:{id}"), "review-once", b"1")?;
                    Ok(true)
                }
                "learning" => learning::post_review::close_learning_once(v, id),
                _ => Ok(false),
            })
        });
    }
    let scope = serde_json::from_value(rec["scope"].clone())?;
    let Json(result) = apply_effect(st, &item, "mask", kind, scope, false, true)
        .map_err(|_| anyhow::anyhow!("automatic_rule_failed"))?;
    Ok(result["already_covered"] != true
        && matches!(result["state"].as_str(), Some("active" | "masked")))
}
