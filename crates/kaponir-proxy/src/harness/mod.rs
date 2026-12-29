//! Frozen v126.3, embedded without a JS host, filesystem, network or credentials.
//! Rust owns endpoint selection, disclosure policy, HTTP and the mapping back
//! to original fields. Each session has a separate, bounded JS heap.
use anyhow::{Result, ensure};
use rquickjs::{Context, Ctx, Function, Runtime};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// Retry only a known, temporary rejection. An ambiguous delivery, a refusal
/// and a completed (even malformed) generation must not be sent again here.
/// Caller must re-authorize the identical payload and record both attempts.
pub(crate) fn retry_delay(status: u16, raw: &Value, after: Option<&str>) -> Option<Duration> {
    let choice = &raw["choices"][0];
    let empty_failure = status == 200
        && raw["choices"].as_array().is_some_and(|c| c.len() == 1)
        && choice["finish_reason"] == "failed"
        && raw["error"].is_null()
        && choice["error"].is_null()
        && choice["message"]["refusal"].is_null()
        && choice["message"]["tool_calls"].is_null()
        && (choice["message"]["content"].is_null() || choice["message"]["content"] == "");
    if !empty_failure && !matches!(status, 429 | 500 | 502 | 503 | 504) {
        return None;
    }
    // Never shorten a provider's cooldown. Defer long or unparseable dates.
    let wait = match after {
        Some(value) => Duration::from_secs(value.trim().parse().ok()?),
        None if status == 429 => Duration::from_secs(2),
        None => Duration::from_millis(500),
    };
    (wait <= Duration::from_secs(5)).then(|| wait.max(Duration::from_millis(250)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Full,
    #[default]
    Protected,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct Hit {
    pub e: usize,
    pub a: usize,
    pub b: usize,
    pub k: String,
}

pub(crate) type Events = Vec<(String, String)>;

impl Hit {
    pub fn text<'a>(&self, events: &'a [(String, String)]) -> Result<&'a str> {
        events
            .get(self.e.wrapping_sub(1))
            .and_then(|(_, s)| s.get(self.a..self.b))
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| anyhow::anyhow!("invalid_harness_span"))
    }
}
#[derive(Debug, Deserialize)]
pub(crate) struct Outcome {
    pub masks: Vec<Hit>,
    pub review: Vec<Hit>,
    pub incomplete: bool,
}

impl Outcome {
    /// Resolve structure after validating the frozen runtime response. A
    /// promoted fragment is never a confirmation for a larger occurrence.
    pub(crate) fn normalized(
        self,
        events: &Events,
        codec: &kaponir_core::TokenCodec,
    ) -> Result<Self> {
        for h in self.masks.iter().chain(&self.review) {
            h.text(events)?;
        }
        let hits = self
            .masks
            .into_iter()
            .map(|h| (h, true))
            .chain(self.review.into_iter().map(|h| (h, false)))
            .map(|(h, confirmed)| kaponir_core::mail::Observation {
                event: h.e,
                start: h.a,
                end: h.b,
                kind: h.k,
                confirmed,
            });
        let mut out = Self {
            masks: vec![],
            review: vec![],
            incomplete: self.incomplete,
        };
        for h in kaponir_core::mail::normalize(events, hits, codec) {
            let dst = if h.confirmed {
                &mut out.masks
            } else {
                &mut out.review
            };
            dst.push(Hit {
                e: h.event,
                a: h.start,
                b: h.end,
                k: h.kind,
            });
        }
        Ok(out)
    }
}

