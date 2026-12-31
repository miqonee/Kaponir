//! Session input is built before request masking and encrypted with the
//! question job. Only text fields pass this boundary, never reasoning or media.
use super::*;
mod occurrences;
use crate::harness::{Events, Harness, Hit, Mode, Outcome, Step};
use kaponir_core::{Input, MaskOptions, MemoryVault};
pub(super) use occurrences::DetectorMatch;

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Stage {
    #[default]
    Snapshot,
    Protection,
    HarnessStart,
    ModelRequest,
    HarnessReply,
    Saving,
}

/// Per run, not per question. No provider text, role strings, URLs or JS errors.
/// A missing usage count is different from a measured zero.
#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Diagnostics {
    #[serde(skip)]
    stage: Stage,
    #[serde(skip)]
    ambiguous_reply: bool,
    error_stage: Option<Stage>,
    error_kind: Option<String>,
    elapsed_ms: u64,
    input_events: usize,
    input_bytes: usize,
    input_lines: usize,
    context_events: usize,
    attempt_count: usize,
    provider_http_status: Option<u16>,
    input_tokens: Option<u64>,
    response_format: Option<String>,
}

impl Diagnostics {
    fn sending(&mut self, api: bool) {
        self.attempt_count += 1;
        self.provider_http_status = None;
        self.input_tokens = None;
        self.response_format = api.then(|| "json_object".into());
    }
}

pub(super) fn transcript(body: &Value, messages: &[Value], first_question: bool) -> Option<Events> {
    let mut events = Events::new();
    let mut budget = MAX_SOURCE;
    let mut labels = BTreeMap::<String, usize>::new();
    let mut label = |id: &Value| {
        let next = labels.len() + 1;
        *labels
            .entry(id.as_str().unwrap_or("").to_owned())
            .or_insert(next)
    };
    let mut add = |role: String, text: &str| -> Option<()> {
        if !text.trim().is_empty() {
            budget = budget.checked_sub(text.len() + role.len() + 8)?;
            if events.len() >= 8192 {
                return None;
            }
            events.push((role, text.to_owned()));
        }
        Some(())
    };
    let system = if first_question {
        &body["system"]
    } else {
        &Value::Null
    };
    if let Some(text) = system.as_str() {
        add("system".into(), text)?
    }
    for block in system.as_array().into_iter().flatten() {
        if block["type"] == "text"
            && let Some(text) = block["text"].as_str()
        {
            add("system".into(), text)?
        }
    }
    for m in messages {
        let role = match m["role"].as_str() {
            Some("assistant") => "assistant",
            Some("user") => "user",
            Some("tool" | "function") => "tool",
            Some("system" | "developer") => "system",
            _ => continue,
        };
        let name = if role == "tool" {
            format!("tool_result#t{}", label(&m["tool_call_id"]))
        } else {
            role.to_owned()
        };
        if let Some(text) = m["content"].as_str() {
            add(name.clone(), text)?
        }
        for b in m["content"].as_array().into_iter().flatten() {
            match b["type"].as_str() {
                Some("text" | "input_text" | "output_text") | None => {
                    add(name.clone(), b["text"].as_str().unwrap_or(""))?
                }
                Some("document" | "file") => {
                    if b["source"]["type"] == "text" {
                        if let Some(t) = b["source"]["data"].as_str() {
                            add("attachment".into(), t)?
                        }
                    } else if let Some(file) = crate::inline_file::InlineFile::read(b).ok()? {
                        add("attachment".into(), &file.text)?;
                    }
                }
                Some("tool_use" | "server_tool_use") if !b["input"].is_null() => {
                    let args = serde_json::to_string(&b["input"]).ok()?;
                    add(format!("tool_call#t{}", label(&b["id"])), &args)?
                }
                Some("tool_result") => {
                    let el = format!("tool_result#t{}", label(&b["tool_use_id"]));
                    if let Some(t) = b["content"].as_str() {
                        add(el.clone(), t)?
                    }
                    for part in b["content"].as_array().into_iter().flatten() {
                        if matches!(part["type"].as_str(), Some("text" | "output_text") | None) {
                            add(el.clone(), part["text"].as_str().unwrap_or(""))?;
                        }
                    }
                }
                _ => {}
            }
        }
        if role == "assistant" {
            for c in m["tool_calls"].as_array().into_iter().flatten() {
                if let Some(args) = c["function"]["arguments"].as_str() {
                    add(format!("tool_call#t{}", label(&c["id"])), args)?;
                }
            }
            if let Some(args) = m["function_call"]["arguments"].as_str() {
                add(format!("tool_call#t{}", label(&Value::Null)), args)?;
            }
        }
    }
    Some(events)
}

