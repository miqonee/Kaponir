//! Prepare bounded requests and validate model decisions before storing proposals.
use super::*;

fn schema(ids: &[String]) -> Value {
    let count = ids.len();
    json!({"type":"object","properties":{"decisions":{"type":"array","minItems":count,"maxItems":count,"items":{"type":"object","properties":{
        "id":{"type":"string","enum":ids},"action":{"type":"string","enum":["mask","keep","review"]},"kind":{"type":"string","enum":supported_kinds().collect::<Vec<_>>()},
        "scope":{"type":"string","enum":["personal","team","global"]},"confidence":{"type":"number","minimum":0,"maximum":1},"reason":{"type":"string","minLength":1,"maxLength":400}},
        "required":["id","action","kind","scope","confidence","reason"],"additionalProperties":false}}},"required":["decisions"],"additionalProperties":false})
}

fn validate_decision(decision: &Value, value: &str, research: bool) -> Result<(), &'static str> {
    let kind = decision["kind"].as_str().unwrap_or_default();
    if !supported_kinds().any(|known| known == kind) {
        return Err("review_unknown_kind");
    }
    if !matches!(
        decision["action"].as_str(),
        Some("mask" | "keep" | "review")
    ) {
        return Err("review_invalid_action");
    }
    if !(research && decision["confidence"].is_null()
        || decision["confidence"]
            .as_f64()
            .is_some_and(|p| p.is_finite() && (0.0..=1.0).contains(&p)))
    {
        return Err("review_invalid_confidence");
    }
    if !decision["scope"]
        .as_str()
        .is_some_and(|s| s.parse::<Scope>().is_ok())
    {
        return Err("review_invalid_scope");
    }
    if !decision["reason"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty() && s.len() <= 1600)
    {
        return Err("review_invalid_reason");
    }
    if decision["action"] != "review" && kaponir_core::kinds::type_conflict(kind, value) {
        return Err("type_format_conflict");
    }
    Ok(())
}

pub(super) async fn run(st: Shared, submitted: Value, targets: Vec<Target>) {
    let _queue = st.review_queue.lock().await;
    let id = submitted["id"].as_str().unwrap();
    let automatic = submitted["automatic"] == true;
    loop {
        let mut changed = st.learning.revision_signal.subscribe();
        let Ok(Some(mut job)) = read(&st, &format!("review-job:{id}")) else {
            return;
        };
        if job["state"] != "queued" {
            return;
        }
        let revision = *changed.borrow_and_update();
        if job["revision"] != revision {
            let _guard = st.rule_changes.lock().await;
            if let Ok(Some(mut current)) = read(&st, &format!("review-job:{id}"))
                && current["state"] == "queued"
                && current["revision"] != *st.learning.revision_signal.borrow()
            {
                current["state"] = json!("failed");
                current["active"] = json!(0);
                current["error"] = json!("configuration_changed");
                current["updated"] = json!(now_ms());
                let _ = write(
                    &st,
                    &format!("review-job:{id}"),
                    "review-job-failed",
                    &current,
                );
                return;
            }
            continue;
        }
        let processed = job["processed"].as_u64().unwrap_or(0);
        // A partially processed job retains the scenario used for its saved packets.
        if processed == 0 && !automatic && job["source"]["provider"] == "api" {
            job["source"]["scenario"] = json!(learning::Scenario::D);
        }
        let remaining;
        let work = if processed > 0
            || job["total"]
                .as_u64()
                .is_some_and(|n| n < targets.len() as u64)
        {
            let Ok(Some(saved)) = full_job(&st, id) else {
                return;
            };
            remaining = targets
                .iter()
                .filter(|t| saved["results"][&t.key].is_null())
                .cloned()
                .collect::<Vec<_>>();
            remaining.as_slice()
        } else {
            targets.as_slice()
        };
        job["started"] = json!(now_ms());
        job["state"] = json!("running");
        let mut enabled = st.learning.automatic_review_signal.subscribe();
        let paused = automatic && !*enabled.borrow_and_update();
        let execution = if paused {
            Err(anyhow::anyhow!("automatic_review_stopped"))
        } else {
            tokio::select! {
                biased;
                _ = changed.changed() => continue,
                _ = enabled.changed(), if automatic => {
                    if let Ok(Some(saved)) = read(&st, &format!("review-job:{id}")) {
                        job = saved;
                    }
                    Err(anyhow::anyhow!("automatic_review_stopped"))
                },
                (result, last) = st.learning.activity.track(id, run_packets(&st, &mut job, work, true)) => {
                    job["last_call"] = json!(last);
                    result
                }
            }
        };
        let _guard = st.rule_changes.lock().await;
        if *st.learning.revision_signal.borrow() != revision {
            continue;
        }
        if let Err(e) = execution {
            job["error"] = json!(learning::safe_error(&e));
        }
        if job["error"] == "" && job["failed"].as_u64().unwrap_or(0) > 0 {
            job["error"] = json!("review_partial_failure");
        }
        job["state"] = json!(if job["error"] == "" {
            "succeeded"
        } else {
            "failed"
        });
        job["active"] = json!(0);
        job["updated"] = json!(now_ms());
        let _ = write(
            &st,
            &format!("review-job:{id}"),
            &format!("review-job-{}", job["state"].as_str().unwrap()),
            &job,
        );
        return;
    }
}