#[derive(Debug)]
pub(crate) enum Step {
    Request(Value),
    Result(Outcome),
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum BridgeStep {
    Request(Value),
    Result(Outcome),
    Error(String),
}

pub(crate) struct Harness {
    ctx: Context,
    rt: Runtime,
    model: String,
    deepseek: bool,
    calls: usize,
}

const STEP_LIMIT: Duration = Duration::from_secs(8);

// Use the actual interrupt signal. Elapsed time alone is insufficient to
// distinguish interrupted evaluation from a rejected protected rendering.
fn bounded<T>(rt: &Runtime, limit: Duration, work: impl FnOnce() -> Result<T>) -> Result<T> {
    let stop = Instant::now() + limit;
    let interrupted = Arc::new(AtomicBool::new(false));
    let flag = interrupted.clone();
    rt.set_interrupt_handler(Some(Box::new(move || {
        if Instant::now() < stop {
            return false;
        }
        flag.store(true, Ordering::Relaxed);
        true
    })));
    let result = work();
    rt.set_interrupt_handler(None);
    ensure!(!interrupted.load(Ordering::Relaxed), "harness_timeout");
    result
}

fn exception(value: Option<rquickjs::Value<'_>>) -> anyhow::Error {
    let message = value.and_then(|v| v.as_exception()?.message());
    match message.as_deref() {
        Some("out of memory") => anyhow::anyhow!("harness_memory_limit"),
        Some("stack overflow") => anyhow::anyhow!("harness_stack_limit"),
        _ => anyhow::anyhow!("harness_runtime_error"),
    }
}

fn js_error(ctx: &Ctx<'_>, error: rquickjs::Error) -> anyhow::Error {
    match error {
        rquickjs::Error::Allocation => anyhow::anyhow!("harness_memory_limit"),
        rquickjs::Error::Exception => exception(Some(ctx.catch())),
        _ => anyhow::anyhow!("harness_runtime_error"),
    }
}

fn init_error(error: rquickjs::Error) -> anyhow::Error {
    match error {
        rquickjs::Error::Allocation => anyhow::anyhow!("harness_memory_limit"),
        _ => anyhow::anyhow!("harness_init_failed"),
    }
}

fn install(c: &Ctx<'_>, reuse_patterns: bool) -> rquickjs::Result<()> {
    c.globals().set(
        "sha256",
        Function::new(c.clone(), |text: String| {
            use sha2::{Digest, Sha256};
            Sha256::digest(text.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        })?,
    )?;
    c.globals()
        .set("utf8Length", Function::new(c.clone(), |s: String| s.len())?)?;
    c.globals().set(
        "ipVersion",
        Function::new(c.clone(), |s: String| match s.parse::<std::net::IpAddr>() {
            Ok(std::net::IpAddr::V4(_)) => 4,
            Ok(std::net::IpAddr::V6(_)) => 6,
            Err(_) => 0,
        })?,
    )?;
    if reuse_patterns {
        c.eval::<(), _>(include_str!("regexp.js"))?;
    }
    c.eval::<(), _>(concat!(
        include_str!("prelude.js"),
        "\n",
        include_str!("runtime.js"),
        "\n",
        include_str!("bridge.js")
    ))
}

impl Harness {
    pub fn start(
        model: &str,
        mode: Mode,
        events: &[(String, String)],
        cuts: &[Hit],
    ) -> Result<(Self, Step)> {
        Self::start_inner(model, mode, events, cuts, true)
    }

    fn start_inner(
        model: &str,
        mode: Mode,
        events: &[(String, String)],
        cuts: &[Hit],
        reuse_patterns: bool,
    ) -> Result<(Self, Step)> {
        ensure!(
            !events.is_empty()
                && events.len() <= 8192
                && cuts.len() <= 20_000
                && events.iter().map(|(r, t)| r.len() + t.len()).sum::<usize>() <= 2 * 1024 * 1024,
            "harness_input_limit"
        );
        for h in cuts {
            h.text(events)?;
        }
        let rt = Runtime::new().map_err(init_error)?;
        rt.set_memory_limit(96 * 1024 * 1024);
        rt.set_max_stack_size(512 * 1024);
        let ctx = Context::full(&rt).map_err(init_error)?;
        bounded(&rt, STEP_LIMIT, || {
            ctx.with(|c| install(&c, reuse_patterns).map_err(|e| js_error(&c, e)))
        })?;
        let name = model.to_ascii_lowercase();
        let deepseek = name.contains("deepseek") || name.starts_with("ds/") || name == "ds";
        let mut h = Self {
            ctx,
            rt,
            model: model.into(),
            deepseek,
            calls: 0,
        };
        let step = h.advance(
            "start",
            &json!({"events":events,"cuts":cuts,"mode":mode,"deepseek":deepseek}),
            events,
        )?;
        Ok((h, step))
    }

    pub fn reply(&mut self, response: &Value, events: &[(String, String)]) -> Result<Step> {
        let choice = &response["choices"][0];
        let finish = choice["finish_reason"].as_str().unwrap_or("");
        ensure!(matches!(finish, "stop" | "length"), "invalid_model_json");
        let text = choice["message"]["content"].as_str().unwrap_or_default();
        ensure!(text.len() <= 1024 * 1024, "model_response_too_large");
        self.advance(
            "answer",
            &json!({"choices":[{"finish_reason":finish,"message":{"content":text}}]}),
            events,
        )
    }

    fn advance(
        &mut self,
        method: &str,
        input: &Value,
        events: &[(String, String)],
    ) -> Result<Step> {
        let raw = bounded(&self.rt, STEP_LIMIT, || {
            self.ctx.with(|c| -> Result<String> {
                let failure = |e| js_error(&c, e);
                let f: Function = c.globals().get(method).map_err(failure)?;
                f.call::<_, ()>((input.to_string(),)).map_err(failure)?;
                c.drain_jobs()
                    .map_err(|e| exception(e.into_value(&c).ok()))?;
                c.eval("poll()").map_err(failure)
            })
        })?;
        let step: BridgeStep =
            serde_json::from_str(&raw).map_err(|_| anyhow::anyhow!("invalid_harness_result"))?;
        match step {
            BridgeStep::Error(code) => Err(anyhow::anyhow!(match code.as_str() {
                "memory" => "harness_memory_limit",
                "stack" => "harness_stack_limit",
                "capacity" => "harness_capacity",
                "unsafe" => "harness_unsafe_render",
                "review_format" => "harness_review_format",
                _ => "harness_runtime_error",
            })),
            BridgeStep::Request(mut body) => {
                self.calls += 1;
                ensure!(
                    self.calls <= 6
                        && body["messages"].as_array().is_some_and(|x| x.len() == 2)
                        && matches!(body["max_tokens"].as_u64(), Some(4096 | 8192)),
                    "invalid_harness_request"
                );
                body["model"] = json!(self.model);
                body["temperature"] = json!(0);
                body["stream"] = json!(false);
                body["response_format"] = json!({"type":"json_object"});
                if self.deepseek {
                    body["thinking"] = json!({"type":"disabled"});
                }
                Ok(Step::Request(body))
            }
            BridgeStep::Result(out) => {
                ensure!(
                    self.calls >= 2 && out.masks.len() + out.review.len() <= 9000,
                    "invalid_harness_result"
                );
                for hit in out.masks.iter().chain(&out.review) {
                    hit.text(events)?;
                    ensure!(
                        matches!(
                            hit.k.as_str(),
                            "SECRET"
                                | "USER"
                                | "PERSON"
                                | "EMAIL"
                                | "PHONE"
                                | "CLIENT"
                                | "ORG"
                                | "AMOUNT"
                                | "PROJ"
                                | "SVC"
                                | "MODULE"
                                | "HOST"
                                | "DOM"
                                | "IP"
                                | "PATH"
                                | "CUSTOM"
                        ),
                        "invalid_harness_type"
                    );
                }
                Ok(Step::Result(out))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn reply(s: &str) -> Value {
        json!({"choices":[{"finish_reason":"stop","message":{"content":s}}]})
    }

    #[test]
    fn interrupted_step_is_distinct_from_an_ordinary_exception() -> Result<()> {
        let rt = Runtime::new()?;
        let ctx = Context::full(&rt)?;
        for (limit, program, expected) in [
            (Duration::ZERO, "for(;;){}", "harness_timeout"),
            (
                STEP_LIMIT,
                "throw Error('private fixture')",
                "harness_runtime_error",
            ),
            (
                STEP_LIMIT,
                "throw InternalError('out of memory')",
                "harness_memory_limit",
            ),
        ] {
            let err = bounded(&rt, limit, || {
                ctx.with(|c| c.eval::<(), _>(program).map_err(|e| js_error(&c, e)))
            })
            .unwrap_err();
            assert_eq!(err.to_string(), expected);
        }
        Ok(())
    }

    #[test]
    fn refuses_unsafe_input_before_send_and_distinguishes_bad_review() -> Result<()> {
        let events = vec![("user".into(), "first\nsecond".into())];
        let cut = Hit {
            e: 1,
            a: 0,
            b: 12,
            k: "CUSTOM".into(),
        };
        let error = Harness::start("fixture", Mode::Protected, &events, &[cut])
            .err()
            .unwrap();
        assert_eq!(error.to_string(), "harness_unsafe_render");
        let events = vec![("user".into(), "Use bellanor".into())];
        let (mut h, _) = Harness::start("fixture", Mode::Full, &events, &[])?;
        for answer in [r#"{"CUSTOM":["bellanor"]}"#, "bad"] {
            assert!(matches!(
                h.reply(&reply(answer), &events)?,
                Step::Request(_)
            ));
        }
        let error = h
            .reply(&reply("invalid private reply"), &events)
            .unwrap_err();
        assert_eq!(error.to_string(), "harness_review_format");
        Ok(())
    }

    #[test]
    fn reuse_preserves_requests_retries_and_exact_decisions() -> Result<()> {
        let events = vec![
            ("user".into(), "Контакт отдела 👩‍💻\nПроверь снова".into()),
            ("tool_call#t1".into(), r#"{"page":1}"#.into()),
            ("tool_result#t1".into(), "email=ada@company.test".into()),
        ];
        let cut = Hit {
            e: 3,
            a: 6,
            b: 22,
            k: "EMAIL".into(),
        };
        for mode in [Mode::Full, Mode::Protected] {
            let run = |reuse| -> Result<_> {
                let (mut h, mut step) = Harness::start_inner(
                    "deepseek",
                    mode,
                    &events,
                    std::slice::from_ref(&cut),
                    reuse,
                )?;
                let mut requests = Vec::new();
                for answer in ["bad", "{}", r#"{"s1":"M","q1":"M/EMAIL"}"#] {
                    let Step::Request(body) = step else {
                        panic!("premature result")
                    };
                    requests.push(serde_json::to_vec(&body)?);
                    step = h.reply(&reply(answer), &events)?;
                }
                let Step::Result(out) = step else {
                    panic!("unexpected retry")
                };
                assert_eq!(out.masks.as_slice(), std::slice::from_ref(&cut));
                Ok((requests, out.masks, out.review, out.incomplete))
            };
            assert_eq!(run(false)?, run(true)?);
        }
        Ok(())
    }

    #[test]
    fn matcher_copies_keep_flags_state_and_empty_matches() -> Result<()> {
        let ctx = Context::full(&Runtime::new()?)?;
        ctx.with(|c| -> Result<()> {
            let check = r#"(() => {
                const r = /(?<letter>\p{L})/dgiu;
                r.lastIndex = 1;
                const rows = [..."a🌍Яb".matchAll(r)].map(m=>[m.index,m.indices.groups.letter,m.groups.letter]);
                return JSON.stringify([rows, r.lastIndex, [..."a🌍".matchAll(/(?:)/gu)].map(m=>m.index),
                    "ab:cd:ef".split(/(:)/u), "xyz".split(/x/iy)]);
            })()"#;
            let native:String=c.eval(check)?;
            c.eval::<(),_>(include_str!("regexp.js"))?;
            assert_eq!(native,c.eval::<String,_>(check)?);
            Ok(())
        })
    }

    #[test]
    #[ignore = "release performance check with a wall-clock budget"]
    fn multiline_tool_history_fits_step_budget() -> Result<()> {
        let mut events = vec![("user".into(), "Проверь таблицу.".into())];
        let mut cuts = Vec::new();
        for i in 0..7 {
            events.push((format!("tool_call#t{i}"), json!({"page":i}).to_string()));
            let mut text = String::new();
            if i < 2 {
                cuts.push(Hit {
                    e: events.len() + 1,
                    a: 6,
                    b: 22,
                    k: "EMAIL".into(),
                });
                text.push_str("email=ada@company.test\n");
            }
            for n in 0..300 {
                text.push_str(&format!(
                    "sample {i}.{n} record, data processing completed without errors.\n"
                ));
            }
            events.push((format!("tool_result#t{i}"), text));
        }
        let start = Instant::now();
        let (_, Step::Request(body)) = Harness::start("deepseek", Mode::Protected, &events, &cuts)?
        else {
            panic!()
        };
        eprintln!("2100 lines prepared in {:?}", start.elapsed());
        assert!(!body.to_string().contains("ada@company.test"));
        assert!(body.to_string().contains("sample 6.299"));
        Ok(())
    }
    #[test]
    fn only_explicit_temporary_failures_are_retryable() {
        let failed = json!({"choices":[{"finish_reason":"failed","message":{"content":""}}]});
        assert!(retry_delay(200, &failed, None).is_some());
        assert_eq!(
            retry_delay(429, &Value::Null, Some("3")),
            Some(Duration::from_secs(3))
        );
        for status in [400, 401, 403, 404, 408, 409, 413, 422] {
            assert!(retry_delay(status, &failed, None).is_none());
        }
        for limit in ["6", "not-a-number"] {
            assert!(retry_delay(503, &Value::Null, Some(limit)).is_none());
        }
        for finish in ["length", "stop", "content_filter", "tool_calls"] {
            let mut r = failed.clone();
            r["choices"][0]["finish_reason"] = json!(finish);
            assert!(retry_delay(200, &r, None).is_none());
        }
        for field in ["content", "refusal"] {
            let mut r = failed.clone();
            r["choices"][0]["message"][field] = json!("present");
            assert!(retry_delay(200, &r, None).is_none());
        }
    }

    #[test]
    fn independent_positive_survives_unknown_proposal_type() -> Result<()> {
        let events = vec![("user".into(), "bellanor and felanor".into())];
        let (mut h, _) = Harness::start("fixture", Mode::Full, &events, &[])?;
        let Step::Request(_) = h.reply(
            &reply(r#"{"CUSTOM":["bellanor"],"EXTERNAL_TYPE":["felanor"]}"#),
            &events,
        )?
        else {
            panic!()
        };
        let Step::Result(out) = h.reply(&reply(r#"{"q1":"M/CUSTOM","q2":"V/CUSTOM"}"#), &events)?
        else {
            panic!()
        };
        assert!(out.incomplete);
        assert_eq!(out.masks.len(), 1);
        assert_eq!(out.masks[0].text(&events)?, "bellanor");
        assert_eq!(out.review[0].text(&events)?, "felanor");
        Ok(())
    }

    #[test]
    fn partial_menu_keeps_only_valid_independent_answers() -> Result<()> {
        let events = vec![("user".into(), "bellanor and felanor".into())];
        let (mut h, mut step) = Harness::start("fixture", Mode::Full, &events, &[])?;
        for response in [
            r#"{"CUSTOM":["bellanor","felanor"]}"#,
            "bad",
            r#"{"q1":1}"#,
            "bad",
        ] {
            assert!(matches!(step, Step::Request(_)));
            step = h.reply(&reply(response), &events)?;
        }
        let Step::Result(out) = step else { panic!() };
        assert!(out.incomplete);
        assert_eq!(out.masks.len(), 1);
        assert_eq!(out.masks[0].text(&events)?, "bellanor");
        assert_eq!(out.review[0].text(&events)?, "felanor");
        Ok(())
    }

    #[test]
    fn adjacent_assignments_preserve_boundaries_and_disclose_no_hidden_key() -> Result<()> {
        let prefix = "Запись login=";
        let fields = "человек167 hidden_flag=privateAction";
        let events = vec![("user".into(), format!("{prefix}{fields}"))];
        let cut = Hit {
            e: 1,
            a: prefix.len(),
            b: prefix.len() + fields.len(),
            k: "USER".into(),
        };
        let (mut h, Step::Request(scan)) =
            Harness::start("fixture", Mode::Protected, &events, &[cut])?
        else {
            panic!()
        };
        let Step::Request(review) = h.reply(&reply(r#"{"USER":["[K1]"]}"#), &events)? else {
            panic!()
        };
        for body in [scan, review] {
            let t = body["messages"][1]["content"].as_str().unwrap();
            assert!(t.contains("login=[K1] [K2]=[K3]"), "{t}");
            for hidden in ["человек167", "hidden_flag", "privateAction"] {
                assert!(!t.contains(hidden));
            }
        }
        Ok(())
    }

    #[test]
    fn both_modes_are_occurrence_based() -> Result<()> {
        let events = vec![
            ("user".into(), "Контакт отдела".into()),
            ("tool_result#t1".into(), "email=ada@company.test".into()),
        ];
        let hit = Hit {
            e: 2,
            a: 6,
            b: 22,
            k: "EMAIL".into(),
        };
        for mode in [Mode::Full, Mode::Protected] {
            let (mut h, Step::Request(body)) = Harness::start(
                "ds/deepseek-flash",
                mode,
                &events,
                std::slice::from_ref(&hit),
            )?
            else {
                panic!()
            };
            assert_eq!(
                body.to_string().contains("ada@company.test"),
                mode == Mode::Full
            );
            assert_eq!(body["thinking"]["type"], "disabled");
            let Step::Request(body) = h.reply(&reply("{}"), &events)? else {
                panic!()
            };
            assert_eq!(
                body.to_string().contains("ada@company.test"),
                mode == Mode::Full
            );
            let Step::Result(result) = h.reply(&reply(r#"{"s1":"M","q1":"M/EMAIL"}"#), &events)?
            else {
                panic!("unexpected retry")
            };
            assert_eq!(result.masks.as_slice(), std::slice::from_ref(&hit));
        }
        Ok(())
    }

    #[test]
    fn passwords_and_repetitions_stay_hidden_during_retry_without_detector_cuts() -> Result<()> {
        let events = vec![
            ("user".into(), "password=FrostedSecret9028".into()),
            ("assistant".into(), "repeat FrostedSecret9028".into()),
        ];
        let (mut h, mut step) = Harness::start("fixture", Mode::Protected, &events, &[])?;
        for response in ["{}", "invalid", r#"{"q1":1,"q2":1}"#] {
            let Step::Request(body) = step else {
                panic!("missing request")
            };
            assert!(!body.to_string().contains("FrostedSecret9028"));
            step = h.reply(&reply(response), &events)?;
        }
        let Step::Result(out) = step else {
            panic!("unexpected retry")
        };
        assert_eq!(out.masks.len(), 2);
        for hit in &out.masks {
            assert_eq!(hit.text(&events)?, "FrostedSecret9028");
        }
        Ok(())
    }

    #[test]
    fn a_model_can_find_an_unlisted_value_and_reject_a_local_suggestion() -> Result<()> {
        let events = vec![("user".into(), "Use bellanor".into())];
        for mode in [Mode::Full, Mode::Protected] {
            let (mut h, Step::Request(_)) = Harness::start("fixture", mode, &events, &[])? else {
                panic!()
            };
            assert!(matches!(
                h.reply(&reply(r#"{"CUSTOM":["bellanor"]}"#), &events)?,
                Step::Request(_)
            ));
            let Step::Result(out) = h.reply(&reply(r#"{"q1":"M/CUSTOM"}"#), &events)? else {
                panic!()
            };
            assert_eq!(
                out.masks,
                [Hit {
                    e: 1,
                    a: 4,
                    b: 12,
                    k: "CUSTOM".into()
                }]
            );
            assert!(!out.incomplete);
        }
        let events = vec![("user".into(), "Contact ada@company.test".into())];
        let cuts = [Hit {
            e: 1,
            a: 8,
            b: 24,
            k: "EMAIL".into(),
        }];
        let (mut h, Step::Request(_)) = Harness::start("fixture", Mode::Protected, &events, &cuts)?
        else {
            panic!()
        };
        h.reply(&reply("{}"), &events)?;
        let Step::Result(out) = h.reply(&reply(r#"{"q1":"O"}"#), &events)? else {
            panic!()
        };
        assert!(out.masks.is_empty() && out.review.is_empty() && !out.incomplete);
        Ok(())
    }

    #[test]
    fn rejects_split_unicode_before_any_send() {
        let text = vec![("user".into(), "Тест".into())];
        let cut = Hit {
            e: 1,
            a: 0,
            b: 1,
            k: "PERSON".into(),
        };
        assert!(Harness::start("test", Mode::Protected, &text, &[cut]).is_err());
    }
}

/// Replay the benchmark responses offline. The file is optional and contains
/// synthetic traffic only. No test corpus or label is linked into the proxy.
#[test]
#[ignore = "set KAPONIR_V126_REPLAY to the audit JSONL"]
fn replay_reference() -> Result<()> {
    use std::io::{BufRead, BufReader};
    let file = std::fs::File::open(std::env::var("KAPONIR_V126_REPLAY")?)?;
    let mut total = 0;
    for line in BufReader::new(file).lines() {
        let v: Value = serde_json::from_str(&line?)?;
        let events: Events = serde_json::from_value(v["events"].clone())?;
        let cuts: Vec<Hit> = serde_json::from_value(v["cuts"].clone())?;
        let steps = v["steps"].as_array().unwrap();
        let model = steps[0]["body"]["model"].as_str().unwrap();
        let (mut h, mut s) = Harness::start(
            model,
            serde_json::from_value(v["mode"].clone())?,
            &events,
            &cuts,
        )?;
        for (i, pair) in steps.iter().enumerate() {
            let Step::Request(body) = s else {
                anyhow::bail!("premature end {total} {i}")
            };
            ensure!(body == pair["body"], "request mismatch {total} {i}");
            s = h.reply(&pair["response"], &events)?;
        }
        let Step::Result(out) = s else {
            anyhow::bail!("unexpected retry {total}")
        };
        let mut keys: Vec<_> = out
            .masks
            .iter()
            .map(|x| format!("{}/{}/{}/{}", x.e, x.a, x.b, x.k))
            .collect();
        keys.sort();
        let mut pending: Vec<_> = out
            .review
            .iter()
            .map(|x| format!("{}/{}/{}/{}", x.e, x.a, x.b, x.k))
            .collect();
        pending.sort();
        ensure!(v["review"] == json!(pending), "pending mismatch {total}");
        ensure!(
            v["masks"] == json!(keys) && v["incomplete"] == out.incomplete,
            "result mismatch {total}"
        );
        total += 1;
    }
    assert_eq!(total, 1600);
    Ok(())
}