fn cuts(
    engine: &kaponir_core::Engine,
    events: &Events,
    known: Vec<kaponir_core::Known>,
) -> anyhow::Result<Vec<Hit>> {
    let mut vault = MemoryVault::new();
    let mut options = MaskOptions {
        explain: true,
        journal: false,
        known,
        ..Default::default()
    };
    let mut cuts = vec![];
    for (i, (_, text)) in events.iter().enumerate() {
        let output = engine.mask_without_s1(&Input::text(text), &options, &mut vault)?;
        anyhow::ensure!(
            cuts.len() + output.replacements.len() <= 20_000,
            "harness_input_limit"
        );
        for k in output.known {
            if !options.known.contains(&k) {
                options.known.push(k)
            }
        }
        cuts.extend(output.replacements.into_iter().map(|r| Hit {
            e: i + 1,
            a: r.start,
            b: r.end,
            k: r.kind,
        }));
    }
    Ok(cuts)
}

async fn infer(
    st: &Shared,
    s: &Settings,
    body: Value,
    job: &mut Job,
    stats: &mut Diagnostics,
) -> anyhow::Result<Value> {
    for attempt in 0..=1 {
        let (raw, delay) = infer_once(st, s, &body, job, stats, attempt == 0).await?;
        if let Some(wait) = delay {
            // Release the inference slot while waiting. The next attempt
            // checks the configuration revision and acquires credentials anew.
            tokio::time::sleep(wait).await;
        } else {
            return Ok(raw);
        }
    }
    unreachable!()
}

// A worker can be a separately configured service. Its error field may
// contain arbitrary text, even a secret that looks like a valid code.
fn worker_failure(error: anyhow::Error) -> anyhow::Error {
    match error.to_string().as_str() {
        "model_queue_timeout"
        | "model_timeout"
        | "model_connection_failed"
        | "local_model_unavailable"
        | "model_context_budget_exceeded"
        | "model_context_or_schema_error"
        | "model_runtime_http_error"
        | "model_response_truncated"
        | "model_runtime_start_failed"
        | "model_input_budget_too_small"
        | "local_probe_failed"
        | "invalid_model_json"
        | "invalid_model_response"
        | "invalid_inference_settings"
        | "evaluation_input_too_large"
        | "configuration_changed" => error,
        _ => anyhow::anyhow!("local_model_unavailable"),
    }
}

