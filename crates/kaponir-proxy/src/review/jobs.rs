//! Submission, inspection and retry of model review jobs.
use super::*;

pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/v1/ui/jobs", get(jobs))
        .route("/api/v1/ui/review/jobs/{id}/retry", post(retry))
        .route("/api/v1/ui/review/jobs", post(submit))
        .route("/api/v1/ui/review/jobs/{id}", get(job))
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Target {
    pub(super) key: String,
    pub(super) fingerprint: String,
}
pub(super) fn store_queued_job(
    v: &kaponir_vault::SqliteVault,
    job: &Value,
    targets: &[Target],
) -> anyhow::Result<()> {
    let id = job["id"].as_str().unwrap();
    v.put_app_record(
        &format!("review-targets:{id}"),
        "review-targets",
        &serde_json::to_vec(targets)?,
    )?;
    v.put_app_record(
        &format!("review-job:{id}"),
        "review-job-queued",
        &serde_json::to_vec(job)?,
    )?;
    Ok(())
}

pub(super) fn model_id(target: &Target) -> String {
    blake3::hash(format!("{}\0{}", target.key, target.fingerprint).as_bytes()).to_hex()[..24]
        .to_owned()
}
#[derive(Default, Serialize, Deserialize)]
struct Submit {
    #[serde(flatten)]
    selection: Selection,
    #[serde(default = "auto_source")]
    model_source: String,
    // Retained only for idempotency signatures from older clients.
    scenario: Option<String>,
    request_id: Option<String>,
}
fn auto_source() -> String {
    "auto".into()
}

pub(super) fn full_job(st: &Shared, id: &str) -> anyhow::Result<Option<Value>> {
    let Some(mut job) = read(st, &format!("review-job:{id}"))? else {
        return Ok(None);
    };
    if job["targets"].is_null() {
        job["targets"] = read(st, &format!("review-targets:{id}"))?.unwrap_or_else(|| json!([]));
    }
    let mut results = serde_json::Map::new();
    st.with_vault(|_, v| {
        for (_, bytes) in v.app_records(&format!("review-results:{id}"), i64::MAX as usize)? {
            let packet: HashMap<String, Value> = serde_json::from_slice(&bytes)?;
            for (key, rec) in packet {
                if rec.is_object() {
                    results.insert(key.clone(), rec["state"].clone());
                    job["recommendations"][&key] = rec;
                } else {
                    results.insert(key, rec);
                }
            }
        }
        Ok(())
    })?;
    // Older jobs kept only the completed prefix and the latest individual recommendations.
    if results.is_empty() && job["total"].is_null() {
        for t in job["targets"].as_array().into_iter().flatten() {
            if let Some(key) = t["key"].as_str()
                && let Some(rec) = read(st, &format!("review-rec:{key}"))?
                && rec["job_id"] == id
            {
                results.insert(key.to_owned(), rec["state"].clone());
            }
        }
    }
    job["results"] = Value::Object(results);
    Ok(Some(job))
}

async fn submit(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<Submit>,
) -> ResultJson {
    authorized(&st, &headers, true)?;
    if st.control.is_none() {
        return Err(bad("read_only"));
    }
    let _settings = st.learning_changes.lock().await;
    let signature = blake3::hash(&serde_json::to_vec(&req).map_err(|e| internal(e.into()))?)
        .to_hex()
        .to_string();
    let id = match &req.request_id {
        Some(key) if (8..=128).contains(&key.len()) => {
            blake3::hash(key.as_bytes()).to_hex().to_string()
        }
        Some(_) => return Err(bad("invalid_request_id")),
        None => random_id().map_err(internal)?,
    };
    let record_id = format!("review-job:{id}");
    if let Some(job) = read(&st, &record_id).map_err(internal)? {
        if job["signature"] != signature {
            return Err(bad("request_id_conflict"));
        }
        return Ok(Json(job));
    }
    let source = learning::review_source(&st, &req.model_source)
        .map_err(|e| bad(&learning::safe_error(&e)))?;
    let selected = req
        .selection
        .resolve(&st, false)
        .map_err(|e| bad(&e.to_string()))?;
    let mut targets = Vec::new();
    let mut skipped = 0;
    let mut protected = 0;
    for item in selected {
        if item["protected"] == true || !matches!(item["state"].as_str(), Some("open" | "pending"))
        {
            if item["protected"] == true {
                protected += 1;
            }
            skipped += 1;
            continue;
        }
        targets.push(Target {
            key: item["key"].as_str().unwrap().into(),
            fingerprint: fingerprint(&item),
        });
    }
    if targets.is_empty() {
        return Err(bad(if protected > 0 {
            "protected_credential"
        } else if skipped > 0 {
            "entry_not_pending"
        } else {
            "empty_selection"
        }));
    }
    let job = json!({"id":id,"state":"queued","created":now_ms(),"updated":now_ms(),"revision":source["revision"],"source":source,
        "total":targets.len(),"skipped":skipped,"processed":0,"completed":0,"failed":0,"manual":0,"active":0,"signature":signature,"error":""});
    let started = st
        .with_vault(|_, v| {
            learning::transaction(v, || {
                if v.app_record(&record_id)?.is_some() {
                    return Ok(false);
                }
                store_queued_job(v, &job, &targets)?;
                Ok(true)
            })
        })
        .map_err(internal)?;
    if !started {
        let saved = read(&st, &record_id)
            .map_err(internal)?
            .ok_or_else(|| bad("job_not_found"))?;
        return if saved["signature"] == signature {
            Ok(Json(saved))
        } else {
            Err(bad("request_id_conflict"))
        };
    }
    let runner = st.clone();
    let queued = job.clone();
    let response_targets = serde_json::to_value(&targets).map_err(|e| internal(e.into()))?;
    tokio::spawn(async move {
        run(runner, queued, targets).await;
    });
    let mut response = job;
    response["targets"] = response_targets;
    Ok(Json(response))
}