pub(super) async fn run_packets(
    st: &Shared,
    job: &mut Value,
    targets: &[Target],
    standalone: bool,
) -> anyhow::Result<()> {
    let settings = st.learning.snapshot();
    let inference = if job["source"]["role"] == "analysis" {
        &settings.analysis.inference
    } else {
        &settings.categorization.inference
    };
    let slots = settings.analysis.parallelism.max(1);
    let is_automatic = job["automatic"] == true;
    let post_review = settings.analysis.enabled
        && settings.analysis.auto_apply
        && settings.analysis.post_review.is_some()
        && matches!(job["source"]["provider"].as_str(), Some("api" | "local"));
    let map: HashMap<String, Value> = if is_automatic {
        let rules = active_rules(st)?;
        st.with_vault(|_, v| {
            let mut selected = HashMap::new();
            for target in targets {
                if let Some(mut item) = automatic::finding(v, &target.key)? {
                    rules.project(&mut item);
                    if needs_decision(&item)
                        && item["structure"].is_null()
                        && item["protected"] != true
                    {
                        selected.insert(target.key.clone(), item);
                    }
                }
            }
            Ok(selected)
        })?
    } else {
        items_by_keys(st, targets.iter().map(|target| target.key.as_str()))?
    };
    // A literal rule would also affect the other occurrence. The two
    // decisions can diverge even when they are sent in different packets.
    let mut repeated = HashSet::new();
    if post_review {
        let mut seen = HashSet::new();
        for row in map.values() {
            if let Some(value) = row["value"].as_str()
                && !seen.insert(value)
            {
                repeated.insert(value);
            }
        }
    }
    let source = job["source"].clone();
    let id = job["id"].as_str().unwrap().to_owned();
    let batches = review_batches(targets, &map, inference, &source);
    let mut scheduled = slots.min(batches.len());
    let mut active: usize = batches[..scheduled].iter().map(|b| b.len()).sum();
    let mut packets = stream::iter(0..batches.len())
        .map(|index| {
            let batch = batches[index];
            let source = &source;
            let map = &map;
            let id = &id;
            async move {
                let start = std::time::Instant::now();
                let mut effective = source.clone();
                let recheck = needs_type_check(source, map.get(&batch[0].key));
                if recheck {
                    effective["scenario"] = json!("standard");
                }
                let mut result = infer_bounded(st, &effective, id, batch).await;
                if recheck {
                    for (_, row) in &mut result.records {
                        row["type_recheck"] = json!(true);
                    }
                }
                (index, batch, result, start.elapsed().as_secs_f64())
            }
        })
        .buffer_unordered(slots);
    let save = |job: &Value| {
        st.with_vault(|_, v| {
            anyhow::ensure!(
                job["revision"] == *st.learning.revision_signal.borrow(),
                "configuration_changed"
            );
            Ok(v.put_app_record(
                &format!("review-job:{id}"),
                "review-job-running",
                &serde_json::to_vec(job)?,
            )?)
        })
    };
    job["slots"] = json!(slots);
    job["active"] = json!(active);
    if standalone {
        save(job)?;
    }
    let mut first_error = None;
    while let Some((index, batch, result, seconds)) = packets.next().await {
        job["last_packet_seconds"] = json!(seconds);
        let PacketResult {
            records,
            identified,
            skipped,
        } = result;
        let skipped_count = skipped.len() as u64;
        let skipped_value = json!("skipped");
        let mut outcomes: HashMap<_, _> = skipped
            .iter()
            .map(|key| (key.as_str(), &skipped_value))
            .collect();
        for (key, rec) in &records {
            if rec["state"] == "failed" {
                first_error.get_or_insert_with(|| {
                    rec["error"].as_str().unwrap_or("review_failed").to_owned()
                });
                job["failed"] = json!(job["failed"].as_u64().unwrap_or(0) + 1);
            } else if rec["state"] == "needs_review" {
                job["manual"] = json!(job["manual"].as_u64().unwrap_or(0) + 1);
            }
            outcomes.insert(key.as_str(), rec);
        }
        let completed =
            job["processed"].as_u64().unwrap_or(0) + (batch.len() as u64 - skipped_count);
        job["processed"] = json!(completed);
        if skipped_count > 0 {
            job["skipped"] = json!(job["skipped"].as_u64().unwrap_or(0) + skipped_count);
            job["total"] = json!(
                job["total"]
                    .as_u64()
                    .unwrap_or(0)
                    .saturating_sub(skipped_count)
            );
        }
        job["completed"] = json!(job["completed"].as_u64().unwrap_or(0) + identified as u64);
        active -= batch.len();
        if let Some(next) = batches.get(scheduled) {
            scheduled += 1;
            active += next.len();
        }
        job["active"] = json!(active);
        job["updated"] = json!(now_ms());
        if is_automatic || post_review {
            // Rules may have changed while inference was in flight.
            st.ensure_current_rules().await?;
            st.ensure_current_observations().await?;
        }
        let _guard = st.rule_changes.lock().await;
        anyhow::ensure!(
            job["revision"] == *st.learning.revision_signal.borrow(),
            "configuration_changed"
        );
        if is_automatic || post_review {
            let policy = st.learning.snapshot().analysis;
            anyhow::ensure!(
                !is_automatic
                    || policy.enabled
                        && policy.auto_review
                        && (standalone || policy.review_after_answer()),
                "automatic_review_stopped"
            );
            if policy.auto_apply {
                let mut applied = job["applied"].as_u64().unwrap_or(0);
                for (key, rec) in &records {
                    if rec["action"] == "mask"
                        && map
                            .get(key)
                            .and_then(|row| row["value"].as_str())
                            .is_some_and(|value| repeated.contains(value))
                    {
                        continue;
                    }
                    match automatic::apply(st, key, rec, policy.threshold, post_review) {
                        Ok(true) => applied += 1,
                        Ok(false) => {}
                        Err(_) => {
                            first_error.get_or_insert_with(|| "automatic_rule_failed".into());
                        }
                    }
                }
                job["applied"] = json!(applied);
            }
        }
        st.with_vault(|_, v| {
            v.transaction(|| {
                anyhow::ensure!(
                    job["revision"] == *st.learning.revision_signal.borrow(),
                    "configuration_changed"
                );
                for (key, rec) in &records {
                    v.put_app_record(
                        &format!("review-rec:{key}"),
                        "review-recommendation",
                        &serde_json::to_vec(rec)?,
                    )?;
                }
                if standalone {
                    v.put_app_record(
                        &format!("packet:{id}:{}:{index}", settings.revision),
                        &format!("review-results:{id}"),
                        &serde_json::to_vec(&outcomes)?,
                    )?;
                    v.put_app_record(
                        &format!("review-job:{id}"),
                        "review-job-running",
                        &serde_json::to_vec(&job)?,
                    )?;
                }
                Ok(())
            })
        })?;
    }
    if let Some(error) = first_error {
        job["error"] = json!(if job["failed"] == job["processed"] {
            error
        } else {
            "review_partial_failure".into()
        });
    }
    Ok(())
}