async fn infer_once(
    st: &Shared,
    s: &Settings,
    body: &Value,
    job: &mut Job,
    diagnostics: &mut Diagnostics,
    allow_retry: bool,
) -> anyhow::Result<(Value, Option<std::time::Duration>)> {
    let analysis = &s.analysis;
    if analysis.provider == "local" {
        diagnostics.sending(false);
        let raw = local_request(
            st,
            json!({
                "operation":"session","model":analysis.model,"parallelism":analysis.parallelism,
                "inference":analysis.inference,"telemetry":true,"schema":{"type":"object"},
                "prompt":body["messages"][0]["content"],"input":{"source":body["messages"][1]["content"]}
            }),
            analysis.timeout_seconds,
        ).await.map_err(worker_failure)?;
        let reply: InferenceReply = if raw.get("result").is_none() && raw.get("error").is_none() {
            InferenceReply {
                value: Some(raw),
                error: None,
                telemetry: Value::Null,
            }
        } else {
            serde_json::from_value(raw).map_err(|_| anyhow::anyhow!("invalid_model_response"))?
        };
        let trace = safe_inference_trace(&reply.telemetry);
        diagnostics.input_tokens = trace["prompt_tokens"].as_u64();
        diagnostics.response_format = trace["structured_output"].as_str().map(str::to_owned);
        diagnostics.provider_http_status = trace["http_status"]
            .as_u64()
            .filter(|s| (100..=599).contains(s))
            .map(|s| s as u16);
        job.inference.push(trace);
        let content = reply.into_result().map_err(worker_failure)?.to_string();
        return Ok((
            json!({"choices":[{"finish_reason":"stop","message":{"content":content}}]}),
            None,
        ));
    }
    anyhow::ensure!(analysis.provider == "api", "invalid_analysis_provider");
    let mut url = model_url(&analysis.url)?;
    if let Some(base) = chat_base(url.path()) {
        url.set_path(&format!("{base}/chat/completions"))
    }
    let AnalysisTurn { slot: _slot, meter } = AnalysisTurn::reserve(st).await;
    let token = st.with_vault(|_, v| {
        anyhow::ensure!(
            *st.learning.revision_signal.borrow() == s.revision
                && st.learning.snapshot().analysis.enabled,
            "configuration_changed"
        );
        key(v, "analysis")
    })?;
    if let Some(m) = &meter {
        m.set(json!({"phase":"waiting","started":now_ms()}));
    }
    let start = std::time::Instant::now();
    let mut req = st
        .http
        .post(url)
        .timeout(Duration::from_secs(analysis.timeout_seconds))
        .json(body);
    if let Some(k) = token {
        req = req.bearer_auth(k)
    }
    diagnostics.sending(true);
    let response = req.send().await?;
    let status = response.status();
    diagnostics.provider_http_status = Some(status.as_u16());
    let after = response
        .headers()
        .get("retry-after")
        .map(|v| v.to_str().unwrap_or("").to_owned());
    let (raw, verified) = telemetry::read_reply(response, meter.as_ref()).await?;
    diagnostics.ambiguous_reply |= status.is_success() && !verified;
    let mut stats = json!({"max_output_tokens":body["max_tokens"],"seconds":start.elapsed().as_secs_f64(),
        "http_status":status.as_u16(),"token_count_method":"provider_usage",
        "finish_reason":raw["choices"][0]["finish_reason"]});
    for field in ["prompt_tokens", "completion_tokens", "total_tokens"] {
        stats[field] = raw["usage"][field].clone();
    }
    stats["reasoning_tokens"] =
        raw["usage"]["completion_tokens_details"]["reasoning_tokens"].clone();
    let trace = safe_inference_trace(&stats);
    diagnostics.input_tokens = trace["prompt_tokens"].as_u64();
    if let Some(m) = meter {
        m.finish(&trace)
    }
    job.inference.push(trace);
    if allow_retry
        && let Some(delay) = crate::harness::retry_delay(status.as_u16(), &raw, after.as_deref())
    {
        return Ok((raw, Some(delay)));
    }
    anyhow::ensure!(status.is_success(), "model_http_error");
    Ok((raw, None))
}

pub(super) async fn process(st: &Shared, job: &mut Job, s: &Settings) -> anyhow::Result<usize> {
    let started = std::time::Instant::now();
    let mut diagnostics = Diagnostics::default();
    let result = run(st, job, s, &mut diagnostics).await;
    diagnostics.elapsed_ms = started.elapsed().as_millis() as u64;
    if let Err(error) = &result {
        diagnostics.error_stage = Some(diagnostics.stage);
        diagnostics.error_kind = Some(safe_error(error));
    }
    job.diagnostics = Some(diagnostics);
    result
}