async fn job(
    State(st): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> ResultJson {
    authorized(&st, &headers, true)?;
    let result = if query.contains_key("brief") {
        read(&st, &format!("review-job:{id}"))
    } else {
        full_job(&st, &id)
    };
    Ok(Json(
        result
            .map_err(internal)?
            .ok_or_else(|| bad("job_not_found"))?,
    ))
}
#[derive(Deserialize)]
struct Retry {
    request_id: Option<String>,
}
async fn retry(
    State(st): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<Retry>,
) -> ResultJson {
    authorized(&st, &headers, true)?;
    let job = full_job(&st, &id)
        .map_err(internal)?
        .ok_or_else(|| bad("job_not_found"))?;
    if job["state"] != "failed" {
        return Err(bad("invalid_action"));
    }
    if job["revision"] != st.learning.snapshot().revision {
        return Err(bad("configuration_changed"));
    }
    let keys = job["targets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|target| {
            let key = target["key"].as_str()?;
            (!matches!(
                job["results"][key].as_str(),
                Some("succeeded" | "needs_review" | "skipped")
            ))
            .then(|| key.to_owned())
        })
        .collect();
    submit(
        State(st),
        headers,
        Json(Submit {
            selection: Selection::by_keys(keys),
            model_source: job["source"]["role"].as_str().unwrap_or("auto").into(),
            scenario: job["source"]["scenario"].as_str().map(str::to_owned),
            request_id: req.request_id,
        }),
    )
    .await
}

pub(super) fn learning_job_source(job: &mut Value, queue_wait: Option<crate::learning::QueueWait>) {
    if job["state"] == "queued" {
        job["queue_wait"] = json!(queue_wait);
    }
    if job["question"].is_object() {
        job["event_id"] = job["question"]["event_id"].clone();
        job["session_id"] = job["question"]["session_id"].clone();
        return;
    }
    if job["kind"] == "session" {
        let name = job["name"].as_str().unwrap_or_default().to_owned();
        if let Some(id) = name.strip_prefix("session-") {
            job["session_id"] = json!(id);
        } else if let Some(id) = name
            .strip_prefix("request-")
            .and_then(|s| s.parse::<u64>().ok())
        {
            job["event_id"] = json!(id);
        }
    }
    // Retained turn jobs already encode the proxy event ID. Document names can
    // contain arbitrary numbers or separators and must never be parsed as turns.
    if job["kind"] == "turn"
        && let Some(event) = job["id"]
            .as_str()
            .and_then(|id| id.strip_prefix("learning:job:turn:"))
            .and_then(|id| id.parse::<u64>().ok())
    {
        let session = job["name"]
            .as_str()
            .and_then(|name| name.rsplit_once(" · "))
            .filter(|(_, id)| id.parse::<u64>().ok() == Some(event))
            .map(|(session, _)| session.to_owned())
            .or_else(|| {
                if matches!(job["harness"].as_str(), Some("126.2" | "126.3")) {
                    job["name"].as_str().map(str::to_owned)
                } else {
                    None
                }
            });
        job["event_id"] = json!(event);
        job["session_id"] = json!(session);
    }
}