// Scenario D supplies only a privacy verdict. An incompatible inherited label
// requires a fresh type and scope from the same model before proposing a rule.
pub(super) fn needs_type_check(source: &Value, item: Option<&Value>) -> bool {
    source["scenario"] == "D"
        && item.is_some_and(|row| {
            let kind = row["kind"].as_str().unwrap_or_default();
            !supported_kinds().any(|known| known == kind)
                || source["provider"] == "api"
                    && (row["reason"] == "type_format_conflict"
                        || row["recommendation"]["reason"] == "type_format_conflict")
                || kaponir_core::kinds::type_conflict(
                    kind,
                    row["value"].as_str().unwrap_or_default(),
                )
        })
}

fn retry_individually(item: Option<&Value>) -> bool {
    item.is_some_and(|row| {
        let rec = &row["recommendation"];
        rec["state"] == "failed"
            && matches!(
                rec["error"].as_str(),
                Some(
                    "invalid_classification_response"
                        | "invalid_model_json"
                        | "model_response_truncated"
                        | "protected_credential"
                )
            )
    })
}

fn review_batches<'a>(
    targets: &'a [Target],
    items: &HashMap<String, Value>,
    inference: &learning::InferenceSettings,
    source: &Value,
) -> Vec<&'a [Target]> {
    let mut batches = Vec::new();
    let budget = inference
        .context_tokens
        .saturating_sub(inference.max_output_tokens + inference.reserve_tokens);
    let mut start = 0;
    while start < targets.len() {
        let mut end = start;
        let first = items.get(&targets[start].key);
        let recheck = needs_type_check(source, first);
        let limit = if retry_individually(first) {
            1
        } else {
            inference.batch_size.max(1)
        };
        // Reserve room for the instructions/schema and conservatively budget UTF-8 input bytes.
        let mut used = 1024;
        while end < targets.len() && end - start < limit {
            let item = items.get(&targets[end].key);
            let weight = item.map_or(0, |v| {
                v["value"].as_str().unwrap_or("").len() + v["context"].as_str().unwrap_or("").len()
            }) + 160;
            if end > start
                && (needs_type_check(source, item) != recheck
                    || retry_individually(item)
                    || source["provider"] != "local" && used + weight > budget)
            {
                break;
            }
            used += weight;
            end += 1;
        }
        batches.push(&targets[start..end]);
        start = end;
    }
    batches
}
#[derive(Default)]
struct PacketResult {
    records: Vec<(String, Value)>,
    identified: usize,
    skipped: Vec<String>,
}
async fn infer_bounded(st: &Shared, source: &Value, id: &str, batch: &[Target]) -> PacketResult {
    let mut pending = vec![batch.iter().collect::<Vec<_>>()];
    let mut result = PacketResult::default();
    while let Some(mut part) = pending.pop() {
        // Check policy only after the actual shared slot is acquired. The prepared
        // packet can then use the usual transport without queueing for a second slot.
        let turn = learning::AnalysisTurn::for_review(st, source).await;
        let prepared = {
            let _rules = st.rule_changes.lock().await;
            active_rules(st).and_then(|rules| {
                let (current, skipped) = st.with_vault(|_, v| {
                    let mut current = HashMap::new();
                    let mut skipped = Vec::new();
                    for &target in &part {
                        if let Some(mut row) = automatic::finding(v, &target.key)? {
                            rules.project(&mut row);
                            if needs_decision(&row)
                                && row["structure"].is_null()
                                && row["protected"] != true
                            {
                                current.insert(target.key.as_str(), row);
                                continue;
                            }
                        }
                        skipped.push(target.key.clone());
                    }
                    Ok((current, skipped))
                })?;
                part.retain(|target| current.contains_key(target.key.as_str()));
                result.skipped.extend(skipped);
                review_input(st, current, &part)
            })
        };
        // By construction the rule edit lock has been released before network I/O.
        if part.is_empty() {
            continue;
        }
        let reply = match prepared {
            Ok(packet) => infer_packet(st, source, id, &part, packet, turn).await,
            Err(e) => Err(e),
        };
        match reply {
            Ok(rows) => {
                result.identified += rows.len();
                result.records.extend(rows);
            }
            Err(e) => {
                let code = learning::safe_error(&e);
                let preflight = matches!(
                    code.as_str(),
                    "protected_credential" | "review_stale" | "entry_not_found"
                );
                let too_large = matches!(
                    code.as_str(),
                    "model_context_budget_exceeded" | "model_response_truncated"
                );
                if part.len() > 1 && (preflight || source["provider"] != "local" && too_large) {
                    let right = part.split_off(part.len() / 2);
                    pending.extend([right, part]);
                    continue;
                }
                for target in part {
                    let mut rec = json!({"fingerprint":target.fingerprint, "job_id":id, "revision":source["revision"],
                        "model":source["model"],"created":now_ms()});
                    if code == "protected_credential" {
                        rec["state"] = json!("needs_review");
                        rec["reason"] = json!(code);
                    } else {
                        rec["state"] = json!("failed");
                        if code == "review_response_ids" {
                            rec["detail"] = json!(code);
                            rec["error"] = json!("invalid_classification_response");
                        } else {
                            rec["error"] = json!(code);
                        }
                    }
                    result.records.push((target.key.clone(), rec));
                }
            }
        }
    }
    result
}
// A truncated file URL can look like a password in isolation. Review only its
// structure when the exact occurrence is grounded, and keep the digest local.
pub(super) fn git_revision_in_url<'a>(
    value: &'a str,
    context: &str,
    span: Option<[usize; 2]>,
) -> Option<&'a str> {
    let (extension, digest) = value.split_once("?ref=")?;
    if extension.is_empty()
        || extension.len() > 8
        || !extension.bytes().all(|b| b.is_ascii_alphabetic())
        || !matches!(digest.len(), 40 | 64)
        || !digest.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    let (start, end) = if let Some([start, end]) = span {
        (context.get(start..end) == Some(value)).then_some((start, end))?
    } else {
        let mut matches = context.match_indices(value);
        let (start, _) = matches.next()?;
        matches
            .next()
            .is_none()
            .then_some((start, start + value.len()))?
    };
    if context[end..].starts_with(|ch: char| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-') {
        return None;
    }
    let url = context[..end]
        .rsplit(|ch: char| ch.is_whitespace() || matches!(ch, '"' | '\'' | '<' | '>' | '(' | '['))
        .next()?;
    let url = reqwest::Url::parse(url).ok()?;
    let file = url.path_segments()?.next_back()?;
    (matches!(url.scheme(), "http" | "https")
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && context[..start].ends_with('.')
        && file
            .rsplit_once('.')
            .is_some_and(|(name, ext)| !name.is_empty() && ext == extension)
        && url.query()?.strip_prefix("ref=") == Some(digest))
    .then_some(digest)
}