async fn run(
    st: &Shared,
    job: &mut Job,
    s: &Settings,
    stats: &mut Diagnostics,
) -> anyhow::Result<usize> {
    let mode = if s.analysis.provider == "local" {
        Mode::Full
    } else {
        s.analysis.session_context
    };
    let events: Events = if job.snapshot {
        serde_json::from_str(&job.source)
            .map_err(|_| anyhow::anyhow!("invalid_session_snapshot"))?
    } else {
        // Already queued legacy tasks and saved inspector excerpts have no
        // reliable original message coordinates. Never expand their aliases.
        vec![("user".into(), job.source.clone())]
    };
    stats.input_events = events.len();
    stats.context_events = job
        .question
        .as_ref()
        .map_or(0, question::Question::context_len);
    anyhow::ensure!(
        stats.context_events < events.len(),
        "invalid_session_snapshot"
    );
    for (_, text) in &events {
        stats.input_bytes += text.len();
        stats.input_lines += 1 + text.matches('\n').count();
    }
    let events = Arc::new(events);
    let model = s.analysis.model.clone();
    report_progress(st, job, LearningProgress::Preparing)?;
    let mut can_score = s.analysis.post_review.is_some()
        && s.analysis.auto_apply
        && job.source_complete
        && st.control.is_some();
    let intervals = {
        stats.stage = Stage::Protection;
        // Old messages are not evidence for this turn. Locally remembered
        // masks still protect their later copies, including after a restart.
        let memory = job.question.as_ref().and_then(|q| q.memory.clone());
        let state = st.clone();
        let text = events.clone();
        let result = tokio::task::spawn_blocking(move || {
            let known = match memory {
                Some(key) => state.with_vault(|_, v| Ok(v.load_session_ref(&key)?))?,
                None => vec![],
            };
            cuts(&state.engine(), &text, known)
        })
        .await?;
        can_score &= result.is_ok();
        if mode == Mode::Protected {
            result?
        } else {
            result.unwrap_or_default()
        }
    };
    stats.stage = Stage::HarnessStart;
    let text = events.clone();
    let ((mut harness, mut step), intervals) = tokio::task::spawn_blocking(move || {
        let input = if mode == Mode::Protected {
            intervals.as_slice()
        } else {
            &[]
        };
        Harness::start(&model, mode, &text, input).map(|h| (h, intervals))
    })
    .await??;
    let raw = loop {
        match step {
            Step::Request(body) => {
                report_progress(
                    st,
                    job,
                    if job.inference.is_empty() {
                        LearningProgress::Detecting {
                            completed: 0,
                            total: 1,
                            found: 0,
                        }
                    } else {
                        LearningProgress::Reviewing
                    },
                )?;
                stats.stage = Stage::ModelRequest;
                let response = infer(st, s, body, job, stats).await?;
                if can_score {
                    let choice = &response["choices"][0];
                    can_score = !stats.ambiguous_reply
                        && choice["finish_reason"] == "stop"
                        && choice["message"]["content"]
                            .as_str()
                            .and_then(|v| crate::model_json::parse(v).ok())
                            .is_some_and(|value| value.is_object());
                }
                stats.stage = Stage::HarnessReply;
                let text = events.clone();
                (harness, step) = tokio::task::spawn_blocking(move || {
                    let step = harness.reply(&response, &text)?;
                    Ok::<_, anyhow::Error>((harness, step))
                })
                .await??;
            }
            Step::Result(out) => break out,
        }
    };
    can_score &= !raw.incomplete && raw.review.is_empty();
    let confirmed = if can_score { raw.masks.clone() } else { vec![] };
    let mut out = raw.normalized(&events, st.engine().codec())?;
    // Historical context can guide the reviewer, but it does not belong to
    // this question and must never create a finding or detector recommendation.
    out.masks.retain(|hit| hit.e > stats.context_events);
    out.review.retain(|hit| hit.e > stats.context_events);
    stats.stage = Stage::Saving;
    let protected = if can_score { intervals.clone() } else { vec![] };
    let links = if out.incomplete || out.masks.is_empty() {
        BTreeMap::new()
    } else {
        occurrences::Evidence::collect(st, job, &events, intervals)?.reconcile(&mut out)
    };
    let mut scores = BTreeMap::new();
    if can_score && !out.incomplete && out.review.is_empty() {
        for h in &out.masks {
            let value = h.text(&events)?;
            if h.k == "SECRET"
                || !confirmed.contains(h)
                || out
                    .masks
                    .iter()
                    .any(|other| other != h && other.text(&events).ok() == Some(value))
            {
                continue;
            }
            let cuts = protected
                .iter()
                .chain(&confirmed)
                .filter(|other| other.e == h.e)
                .map(|other| (other.a, other.b))
                .collect();
            let verdict = post_review::Verdict {
                text: &events[h.e - 1].1,
                value,
                span: Some([h.a, h.b]),
                action: "mask",
                reason: None,
            };
            if let Some(score) = post_review::score(st, s, verdict, cuts).await {
                scores.insert((h.e, h.a, h.b), score);
            }
        }
        if !scores.is_empty()
            && (st.ensure_current_rules().await.is_err()
                || st.ensure_current_observations().await.is_err())
        {
            scores.clear();
        }
    }
    report_progress(
        st,
        job,
        LearningProgress::Saving {
            found: out.masks.len() + out.review.len(),
        },
    )?;
    let _guard = st.rule_changes.lock().await;
    let (count, scored) = st.with_vault(|_, v| {
        v.transaction(|| {
            anyhow::ensure!(
                *st.learning.revision_signal.borrow() == s.revision
                    && st.learning.snapshot().analysis.enabled,
                "configuration_changed"
            );
            if s.analysis.auto_review
                && !out.incomplete
                && let Some(q) = &job.question
            {
                crate::review::session_recommendations(
                    v,
                    q.review_ids(),
                    &events,
                    &out.masks,
                    &job.id,
                    &job.model,
                    job.revision,
                )?;
            }
            save(st, v, job, &events, out, links, &scores)
        })
    })?;
    // Commit findings before attempting any rule writes. A failed S1 call or
    // rule edit must not cause another detection pass or lose the original hit.
    for (entry, score) in scored {
        if score > s.analysis.threshold {
            let _ = crate::review::apply_session_mask(st, entry, score, s.analysis.threshold);
        }
    }
    Ok(count)
}