async fn jobs(
    State(st): State<Shared>,
    headers: HeaderMap,
    Query(q): Query<Filters>,
) -> ResultJson {
    authorized(&st, &headers, true)?;
    let queue_wait = st.learning.queue_wait();
    if q.family.as_deref() == Some("learning")
        && let Some(id) = &q.id
    {
        let mut jobs = Vec::new();
        if let Some(mut meta) = read(&st, &format!("meta:{id}")).map_err(internal)?
            && meta["id"] == *id
        {
            meta["family"] = json!("learning");
            learning_job_source(&mut meta, queue_wait);
            jobs.push(meta);
        }
        return Ok(Json(json!({"jobs":jobs,"total":jobs.len()})));
    }
    let local = st.clone();
    let mut rows = tokio::task::spawn_blocking(move || index::jobs(&local, queue_wait))
        .await
        .map_err(|e| internal(e.into()))?
        .map_err(internal)?;
    let worker = match crate::worker::forward(&st, "/workspace/jobs", None).await {
        Ok(result) if result["jobs"].is_array() => Some(result),
        Err(err) if err.message() == "worker unavailable" => None,
        _ => crate::worker::forward(&st, "/status", None).await.ok(),
    };
    let activity = st.learning.activity.snapshot(
        worker
            .as_ref()
            .map(|w| &w["measurements"])
            .unwrap_or(&Value::Null),
    );
    if let Some(files) = worker.as_ref().and_then(|w| w["jobs"].as_array()) {
        for j in files {
            let download = j["kind"] == "download";
            rows.push(json!({
                "family": "file", "kind": j["kind"], "stage": j["stage"], "id": j["id"],
                "name": j["source"], "state": j["state"], "model": j["model"], "error": j["error"],
                "current_file":j["current_file"], "error_code":j["error_code"],
                "updated": (1000.0 * j["updated"].as_f64().unwrap_or_default()) as u64,
                "created": (1000.0 * j["created"].as_f64().unwrap_or_default()) as u64,
                "total": if download { &j["progress_total"] } else { &j["total"] },
                "completed": if download { &j["progress"] } else { &j["completed"] }
            }));
        }
    }
    if q.family.as_deref().is_none_or(|f| f == "ocr") {
        rows.extend(crate::image_protection::job_rows(&st));
    }
    rows.retain(|row| {
        q.family.as_ref().is_none_or(|f| row["family"] == *f)
            && q.id.as_ref().is_none_or(|id| row["id"] == *id)
    });
    let running = |s: &Value| {
        matches!(
            s["state"].as_str(),
            Some("running" | "processing" | "queued" | "collecting" | "scanning" | "downloading")
        )
    };
    rows.sort_by_key(|r| {
        let created = r["created"].as_u64().unwrap_or_default();
        // Active work first, then queued work oldest first, then recent history.
        let rank = if matches!(r["state"].as_str(), Some("queued" | "collecting")) {
            1
        } else if running(r) {
            0
        } else if r["state"] == "paused" {
            2
        } else {
            3
        };
        let order = if rank == 1 {
            created
        } else {
            u64::MAX - r["updated"].as_u64().unwrap_or(created)
        };
        (rank, order)
    });
    let offset = q.offset.unwrap_or_default();
    let limit = q.limit.unwrap_or(100).clamp(1, 250);
    index::hydrate_jobs(&st, &mut rows, offset, limit, queue_wait).map_err(internal)?;
    for row in &mut rows {
        if matches!(row["family"].as_str(), Some("learning" | "review"))
            && let Some(live) = row["id"].as_str().and_then(|id| activity.get(id))
        {
            row["inference_activity"] = live.clone();
        }
    }
    let active = rows.iter().filter(|r| running(r)).count();
    let collecting = rows.iter().filter(|r| r["state"] == "collecting").count();
    let queued = rows.iter().filter(|r| r["state"] == "queued").count() + collecting;
    let in_progress = active - queued;
    let preview: Vec<_> = if active == 0 {
        rows.iter().take(3).cloned().collect()
    } else {
        let visible = in_progress.min(if queued > 0 { 3 } else { 4 });
        rows.iter()
            .take(visible)
            .chain(rows.iter().skip(in_progress).take(queued.min(4 - visible)))
            .cloned()
            .collect()
    };
    let review_activity: Vec<_> = rows
        .iter()
        .take(active)
        .filter(|j| j["family"] == "review")
        .map(|j| json!([j["id"], j["state"], j["completed"]]))
        .collect();
    let total = rows.len();
    let rows: Vec<_> = rows.into_iter().skip(offset).take(limit).collect();
    Ok(Json(
        json!({"jobs":rows,"total":total,"active":active,"queued":queued,"collecting":collecting,"preview":preview,"model_activity":activity,"review_activity":review_activity,"api_active":st.api_slots.active(),"updated":now_ms(),"worker_online":worker.as_ref().and_then(|w|w["online"].as_bool())}),
    ))
}