struct PreparedReview<'a> {
    current: HashMap<&'a str, Value>,
    input: Vec<Value>,
    redacted_revisions: HashSet<String>,
}
fn review_input<'a>(
    st: &Shared,
    current: HashMap<&'a str, Value>,
    batch: &[&Target],
) -> anyhow::Result<PreparedReview<'a>> {
    let mut input = Vec::new();
    let mut redacted_revisions = HashSet::new();
    for target in batch {
        let item = current
            .get(target.key.as_str())
            .ok_or_else(|| anyhow::anyhow!("entry_not_found"))?;
        anyhow::ensure!(fingerprint(item) == target.fingerprint, "review_stale");
        anyhow::ensure!(item["protected"] != true, "protected_credential");
        let value = item["value"].as_str().unwrap_or_default();
        let protected = st
            .engine()
            .analyze(&kaponir_core::Input::text(value))
            .iter()
            .any(|c| c.hard && c.category == kaponir_core::Category::Credential);
        let quote = item["context"].as_str().unwrap_or_default();
        let mut context = redacted_context(st, quote, value);
        let id = model_id(target);
        let shown = if protected {
            let digest = git_revision_in_url(
                value,
                quote,
                serde_json::from_value(item["context_span"].clone()).ok(),
            )
            .ok_or_else(|| anyhow::anyhow!("protected_credential"))?;
            redacted_revisions.insert(id.clone());
            context = context.replace(digest, "[GIT_REVISION]");
            value.replace(digest, "[GIT_REVISION]")
        } else {
            value.to_owned()
        };
        let mut packet = json!({"id":id,"value":shown,"kind":item["kind"],"context":context});
        if item["origin"] == "learning" && context == quote {
            packet["verified_at"] = item["context_span"][0].clone();
        }
        input.push(packet);
    }
    Ok(PreparedReview {
        current,
        input,
        redacted_revisions,
    })
}
async fn infer_packet(
    st: &Shared,
    source: &Value,
    job_id: &str,
    batch: &[&Target],
    packet: PreparedReview<'_>,
    turn: Option<learning::AnalysisTurn<'_>>,
) -> anyhow::Result<Vec<(String, Value)>> {
    let PreparedReview {
        current,
        input,
        redacted_revisions,
    } = packet;
    let reply = learning::review_infer(
        st,
        source,
        json!(input),
        schema(&batch.iter().map(|t| model_id(t)).collect::<Vec<_>>()),
        turn,
    )
    .await?;
    anyhow::ensure!(
        source["revision"].as_u64() == Some(st.learning.snapshot().revision),
        "configuration_changed"
    );
    let decisions = reply["decisions"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("invalid_classification_response"))?;
    anyhow::ensure!(decisions.len() == batch.len(), "review_response_ids");
    // Uncertain identity invalidates the packet. Once every ID is unique and
    // expected, a row's type/shape error must not discard its neighbors.
    for target in batch {
        let id = model_id(target);
        anyhow::ensure!(
            decisions.iter().filter(|d| d["id"] == id).count() == 1,
            "review_response_ids"
        );
    }
    let mut validated = Vec::new();
    for target in batch {
        let id = model_id(target);
        let d = decisions.iter().find(|d| d["id"] == id).unwrap();
        let item = &current[target.key.as_str()];
        let mut rec = match validate_decision(
            d,
            item["value"].as_str().unwrap_or_default(),
            source["scenario"].as_str().is_some_and(|s| s != "standard"),
        ) {
            Ok(()) => {
                let mut rec = d.clone();
                rec["state"] = json!(if d["action"] == "review" {
                    "needs_review"
                } else {
                    "succeeded"
                });
                rec
            }
            Err("type_format_conflict") => {
                json!({"state":"needs_review","reason":"type_format_conflict"})
            }
            // Retain only a diagnostic for malformed responses; the user can retry the finding separately.
            Err(detail) => {
                json!({"state":"failed","error":"invalid_classification_response","detail":detail})
            }
        };
        // A senior model cannot supply its own second-stage receipt.
        if let Some(fields) = rec.as_object_mut() {
            fields.remove("s1_score");
            fields.remove("s1_span");
        }
        if redacted_revisions.contains(&id) {
            rec["redacted_git_revision"] = json!(true);
        }
        rec["job_id"] = json!(job_id);
        rec["revision"] = source["revision"].clone();
        rec["fingerprint"] = json!(target.fingerprint);
        rec["model"] = source["model"].clone();
        rec["created"] = json!(now_ms());
        validated.push((target.key.clone(), rec));
    }
    let settings = st.learning.snapshot();
    if settings.analysis.post_review.is_some()
        && settings.analysis.enabled
        && settings.analysis.auto_apply
        && source["revision"] == settings.revision
        && matches!(source["provider"].as_str(), Some("api" | "local"))
        && validated.iter().all(|(_, r)| r["state"] != "failed")
    {
        for (key, rec) in &mut validated {
            let item = &current[key.as_str()];
            if rec["state"] != "succeeded"
                || rec["redacted_git_revision"] == true
                || item["protected"] == true
                || item["reason"] == "analysis_partial"
                || (item["origin"] == "detector" && item["journal_count"] != 1)
            {
                continue;
            }
            let text = item["context"].as_str().unwrap_or_default();
            let value = item["value"].as_str().unwrap_or_default();
            let cuts = current
                .values()
                .filter_map(|other| other["value"].as_str())
                .filter(|s| !s.is_empty() && *s != value)
                .flat_map(|other| text.match_indices(other).map(|(i, v)| (i, i + v.len())))
                .collect();
            let verdict = learning::post_review::Verdict {
                text,
                value,
                span: serde_json::from_value(item["context_span"].clone())?,
                action: rec["action"].as_str().unwrap_or_default(),
                reason: rec["reason"].as_str(),
            };
            if let Some(score) = learning::post_review::score(st, &settings, verdict, cuts).await {
                rec["s1_score"] = json!(score);
                rec["s1_span"] = item["context_span"].clone();
            }
        }
    }
    Ok(validated)
}