fn review_source(job: &Job, events: &Events) -> Option<String> {
    let q = job.question.as_ref()?;
    let event = q.snapshot_origin(1)?;
    let [(role, user), (reply, answer)] = events.as_slice() else {
        return None;
    };
    // Only the original, complete, single-user exchange can bind a receipt.
    // Check decoded text (not JSON bytes), including echoes in the answer.
    (job.snapshot
        && job.source_complete
        && q.exact_snapshot_user(event)
        && q.snapshot_origin(2) == Some(event)
        && role == "user"
        && reply == "assistant"
        && user.len() <= crate::review::remember::MAX_TEXT
        && user.len() + 1 + answer.len() <= crate::review::remember::MAX_PROVENANCE_SOURCE)
        .then(|| format!("{user}\n{answer}").to_lowercase())
}

fn save(
    st: &Shared,
    v: &SqliteVault,
    job: &Job,
    events: &Events,
    out: Outcome,
    mut links: BTreeMap<(usize, usize, usize), DetectorMatch>,
    scores: &BTreeMap<(usize, usize, usize), f64>,
) -> anyhow::Result<(usize, Vec<(Value, f64)>)> {
    let mut scored = vec![];
    let mut ids = job_entries(v, &job.id)?;
    let folded = review_source(job, events);
    let mut known: BTreeSet<_> = ids.iter().cloned().collect();
    for (hits, verdict) in [(&out.masks, "mask"), (&out.review, "review")] {
        for hit in hits {
            let value = hit.text(events)?;
            let (role, text) = &events[hit.e - 1];
            let mut e = new_entry(
                &job.id,
                &job.name,
                (text, Some(hit.a)),
                value,
                &hit.k,
                None,
                &job.model,
            );
            // Legacy and manual snapshots keep their historical keys on retry.
            let (origin, position) = job
                .question
                .as_ref()
                .and_then(|q| q.turn_position(hit.e))
                .map_or((&job.name, hit.e), |pos| (&job.id, pos));
            let occurrence = digest(&serde_json::to_string(&(
                origin, position, role, hit.a, hit.b, text,
            ))?);
            e.id = format!("learning:entry:v126:{occurrence}");
            if !known.insert(e.id.clone()) || v.app_record(&e.id)?.is_some() {
                continue;
            }
            e.rule_id = format!("learn-{}", &digest(&e.id)[..24]);
            e.source = format!("{} · {} · {}", job.name, hit.e, role);
            if job.snapshot {
                e.event_id = job.question.as_ref().and_then(|q| q.snapshot_origin(hit.e));
                if hit.e == 1
                    && folded
                        .as_ref()
                        .is_some_and(|all| unique_review_value(all, value))
                {
                    bind_review_ingress(st, v, &mut e, text, hit.a);
                }
            }
            e.classifier = "v126.3".into();
            e.detector_match = links.remove(&(hit.e, hit.a, hit.b));
            // A partial search suppresses automatic rule changes, not validated masks.
            let action = verdict;
            e.reason = if out.incomplete && verdict == "review" {
                "analysis_partial".into()
            } else {
                format!("scenario_{action}")
            };
            e.categorization_state = "verdict_only".into();
            e.scenario_result = Some(scenario::Judgment {
                verdict: action.into(),
                reason: e.reason.clone(),
                kind: Some(hit.k.clone()),
                scope: None,
            });
            if rejected_value(v, value)? {
                e.state = EntryState::Rejected;
                e.reason = "previously_rejected".into();
            } else if verdict == "mask"
                && let Some(&score) = scores.get(&(hit.e, hit.a, hit.b))
            {
                e.s1_score = Some(score);
                scored.push((serde_json::to_value(&e)?, score));
            }
            put(v, &e.id, &format!("learning-entry-{}", e.state), &e)?;
            ids.push(e.id);
        }
    }
    put(
        v,
        &format!("learning:index:{}", job.id),
        "learning-entry-index",
        &ids,
    )?;
    anyhow::ensure!(!out.incomplete || !ids.is_empty(), "analysis_partial");
    Ok((ids.len(), scored))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn protected_window_uses_only_its_own_remembered_values() -> anyhow::Result<()> {
        let v = SqliteVault::open_in_memory(&[1; 32])?;
        let session = "s:private-client-header";
        let tag = crate::server::session_tag(session);
        let value = "bellanor";
        let known = kaponir_core::Known {
            text: value.into(),
            canonical: value.into(),
            kind: "PROJ".into(),
            scope: Scope::Personal,
            strategy: kaponir_core::Strategy::Variable,
            form: kaponir_core::TokenForm::Snake,
        };
        v.save_session(session, &[known])?;
        let body = json!({"messages":[
            {"role":"user","content":"read"},
            {"role":"tool","content":"old result with bellanor"},
            {"role":"assistant","content":"ok"},
            {"role":"user","content":"Use bellanor"}
        ]});
        let turn = crate::conversation::Turn::from_payload(&tag, &body).unwrap();
        let event: Event = serde_json::from_value(
            json!({"id":1,"time_ms":100,"provider":"openai",
            "status":200,"outcome":"ok","duration_ms":1,"sent":true,"usage":crate::traffic::Usage::default(),
            "session_id":tag}),
        )?;
        let mut capture = question::for_analysis(&body, true);
        capture.bind_session(session);
        capture.answer.append([0, 0], "done");
        question::collect(
            &v,
            &Settings::default(),
            &event,
            &turn,
            &capture.into_input(),
            100,
        )?;
        let id = format!("learning:job:question:{}", turn.id);
        let mut job = record::<Job>(&v, &id)?.unwrap();
        question::claim(&mut job);
        assert!(!serde_json::to_string(&job)?.contains(session));
        assert!(!job.source.contains("old result"));
        let key = job.question.as_ref().unwrap().memory.as_ref().unwrap();
        let events: Events = serde_json::from_str(&job.source)?;
        let engine = kaponir_core::Engine::builder([3; 32]).build()?;
        assert!(cuts(&engine, &events, v.load_session("s:another")?)?.is_empty());
        let masks = cuts(&engine, &events, v.load_session_ref(key)?)?;
        assert_eq!(masks.len(), 1);
        assert_eq!(masks[0].text(&events)?, value);
        let (_, Step::Request(body)) = Harness::start("fixture", Mode::Protected, &events, &masks)?
        else {
            panic!()
        };
        assert!(!body.to_string().contains(value));
        v.forget_session_values(|k| k.text == value)?;
        assert!(v.load_session_ref(key)?.is_empty());
        Ok(())
    }

    #[test]
    fn only_known_worker_codes_reach_session_errors() {
        for (error, expected) in [
            ("model_timeout", "model_timeout"),
            (
                "model_context_budget_exceeded",
                "model_context_budget_exceeded",
            ),
            ("secret_that_looks_like_a_code", "local_model_unavailable"),
            ("harness_timeout", "local_model_unavailable"),
        ] {
            assert_eq!(
                safe_error(&worker_failure(anyhow::anyhow!(error))),
                expected
            );
        }
    }
}
