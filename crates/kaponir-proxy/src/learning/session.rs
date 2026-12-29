//! Session input is built before request masking and encrypted with the
//! question job. Only text fields pass this boundary, never reasoning or media.
use super::*;
use crate::harness::{Events, Harness, Hit, Mode, Outcome, Step};
use kaponir_core::{Input, MaskOptions, MemoryVault};

pub(super) fn transcript(body: &Value) -> Option<Events> {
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
    if let Some(text) = body["system"].as_str() {
        add("system".into(), text)?
    }
    for block in body["system"].as_array().into_iter().flatten() {
        if block["type"] == "text"
            && let Some(text) = block["text"].as_str()
        {
            add("system".into(), text)?
        }
    }
    for m in body["messages"].as_array()? {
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

fn cuts(engine: &kaponir_core::Engine, events: &Events) -> anyhow::Result<Vec<Hit>> {
    let mut vault = MemoryVault::new();
    let mut known = vec![];
    let mut cuts = vec![];
    for (i, (_, text)) in events.iter().enumerate() {
        let output = engine.mask_without_s1(
            &Input::text(text),
            &MaskOptions {
                explain: true,
                journal: false,
                known: known.clone(),
                ..Default::default()
            },
            &mut vault,
        )?;
        anyhow::ensure!(
            cuts.len() + output.replacements.len() <= 20_000,
            "harness_input_limit"
        );
        for k in output.known {
            if !known.contains(&k) {
                known.push(k)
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

async fn infer(st: &Shared, s: &Settings, body: Value, job: &mut Job) -> anyhow::Result<Value> {
    for attempt in 0..=1 {
        let (raw, delay) = infer_once(st, s, &body, job, attempt == 0).await?;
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

async fn infer_once(
    st: &Shared,
    s: &Settings,
    body: &Value,
    job: &mut Job,
    allow_retry: bool,
) -> anyhow::Result<(Value, Option<std::time::Duration>)> {
    let analysis = &s.analysis;
    if analysis.provider == "local" {
        let raw=local_request(st,json!({
            "operation":"session","model":analysis.model,"parallelism":analysis.parallelism,
            "inference":analysis.inference,"telemetry":true,"schema":{"type":"object"},
            "prompt":body["messages"][0]["content"],"input":{"source":body["messages"][1]["content"]}
        }),analysis.timeout_seconds).await?;
        let reply: InferenceReply = if raw.get("result").is_none() && raw.get("error").is_none() {
            InferenceReply {
                value: Some(raw),
                error: None,
                telemetry: Value::Null,
            }
        } else {
            serde_json::from_value(raw).map_err(|_| anyhow::anyhow!("invalid_model_response"))?
        };
        job.inference.push(safe_inference_trace(&reply.telemetry));
        let content = reply.into_result()?.to_string();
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
    let response = req.send().await?;
    let status = response.status();
    let after = response
        .headers()
        .get("retry-after")
        .map(|v| v.to_str().unwrap_or("").to_owned());
    let raw = telemetry::read_reply(response, meter.as_ref()).await?;
    let mut stats = json!({"max_output_tokens":body["max_tokens"],"seconds":start.elapsed().as_secs_f64(),
        "http_status":status.as_u16(),"token_count_method":"provider_usage",
        "finish_reason":raw["choices"][0]["finish_reason"]});
    for field in ["prompt_tokens", "completion_tokens", "total_tokens"] {
        stats[field] = raw["usage"][field].clone();
    }
    stats["reasoning_tokens"] =
        raw["usage"]["completion_tokens_details"]["reasoning_tokens"].clone();
    let trace = safe_inference_trace(&stats);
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
    let events = Arc::new(events);
    let engine = st.engine();
    let text = events.clone();
    let model = s.analysis.model.clone();
    report_progress(st, job, LearningProgress::Preparing)?;
    let (mut harness, mut step) = tokio::task::spawn_blocking(move || {
        let intervals = if mode == Mode::Protected {
            cuts(&engine, &text)?
        } else {
            vec![]
        };
        Harness::start(&model, mode, &text, &intervals)
    })
    .await??;
    let out = loop {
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
                let response = infer(st, s, body, job).await?;
                let text = events.clone();
                (harness, step) = tokio::task::spawn_blocking(move || {
                    let step = harness.reply(&response, &text)?;
                    Ok::<_, anyhow::Error>((harness, step))
                })
                .await??;
            }
            Step::Result(out) => break out.normalized(&events, st.engine().codec())?,
        }
    };
    report_progress(
        st,
        job,
        LearningProgress::Saving {
            found: out.masks.len() + out.review.len(),
        },
    )?;
    let _guard = st.rule_changes.lock().await;
    st.with_vault(|_, v| {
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
            save(st, v, job, &events, out)
        })
    })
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
) -> anyhow::Result<usize> {
    // Keep distinct occurrences and respect explicit decisions. Do not invent
    // confidence scores or convert a contextual verdict into a global rule.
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
            let occurrence = digest(&serde_json::to_string(&(
                &job.name, hit.e, role, hit.a, hit.b, text,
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
    Ok(ids.len())
}
