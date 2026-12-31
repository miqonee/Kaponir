use super::decisions::disable_owned;
use super::documents::{Documents, portable_plan, queue_documents};
use super::inference::parse_model_json;
use super::pipeline::{HelperSpan, helper_entry, source_offset};
use super::settings_api::save_settings;
use super::*;

#[test]
fn repeated_value_outside_preview_requires_an_explicit_occurrence() {
    let source = format!("project Birch {} library Birch", "x".repeat(150));
    let entry = |position| {
        new_entry(
            "job",
            "fixture",
            (&source, position),
            "Birch",
            "PROJ",
            None,
            "test",
        )
    };
    assert!(entry(None).context_span.is_none());
    let exact = entry(source.rfind("Birch"));
    let [start, end] = exact.context_span.unwrap();
    assert_eq!(&exact.quote[start..end], "Birch");
    assert!(exact.quote[..start].ends_with("library "));
}

#[test]
fn command_pack_preserves_arguments_private_copies_and_non_listings() {
    use kaponir_core::rules::{PublicPack, RuleFile, ScopedRules};
    let rules = [ScopedRules {
        scope: Scope::Team,
        file: RuleFile {
            public_packs: vec![PublicPack::LinuxCommandsV1],
            ..Default::default()
        },
    }];
    let source = "/usr/bin/docker\r\n/usr/bin/jq\r\nsecret = /usr/bin/docker\n/usr/bin/jq-private /home/tenant\n";
    let filter = |sets: &[ScopedRules], input| {
        filter_review_input(sets, &Default::default(), input).unwrap()
    };
    assert_eq!(filter(&[], source), source);
    // jq also occurs within a private executable name.
    assert_eq!(filter(&rules, source), source);
    let source = "/usr/bin/docker\r\n/usr/bin/jq\r\n/usr/bin/docker /home/tenant";
    assert_eq!(
        filter(&rules, source),
        "/usr/bin/docker\r\n [KNOWN] \r\n/usr/bin/docker /home/tenant"
    );
    assert_eq!(
        filter(&rules, "password = /usr/bin/jq"),
        "password = /usr/bin/jq"
    );
}

#[test]
fn preparation_honors_rule_precedence_and_regex_capture_boundaries() {
    use kaponir_core::rules::{RuleFile, ScopedRules};
    let literal = Rule {
        value: Some("cedar".into()),
        kind: "PROJ".into(),
        ..Default::default()
    };
    let pattern = Rule {
        regex: Some(r"ticket=(?P<ID>AC-[0-9]+)".into()),
        kind: "CUSTOM".into(),
        ..Default::default()
    };
    let sets = [
        ScopedRules {
            scope: Scope::Personal,
            file: RuleFile {
                rules: vec![literal.clone(), pattern],
                ..Default::default()
            },
        },
        ScopedRules {
            scope: Scope::Global,
            file: RuleFile {
                rules: vec![Rule {
                    action: RuleAction::Keep,
                    ..literal
                }],
                ..Default::default()
            },
        },
    ];
    let actual = filter_review_input(
        &sets,
        &Default::default(),
        "project cedar ticket=AC-123 other=AC-123",
    )
    .unwrap();
    assert_eq!(actual, "project cedar ticket= [KNOWN]  other=AC-123");
}

#[test]
fn git_identifiers_require_consistent_roles() {
    let oid = "ab".repeat(20);
    let tag = format!("{oid}\trefs/tags/42^{{}}\n");
    assert!(is_git_identifier(&tag, "42"));
    assert!(is_git_identifier(&tag, &oid));
    assert!(!is_git_identifier(&format!("{tag}project_id=42"), "42"));
    assert!(!is_git_identifier(&format!("token={oid}"), &oid));
}

#[test]
fn git_object_references_require_role_at_each_occurrence() {
    let changelog =
        "- `94f0e50` — открытые находки\r\n- `54cce76` — анализ\r\n- `ecd3d38` — наборы правил";
    for value in ["94f0e50", "54cce76", "ecd3d38"] {
        assert!(is_git_object_reference(changelog, value));
        assert!(!is_git_object_reference(
            &format!("{changelog}\ntoken={value}"),
            value
        ));
    }
    assert!(!is_git_object_reference(
        "- `94f0e50` — значение",
        "94f0e50"
    ));
    assert!(!is_git_object_reference(
        "- `94f0e50` — значение\n- `94f0e50` — повтор",
        "94f0e50"
    ));
    for oid in ["ab".repeat(20), "ab".repeat(32)] {
        assert!(is_git_object_reference(&format!("commit {oid}\r\n"), &oid));
        assert!(is_git_object_reference(
            &format!("{oid}\trefs/heads/main\n"),
            &oid
        ));
        assert!(!is_git_object_reference(&format!("token={oid}"), &oid));
    }
    assert!(!is_git_object_reference(
        "abcdefabcdefabcdefabcdefabcdefabcdefabcdef",
        "abcdefa"
    ));
    assert!(!is_git_object_reference("94f0e50", "94f0e50"));
}

fn vault() -> SqliteVault {
    SqliteVault::open_in_memory(&[41; 32]).unwrap()
}
#[tokio::test]
async fn sessions_use_v126_without_a_scenario_switch() -> anyhow::Result<()> {
    for (mode, transient, partial, post) in [
        (SessionContext::Full, false, false, None),
        (SessionContext::Full, false, true, None),
        (SessionContext::Protected, false, false, None),
        (SessionContext::Protected, true, false, None),
        (SessionContext::Protected, false, false, Some(0.75)),
        (SessionContext::Protected, false, false, Some(0.76)),
        (SessionContext::Full, false, false, Some(0.91)),
        (SessionContext::Full, false, true, Some(0.99)),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}/v1", listener.local_addr()?);
        let packets = Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = packets.clone();
        let app=axum::Router::new().route("/v1/chat/completions",axum::routing::post(move|Json(body):Json<Value>|{
            let captured=captured.clone();
            async move{
                let mut sent=captured.lock().unwrap();
                if transient && sent.len()==1 {
                    sent.push(body);
                    return Json(json!({"choices":[{"finish_reason":"failed","message":{"content":""}}]}));
                }
                let content=if sent.is_empty() && partial {r#"{"OTHER":["ada@company.test"]}"#}else if sent.is_empty(){"{}"}else{r#"{"q1":"M/EMAIL"}"#};
                sent.push(body);
                Json(json!({"choices":[{"finish_reason":"stop","message":{"content":content}}],
                    "usage":{"prompt_tokens":12,"completion_tokens":3,"total_tokens":15}}))
            }
        }));
        let scores = Arc::new(std::sync::Mutex::new(Vec::new()));
        let requests = scores.clone();
        let app=app.route("/score",axum::routing::post(move|Json(body):Json<Value>| {
            requests.lock().unwrap().push(body);
            async move {Json(json!({"model":"fixture-s1","answers":[{"name":"reliable","type":"predicate","probability":post}]}))}
        }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut s = Settings::default();
        s.analysis.enabled = true;
        s.analysis.background = true;
        s.analysis.provider = "api".into();
        s.analysis.post_review = post.map(|_| PostReview {
            protocol: "decisions".into(),
            url: endpoint.replace("/v1", "/score"),
            model: "fixture-s1".into(),
        });
        s.analysis.url = endpoint;
        s.analysis.model = "fixture".into();
        s.analysis.session_context = mode;
        s.analysis.auto_review = true;
        s.analysis.auto_apply = true;
        s.analysis.threshold = 0.75;
        let mut v = vault();
        kaponir_core::vault::Vault::record(
            &mut v,
            &kaponir_core::journal::JournalEntry {
                kind: "EMAIL".into(),
                category: kaponir_core::Category::Contact,
                recognizer: "web".into(),
                value: "ada@company.test".into(),
                shape: "x".into(),
                context: "Contact ada@company.test".into(),
                context_span: Some([8, 24]),
                probability: 0.6,
                applied: kaponir_core::Verdict::Mask,
                evidence: vec![],
            },
        )?;
        let detector = v.journal(Some("open"), 1)?[0].id;
        v.set_private_setting(SETTINGS, &serde_json::to_vec(&s)?)?;
        let engine = kaponir_core::Engine::builder([11; 32])
            .pack(kaponir_packs::builtin("lang-en").unwrap())
            .pack(kaponir_packs::builtin("domain-tech").unwrap())
            .pack(kaponir_packs::builtin("domain-web").unwrap())
            .recognizer(Box::new(kaponir_recognizers::BuiltinDetectors::default()))
            .build()?;
        let state = State::new(engine, v, "test", Default::default())?;
        let st = Arc::new(if post.is_some() {
            state.with_control(Box::<TestControl>::default())
        } else {
            state
        });
        let s = st.learning.snapshot();
        assert_eq!(s.analysis.session_context, mode);
        let payload = json!({"messages":[{"role":"user","content":"Contact ada@company.test"}]});
        assert!(
            !st.engine()
                .mask_without_s1(
                    &kaponir_core::Input::text("Contact ada@company.test"),
                    &Default::default(),
                    &mut kaponir_core::MemoryVault::new()
                )?
                .replacements
                .is_empty()
        );
        let mut capture = question::for_analysis(&payload, true);
        capture.answer.append([0, 0], "ok");
        let input = capture.into_input();
        let turn = crate::conversation::Turn::from_payload("session", &payload).unwrap();
        let mut event: Event = serde_json::from_value(
            json!({"id":12,"time_ms":now_ms(),"provider":"openai",
                "status":200,"outcome":"ok","duration_ms":1,"sent":true,"usage":crate::traffic::Usage::default(),"session_id":"session"}),
        )?;
        let id = format!("learning:job:question:{}", turn.id);
        event.turn = Some(turn);
        event.usage.review_ids = vec![detector];
        let mut j = st.with_vault(|_, v| {
            enqueue_event(v, &st.learning, &event, Some(&input))?;
            let mut j = record::<Job>(v, &id)?.unwrap();
            assert_eq!(j.state, JobState::Queued);
            question::claim(&mut j);
            assert!(j.snapshot && j.scenario.is_none());
            Ok(j)
        })?;
        let count = process(&st, &mut j, &s).await?;
        server.abort();
        assert_eq!(count, 1);
        let requests = scores.lock().unwrap();
        assert_eq!(requests.len(), usize::from(post.is_some() && !partial));
        if let Some(req) = requests.first() {
            assert!(!req.to_string().contains("ada@company.test"));
            let input: Value = serde_json::from_str(req["input"].as_str().unwrap())?;
            assert_eq!(input["ai_verdict"], "MASK");
            assert_eq!(input["user"], "Contact [VALUE]");
        }
        let applied = !partial && post.is_some_and(|p| p > 0.75);
        let rows = crate::review::items(&st)?;
        if partial {
            assert_eq!(rows.len(), 2);
        } else if applied {
            assert!(
                !rows.is_empty() && !rows.iter().any(crate::review::needs_decision),
                "{rows:?}"
            );
            assert_eq!(st.control.as_ref().unwrap().rules()?[0].file.rules.len(), 1);
        } else {
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["detector_match"]["extension"], false);
            assert_eq!(
                rows[0]["detector_match"]["key"],
                format!("detector:{detector}")
            );
        }
        let sent = packets.lock().unwrap();
        assert_eq!(sent.len(), 2 + usize::from(transient));
        let diagnostics = serde_json::to_value(&j.diagnostics)?;
        assert_eq!(diagnostics["attempt_count"], sent.len());
        assert_eq!(diagnostics["input_tokens"], 12);
        assert_eq!(diagnostics["provider_http_status"], 200);
        assert_eq!(diagnostics["response_format"], "json_object");
        assert_eq!(diagnostics["input_events"], 2);
        assert!(diagnostics["error_stage"].is_null());
        assert!(!diagnostics.to_string().contains("ada@company.test"));
        if transient {
            assert_eq!(sent[1], sent[2]);
        }
        for packet in &*sent {
            assert!(
                packet["messages"][1]["content"]
                    .as_str()
                    .unwrap()
                    .contains("assistant|ok")
            );
            assert_eq!(
                packet.to_string().contains("ada@company.test"),
                mode == SessionContext::Full
            );
        }
        assert_eq!(j.inference.len(), sent.len());
        assert!(!serde_json::to_string(&j.inference)?.contains("ada@company.test"));
        st.with_vault(|_, v| {
            let reviewed = record::<Value>(v, &format!("review-rec:detector:{detector}"))?;
            if partial {
                assert!(reviewed.is_none());
            } else {
                let reviewed = reviewed.unwrap();
                assert_eq!(reviewed["action"], "mask");
                assert_eq!(reviewed["harness"], "126.3");
                assert!(reviewed["confidence"].is_null());
                assert!(v.pending_finding_reviews(10)?.is_empty());
            }
            let ids = job_entries(v, &id)?;
            let e = record::<Entry>(v, &ids[0])?.unwrap();
            assert_eq!(
                (e.value.as_str(), e.kind.as_str(), e.classifier.as_str()),
                ("ada@company.test", "EMAIL", "v126.3")
            );
            assert_eq!(e.event_id, Some(12));
            assert_eq!(e.s1_score, post.filter(|_| !partial));
            assert_eq!(e.automatic, applied);
            assert_eq!(
                e.state,
                if applied {
                    EntryState::Active
                } else {
                    EntryState::Pending
                }
            );
            assert!(e.confidence.is_none());
            assert_eq!(e.scenario_result.unwrap().verdict, "mask");
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn snapshot_keeps_text_and_tool_links_without_private_transport_identifiers() {
    let input = json!({"system":"policy","messages":[
        {"role":"user","content":[{"type":"text","text":"read"},{"type":"document","source":{"type":"text","data":"attachment content"}},
        {"type":"image","source":{"data":"private-image"}}]},
        {"role":"assistant","reasoning_content":"private-thought","tool_calls":[{"id":"private-id","function":{"arguments":"{}"}}]},
        {"role":"tool","tool_call_id":"private-id","content":"output"}]});
    let events = question::for_analysis(&input, true).into_input();
    assert_eq!(
        events["session_events"],
        json!([
            ["system", "policy"],
            ["user", "read"],
            ["attachment", "attachment content"],
            ["tool_call#t1", "{}"],
            ["tool_result#t1", "output"]
        ])
    );
    assert!(
        question::for_analysis(&input, false)
            .into_input()
            .get("session_events")
            .is_none()
    );
    let legacy: AnalysisSettings = serde_json::from_value(json!({"provider":"api"})).unwrap();
    assert_eq!(legacy.session_context, SessionContext::Protected);
}
#[test]
fn legacy_review_options_cannot_change_new_requests_or_grant_full_history() {
    for variant in ["standard", "A", "B", "C", "D"] {
        for (provider, expected) in [
            ("local", Scenario::Standard),
            ("api", Scenario::D),
            ("s1", Scenario::Standard),
        ] {
            let mut settings: Settings = serde_json::from_value(json!({
                "analysis":{"background":false},
                "categorization":{"provider":provider, "scenario":variant}
            }))
            .unwrap();
            normalize_categorization(&mut settings.categorization);
            assert_eq!(settings.categorization.scenario, expected);
            assert_eq!(settings.analysis.session_context, SessionContext::Protected);
            assert!(!settings.analysis.background);
        }
        let documents: Documents = serde_json::from_value(json!({
            "scenario":variant,"revision":7,"documents":[]
        }))
        .unwrap();
        assert_eq!(documents.revision, Some(7));
    }
}

#[test]
fn reopening_legacy_chat_settings_preserves_revision_credentials_and_document_identity() {
    let v = vault();
    let mut old = Settings {
        revision: 17,
        ..Default::default()
    };
    old.categorization.provider = "s1".into();
    old.categorization.http.protocol = kaponir_s1::http::HttpProtocol::Openai;
    old.categorization.http.url = "https://example.test/v1".into();
    old.categorization.http.model = Some("fixture".into());
    old.categorization.scenario = Scenario::D;
    let fingerprint = scenario_fingerprint(&old.analysis, &old.categorization, "source", "context");
    v.set_private_setting(SETTINGS, &serde_json::to_vec(&old).unwrap())
        .unwrap();
    v.set_private_setting("learning:categorization:key", b"fixture-key")
        .unwrap();
    let saved = Learning::load(&v).unwrap().snapshot();
    assert_eq!(saved.revision, 17);
    assert_eq!(saved.categorization.provider, "api");
    assert_eq!(
        key(&v, "categorization").unwrap().as_deref(),
        Some("fixture-key")
    );
    assert_eq!(
        scenario_fingerprint(&saved.analysis, &saved.categorization, "source", "context"),
        fingerprint
    );
    validate_categorization(&saved.categorization).unwrap();
}
#[tokio::test]
async fn saved_api_settings_and_documents_use_the_fixed_field_contract() {
    let mut settings = Settings::default();
    settings.analysis.enabled = true;
    settings.analysis.provider = "api".into();
    settings.analysis.model = "discovery".into();
    settings.analysis.url = "https://example.test/v1".into();
    settings.categorization.provider = "api".into();
    settings.categorization.http.url = "https://legacy.test/v1".into();
    settings.categorization.http.model = Some("legacy".into());
    settings.categorization.scenario = Scenario::B;
    let v = vault();
    v.set_private_setting("learning:analysis:key", b"discovery-key")
        .unwrap();
    v.set_private_setting("learning:categorization:key", b"legacy-key")
        .unwrap();
    v.set_private_setting(SETTINGS, &serde_json::to_vec(&settings).unwrap())
        .unwrap();
    let st = Arc::new(
        State::new(
            kaponir_core::Engine::builder([11; 32]).build().unwrap(),
            v,
            "test",
            Default::default(),
        )
        .unwrap(),
    );
    let effective = st.learning.snapshot();
    assert_eq!(effective.categorization.scenario, Scenario::D);
    assert_eq!(
        effective.categorization.http.model.as_deref(),
        Some("discovery")
    );
    assert_eq!(effective.categorization.http.url, settings.analysis.url);
    let token = st
        .with_vault(|_, v| key(v, effective.key_role("categorization")))
        .unwrap();
    assert_eq!(token.as_deref(), Some("discovery-key"));
    assert_eq!(
        st.learning.saved_settings().categorization.http.url,
        settings.categorization.http.url
    );
    let queued = queue_documents(
        &st,
        vec![kaponir_core::discover::Document {
            name: "fixture.txt".into(),
            text: "private project Cedar Plum".into(),
            format: Default::default(),
            model_candidates: vec![],
        }],
        "document",
        None,
    )
    .await
    .unwrap_or_else(|error| panic!("{}", error.message()))
    .0;
    let id = queued["ids"][0].as_str().unwrap();
    let job = st.with_vault(|_, v| record::<Job>(v, id)).unwrap().unwrap();
    assert_eq!(job.scenario, Some(Scenario::D));
}

#[test]
fn queue_activity_counts_successes_by_completion_minute() {
    let v = vault();
    let at = 100 * 60 * MINUTE_MS;
    assert!(
        queue_activity(&v, at)
            .unwrap()
            .average_processing_ms
            .is_none()
    );
    for (minutes_ago, seconds) in [(1440, 9), (1439, 3), (60, 2), (59, 1), (0, 2), (0, 2)] {
        record_completion(
            &v,
            at - minutes_ago * MINUTE_MS,
            Duration::from_secs(seconds),
        )
        .unwrap();
    }
    let stats = queue_activity(&v, at).unwrap();
    assert_eq!(stats.completed_24h, 5);
    assert_eq!(stats.hourly[23], 3);
    assert_eq!(stats.hourly[22], 1);
    assert_eq!(stats.hourly[0], 1);
    assert_eq!(stats.average_processing_ms, Some(2000.0));
    let later = at + 25 * 60 * MINUTE_MS;
    record_completion(&v, later, Duration::ZERO).unwrap();
    assert_eq!(queue_activity(&v, later).unwrap().completed_24h, 1);
    assert_eq!(v.app_record_count(ACTIVITY_KIND).unwrap(), 3);
}

#[test]
fn planning_preserves_utf8_source_and_structural_boundaries() {
    let text = format!(
        "# Contract\n\n{}\n\nLast paragraph",
        "| Цена | 1 320,00 ₽ |\n".repeat(200)
    );
    let settings = AnalysisSettings {
        provider: "api".into(),
        url: "http://fixture/v1".into(),
        ..Default::default()
    };
    let pieces = portable_plan(&text, "", &settings).unwrap();
    assert_eq!(
        pieces.iter().map(|p| p.source.as_str()).collect::<String>(),
        text
    );
    assert!(pieces.len() > 1);
    for p in pieces {
        let size = api_prompt(
            EXTRACT_PROMPT,
            &extraction_schema(
                settings.chunking.max_candidates,
                settings.chunking.discovery_mode == "values",
            ),
        )
        .len()
            + serde_json::to_vec(&json!({"source":p.source,"context":p.context}))
                .unwrap()
                .len();
        assert!(
            size + settings.inference.max_output_tokens + settings.inference.reserve_tokens
                <= settings.inference.context_tokens
        );
    }
    let (left, right) = split_fragment("α β γ\nsecond line\nthird").unwrap();
    assert!(left.ends_with('\n'));
    assert_eq!(format!("{left}{right}"), "α β γ\nsecond line\nthird");
}
#[test]
fn discovery_cache_is_specific_to_model_and_inference_profile() {
    let mut settings = AnalysisSettings::default();
    let first = text_fingerprint(&settings, "same source", "");
    settings.threshold = 0.5;
    assert_eq!(first, text_fingerprint(&settings, "same source", ""));
    settings.inference.max_output_tokens += 1;
    assert_ne!(first, text_fingerprint(&settings, "same source", ""));
    settings.inference.max_output_tokens -= 1;
    settings.inference.response_format = "prompt".into();
    assert_ne!(first, text_fingerprint(&settings, "same source", ""));
    settings.inference.response_format = "auto".into();
    settings.model = "minicpm5-2b".into();
    assert_ne!(first, text_fingerprint(&settings, "same source", ""));
    let candidate: Candidate =
        serde_json::from_value(json!({"value":"1 320,00 ₽","confidence":0.95})).unwrap();
    assert_eq!(candidate.kind, "CUSTOM");
    assert!(grounded("Closed price: 1 320,00 ₽", &candidate));
}
#[test]
fn legacy_settings_gain_explicit_budgets_and_invalid_combinations_fail() {
    let mut s: AnalysisSettings =
        serde_json::from_value(json!({"provider":"none","enabled":false})).unwrap();
    assert_eq!(s.inference.context_tokens, 4096);
    assert_eq!(s.inference.response_format, "auto");
    s.inference.response_format = "prompt".into();
    assert!(validate_analysis(&s).is_ok());
    s.inference.response_format = "unsupported".into();
    assert!(validate_analysis(&s).is_err());
    s.inference.response_format = "auto".into();
    assert!(validate_analysis(&s).is_ok());
    s.inference.max_output_tokens = s.inference.context_tokens;
    assert!(validate_analysis(&s).is_err());
    s.inference.max_output_tokens = 1600;
    s.chunking.target_input_tokens = s.inference.context_tokens;
    assert!(validate_analysis(&s).is_err());
}
#[test]
fn diagnostics_retain_only_numeric_usage_and_known_finish_codes() {
    let trace = safe_inference_trace(
        &json!({"prompt_tokens":3201,"completion_tokens":895,"finish_reason":"length","source":"PRIVATE","url":"PRIVATE","content":"PRIVATE","token_count_method":"PRIVATE","structured_output":"PRIVATE"}),
    );
    assert_eq!(trace["completion_tokens"], 895);
    assert_eq!(trace["finish_reason"], "length");
    assert!(!trace.to_string().contains("PRIVATE"));
    assert_eq!(
        safe_inference_trace(&json!({"structured_output":"json_prompt"}))["structured_output"],
        "json_prompt"
    );
    assert!(parse_model_json("```json\n{\"candidates\":[]}\n```").is_some());
    assert!(parse_model_json("Prose {\"candidates\":[]}").is_none());
    assert!(parse_model_json("```json\n{}\n``` trailing").is_none());
}
#[test]
fn helper_proposals_preserve_occurrences_and_require_grounding() {
    let mut j = job(1, "document");
    j.source = "узел alpha и alpha".into();
    let make = |start, confidence| HelperSpan {
        start,
        end: start + 5,
        score: confidence,
        kind: "HOST".into(),
        value: "alpha".into(),
    };
    let a = j.source.find("alpha").unwrap();
    let b = j.source.rfind("alpha").unwrap();
    let first = helper_entry(&j, &j.source, 0, make(a, 0.9)).unwrap();
    let second = helper_entry(&j, &j.source, 0, make(b, 0.99)).unwrap();
    assert_ne!(first.id, second.id);
    assert_ne!(first.context_span, second.context_span);
    assert_eq!(first.state, EntryState::Pending);
    assert!(first.confidence.is_none());
    assert_eq!(first.reason, "gliner_manual_review");
    assert!(helper_entry(&j, &j.source, 0, make(b, 0.89)).is_none());
    assert!(helper_entry(&j, &j.source, 0, make(1, 0.95)).is_none());
    assert_eq!(source_offset("abc abc", "abc", 0, 3), None);
}

#[test]
fn helper_changes_only_local_cache_identity_when_enabled() {
    let mut a = AnalysisSettings {
        provider: "local".into(),
        ..Default::default()
    };
    let c = CategorizationSettings::default();
    let fingerprint = |v: &AnalysisSettings| scenario_fingerprint(v, &c, "doc", "");
    let off = fingerprint(&a);
    a.gliner_helper = true;
    assert_ne!(off, fingerprint(&a));
    a.provider = "api".into();
    let remote = fingerprint(&a);
    a.gliner_helper = false;
    assert_eq!(remote, fingerprint(&a));
}

pub(super) fn job(id: usize, kind: &str) -> Job {
    Job {
        question: None,
        request_key: None,
        last_call: None,
        progress: None,
        started: None,
        scenario: None,
        id: format!("test-job-{id}"),
        name: "fixture".into(),
        model: "fixture".into(),
        kind: kind.into(),
        state: JobState::Queued,
        created: now_ms(),
        updated: now_ms(),
        source: "private learning fixture".into(),
        snapshot: false,
        source_complete: true,
        context: String::new(),
        revision: 1,
        attempts: 0,
        extracted: 0,
        error: String::new(),
        inference: Vec::new(),
        diagnostics: None,
    }
}
#[tokio::test]
async fn failed_preparation_records_zero_sends_and_keeps_retry_input_private() -> anyhow::Result<()>
{
    let mut settings = Settings::default();
    settings.analysis.enabled = true;
    settings.analysis.provider = "api".into();
    settings.analysis.session_context = SessionContext::Full;
    let v = vault();
    v.set_private_setting(SETTINGS, &serde_json::to_vec(&settings)?)?;
    let st = Arc::new(State::new(
        kaponir_core::Engine::builder([3; 32]).build()?,
        v,
        "test",
        Default::default(),
    )?);
    let settings = st.learning.snapshot();
    // A retained input rejected by the host, before producing a request.
    let mut j = job(37, "turn");
    j.revision = settings.revision;
    j.snapshot = true;
    j.source = serde_json::to_string(&vec![("user", "private example"); 8193])?;
    j.state = JobState::Running;
    st.with_vault(|_, v| store_job(v, &j))?;
    assert_eq!(
        worker::run_job(st.clone(), j.clone(), settings).await,
        worker::Exit::Stored
    );
    st.with_vault(|_, v| {
        let meta = record::<Value>(v, &format!("meta:{}", j.id))?.unwrap();
        assert_eq!(meta["state"], "failed");
        assert_eq!(meta["retryable"], true);
        assert_eq!(meta["error"], "harness_input_limit");
        assert!(!meta.to_string().contains("private example"));
        let d = &meta["diagnostics"];
        assert_eq!(d["error_stage"], "harness_start");
        assert_eq!(d["error_kind"], meta["error"]);
        assert_eq!(d["attempt_count"], 0);
        assert!(d["provider_http_status"].is_null() && d["input_tokens"].is_null());
        assert_eq!(d["input_lines"], 8193);
        let mut failed = record::<Job>(v, &j.id)?.unwrap();
        failed.requeue();
        assert_eq!(failed.source, j.source);
        assert!(failed.diagnostics.is_none() && failed.error.is_empty());
        Ok(())
    })
}

#[derive(Default)]
struct TestControl {
    rules: std::sync::Mutex<Vec<Rule>>,
}
impl crate::RuleReader for TestControl {
    fn rules(&self) -> anyhow::Result<Vec<crate::RuleSet>> {
        Ok(vec![crate::RuleSet {
            scope: Scope::Team,
            location: "memory".into(),
            file: kaponir_core::rules::RuleFile {
                rules: self.rules.lock().unwrap().clone(),
                ..Default::default()
            },
        }])
    }
}

impl crate::DecisionStore for TestControl {
    fn prepare_decision<'a>(
        &'a self,
        scope: kaponir_core::Scope,
        revision: Option<&'a str>,
        change: crate::RuleChange<'a>,
    ) -> Result<crate::decisions::Prepared<'a>, crate::RuleEditError> {
        Ok(crate::decisions::Prepared::in_memory(
            self, scope, revision, change,
        ))
    }
}

impl crate::RuleEditor for TestControl {
    fn add_rule(&self, _: Scope, rule: Rule) -> anyhow::Result<()> {
        self.rules.lock().unwrap().push(rule);
        Ok(())
    }
    fn remove_rule(&self, _: Scope, index: usize) -> anyhow::Result<Rule> {
        Ok(self.rules.lock().unwrap().remove(index))
    }
    fn set_rule_disabled(
        &self,
        _: Scope,
        index: usize,
        _: &str,
        disabled: bool,
    ) -> anyhow::Result<()> {
        self.rules.lock().unwrap()[index].disabled = disabled;
        Ok(())
    }
    fn set_corp_domains(&self, _: Scope, _: &[String]) -> anyhow::Result<()> {
        Ok(())
    }
    fn build_engine(&self) -> anyhow::Result<kaponir_core::Engine> {
        let rules = crate::RuleReader::rules(self)?;
        Ok(kaponir_core::Engine::builder([11; 32])
            .recognizer(Box::new(kaponir_recognizers::RulesRecognizer::new(&[
                kaponir_core::rules::ScopedRules {
                    scope: Scope::Team,
                    file: rules[0].file.clone(),
                },
            ])?))
            .build()?)
    }
}

impl crate::PackManager for TestControl {}

impl crate::SettingsTransfer for TestControl {}

impl crate::S1Settings for TestControl {
    fn s1_settings(&self) -> anyhow::Result<kaponir_s1::Settings> {
        Ok(Default::default())
    }
    fn s1_local_model_available(&self) -> anyhow::Result<bool> {
        Ok(false)
    }
    fn set_s1(&self, _: &kaponir_s1::Settings, _: Option<&str>) -> anyhow::Result<()> {
        Ok(())
    }
}
#[test]
fn worker_and_panel_detect_the_same_email_component_before_any_rule_is_written() {
    let state = State::new(
        kaponir_core::Engine::builder([11; 32]).build().unwrap(),
        vault(),
        "test",
        Default::default(),
    )
    .unwrap()
    .with_control(Box::<TestControl>::default());
    let mut entry = new_entry(
        "fixture-job",
        "fixture",
        ("say Birch@example.net now", Some(4)),
        "Birch",
        "PROJ",
        Some(0.99),
        "fixture",
    );
    let mut panel = crate::review::learning_item(serde_json::to_value(&entry).unwrap());
    crate::rule_policy::active_rules(&state)
        .unwrap()
        .project(&mut panel);
    assert_eq!(panel["structure"], "email_component");
    assert_eq!(panel["value"], "Birch@example.net");
    assert_eq!(
        apply_entry(&state, &mut entry, true)
            .unwrap_err()
            .to_string(),
        "review_stale"
    );
    assert!(
        state.control.as_ref().unwrap().rules().unwrap()[0]
            .file
            .rules
            .is_empty()
    );
    assert_eq!(entry.state, EntryState::Pending);
}
#[test]
fn interrupted_application_recovers_once_and_manual_edits_are_preserved() {
    let state = State::new(
        kaponir_core::Engine::builder([11; 32]).build().unwrap(),
        vault(),
        "test",
        Default::default(),
    )
    .unwrap()
    .with_control(Box::<TestControl>::default());
    let mut e = new_entry(
        "fixture-job",
        "fixture",
        ("internal Cedar Marble", None),
        "Cedar Marble",
        "PROJ",
        Some(0.99),
        "fixture",
    );
    apply_entry(&state, &mut e, true).unwrap();
    assert_eq!(e.state, EntryState::Active);
    assert_eq!(
        state.control.as_ref().unwrap().rules().unwrap()[0]
            .file
            .rules[0]
            .action,
        RuleAction::Mask
    );
    // Simulate a crash after the rule file was committed, before the journal transaction.
    e.state = EntryState::Applying;
    state
        .with_vault(|_, v| {
            store_entry(v, &e)?;
            v.set_private_setting(
                "learning:counters",
                &serde_json::to_vec(&Counters::default())?,
            )?;
            Ok(())
        })
        .unwrap();
    let mut stale = e.clone();
    reconcile_entry(&state, &mut e).unwrap();
    reconcile_entry(&state, &mut stale).unwrap();
    assert_eq!(stale.state, EntryState::Active);
    reconcile_entry(&state, &mut e).unwrap();
    assert_eq!(e.state, EntryState::Active);
    assert_eq!(
        state.control.as_ref().unwrap().rules().unwrap()[0]
            .file
            .rules
            .len(),
        1
    );
    assert_eq!(
        state
            .with_vault(|_, v| private::<Counters>(v, "learning:counters"))
            .unwrap()
            .applied,
        1
    );
    let ctl = state.control.as_ref().unwrap();
    let mut rule = ctl.remove_rule(Scope::Team, 0).unwrap();
    rule.case_sensitive = true;
    ctl.add_rule(Scope::Team, rule).unwrap();
    assert_eq!(
        disable_owned(&state, &e, false).unwrap_err().to_string(),
        "rule_was_edited"
    );
    e.state = EntryState::Applying;
    state.with_vault(|_, v| store_entry(v, &e)).unwrap();
    reconcile_entry(&state, &mut e).unwrap();
    assert_eq!(e.state, EntryState::Conflict);
    assert_eq!(e.reason, "rule_was_edited");
    assert_eq!(
        state
            .with_vault(|_, v| private::<Counters>(v, "learning:counters"))
            .unwrap()
            .applied,
        1
    );
    assert!(!ctl.rules().unwrap()[0].file.rules[0].disabled);
}
#[test]
fn credentials_are_never_reused_at_a_different_endpoint() {
    let st = State::new(
        kaponir_core::Engine::builder([11; 32]).build().unwrap(),
        vault(),
        "test",
        Default::default(),
    )
    .unwrap()
    .with_control(Box::<TestControl>::default());
    let mut settings = st.learning.snapshot();
    settings.analysis.provider = "api".into();
    settings.analysis.url = "https://old.example/v1".into();
    save_settings(
        &st,
        "analysis",
        settings,
        Some("private-model-key"),
        false,
        None,
        None,
    )
    .unwrap();
    assert_eq!(
        test_key(&st, "analysis", None, false, "https://old.example/v1")
            .unwrap()
            .as_deref(),
        Some("private-model-key")
    );
    assert_eq!(
        test_key(&st, "analysis", None, false, "https://new.example/v1").unwrap(),
        None
    );
    let mut settings = st.learning.snapshot();
    settings.analysis.url = "https://new.example/v1".into();
    save_settings(&st, "analysis", settings, None, false, None, None).unwrap();
    assert!(st.with_vault(|_, v| key(v, "analysis")).unwrap().is_none());
}
#[test]
fn automatic_rules_do_not_override_regex_keep_exceptions() {
    let ctl = TestControl::default();
    ctl.rules.lock().unwrap().push(Rule {
        action: RuleAction::Keep,
        regex: Some("Cedar.*".into()),
        ..Default::default()
    });
    let engine = crate::RuleEditor::build_engine(&ctl).unwrap();
    let st = State::new(engine, vault(), "test", Default::default())
        .unwrap()
        .with_control(Box::new(ctl));
    let mut e = new_entry(
        "job",
        "fixture",
        ("project Cedar Marble", None),
        "Cedar Marble",
        "PROJ",
        Some(1.0),
        "fixture",
    );
    apply_entry(&st, &mut e, true).unwrap();
    assert_eq!(e.state, EntryState::Conflict);
    assert_eq!(e.reason, "existing_rule");
    assert_eq!(
        st.control.as_ref().unwrap().rules().unwrap()[0]
            .file
            .rules
            .len(),
        1
    );
}
#[test]
fn failed_completion_transaction_keeps_source_and_counters() {
    let v = vault();
    let original = job(1, "turn");
    store_job(&v, &original).unwrap();
    let result: anyhow::Result<()> = v.transaction(|| {
        let mut done = original.clone();
        done.source.clear();
        done.state = JobState::Succeeded;
        store_job(&v, &done)?;
        counter(&v, |c| c.processed += 1)?;
        anyhow::bail!("injected failure")
    });
    assert!(result.is_err());
    assert_eq!(
        record::<Job>(&v, &original.id).unwrap().unwrap().source,
        original.source
    );
    assert_eq!(
        private::<Counters>(&v, "learning:counters")
            .unwrap()
            .processed,
        0
    );
}
#[test]
fn queue_enforces_byte_budget_by_evicting_old_turn_sources() {
    let v = vault();
    for i in 0..34 {
        let mut next = job(i, "turn");
        next.source = "x".repeat(MAX_SOURCE - 1024);
        enqueue(&v, next).unwrap();
    }
    assert!(queue_bytes(&v).unwrap() <= MAX_QUEUE_BYTES);
    assert_eq!(
        record::<Job>(&v, "test-job-0").unwrap().unwrap().state,
        JobState::Evicted
    );
}
#[test]
fn learning_capture_excludes_binary_and_system_and_reads_nested_tool_text() {
    let input = json!([{"role":"system","content":"not a learning source"},{"role":"user","content":[{"type":"image","source":{"data":"fake-base64"}},{"type":"tool_result","content":[{"type":"text","text":"nested fixture"}]}]}]);
    let captured = capture_messages(&input);
    assert_eq!(captured.as_array().unwrap().len(), 1);
    assert_eq!(captured[0]["content"], "nested fixture");
    assert!(!captured.to_string().contains("fake-base64"));
    assert_eq!(
        capture_messages(&json!([{"role":"user","content":"x".repeat(MAX_SOURCE+1)}]))["too_large"],
        true
    );
}
#[test]
fn threshold_is_strict_and_missing_scores_never_auto_apply() {
    assert!(confidence(Some(0.99), Some(0.84)).unwrap() <= 0.85);
    assert!(confidence(Some(0.99), Some(0.85)).unwrap() <= 0.85);
    assert!(confidence(Some(0.99), Some(0.86)).unwrap() > 0.85);
    assert_eq!(confidence(Some(0.99), None), None);
    assert_eq!(confidence(Some(f64::NAN), Some(0.99)), None);
    assert_eq!(confidence(Some(1.1), Some(0.99)), None);
}
#[test]
fn eviction_preserves_documents_and_running_jobs_and_discards_only_oldest_turn() {
    let v = vault();
    let mut running = job(0, "turn");
    running.state = JobState::Running;
    store_job(&v, &running).unwrap();
    for i in 1..MAX_JOBS {
        enqueue(&v, job(i, if i == 1 { "document" } else { "turn" })).unwrap();
    }
    assert!(enqueue(&v, job(MAX_JOBS, "turn")).unwrap());
    assert_eq!(
        record::<Job>(&v, "test-job-0").unwrap().unwrap().state,
        JobState::Running
    );
    assert_eq!(
        record::<Job>(&v, "test-job-1").unwrap().unwrap().state,
        JobState::Queued
    );
    let old = record::<Job>(&v, "test-job-2").unwrap().unwrap();
    assert_eq!(old.state, JobState::Evicted);
    assert!(old.source.is_empty());
    assert_eq!(
        v.app_record_count("learning-job-queued").unwrap(),
        MAX_JOBS - 1
    );
    assert_eq!(
        private::<Counters>(&v, "learning:counters")
            .unwrap()
            .evicted,
        1
    );
}
#[test]
fn retention_keeps_in_flight_decisions_and_the_exact_cutoff() {
    let v = vault();
    let now = 2 * MONTH;
    for (id, age, state) in [
        ("fresh", 1, EntryState::Rejected),
        ("boundary", MONTH, EntryState::Rejected),
        ("expired", MONTH + 1, EntryState::Rejected),
        ("applying", MONTH + 1, EntryState::Applying),
        ("rolling_back", MONTH + 1, EntryState::RollingBack),
    ] {
        let mut entry = new_entry(
            "test-job",
            "fixture",
            ("fixture", None),
            "fixture",
            "PROJ",
            None,
            "fixture",
        );
        entry.id = format!("learning:entry:{id}");
        entry.created = now - age;
        entry.updated = entry.created;
        entry.state = state;
        store_entry(&v, &entry).unwrap();
    }
    cleanup(&v, now).unwrap();
    for id in ["fresh", "boundary", "applying", "rolling_back"] {
        assert!(
            v.app_record(&format!("learning:entry:{id}"))
                .unwrap()
                .is_some(),
            "{id}"
        );
    }
    assert!(v.app_record("learning:entry:expired").unwrap().is_none());
}

#[test]
fn expiry_removes_source_then_journal_without_removing_revocation() {
    let v = vault();
    let mut old = job(0, "document");
    old.created = now_ms() - WEEK - 1;
    store_job(&v, &old).unwrap();
    let mut e = new_entry(
        &old.id,
        "fixture",
        ("private ABCDEF", None),
        "ABCDEF",
        "SECRET",
        Some(0.99),
        "fixture",
    );
    e.created = now_ms() - MONTH - 1;
    store_entry(&v, &e).unwrap();
    put(
        &v,
        &block_id(&e.value),
        "learning-block",
        &json!({"created":e.created}),
    )
    .unwrap();
    cleanup(&v, now_ms()).unwrap();
    let expired = record::<Job>(&v, &old.id).unwrap().unwrap();
    assert_eq!(expired.state, JobState::Expired);
    assert!(expired.source.is_empty());
    assert!(v.app_record(&e.id).unwrap().is_none());
    assert!(v.app_record(&block_id(&e.value)).unwrap().is_some());
    assert!(queue_bytes(&v).unwrap() == 0);
    assert!(enqueue(&v, job(0, "document")).unwrap());
    assert_eq!(
        record::<Job>(&v, &old.id).unwrap().unwrap().state,
        JobState::Queued
    );
    let mut done = record::<Job>(&v, &old.id).unwrap().unwrap();
    done.state = JobState::Succeeded;
    done.source.clear();
    store_job(&v, &done).unwrap();
    assert!(!enqueue(&v, job(0, "document")).unwrap());
}
#[test]
fn hallucinations_and_reported_false_positives_do_not_pass() {
    for (kind, value) in [
        ("SECRET", "..."),
        ("DOM", "s1"),
        ("PROJ", "character"),
        ("PROJ", "questions"),
        ("PROJ", "или"),
        ("PROJ", "gemini-3.8-flash"),
        ("IP", "e::"),
        ("IP", "::C"),
        ("IP", "::f"),
        ("PERSON", "96 линий"),
        ("PERSON", "20 рабочих дней"),
        ("PERSON", "2026"),
    ] {
        assert!(
            weak(&Candidate {
                path: None,
                kind: kind.into(),
                value: value.into(),
                confidence: Some(0.99)
            }),
            "{value}"
        );
    }
    let c = Candidate {
        path: None,
        value: "invented".into(),
        kind: "PROJ".into(),
        confidence: Some(0.99),
    };
    assert!(!grounded("real source", &c));
    assert!(!weak(&Candidate {
        path: None,
        value: "ДОГ-КА-2026-118".into(),
        kind: "PERSON".into(),
        confidence: Some(0.99)
    }));
}
#[test]
fn no_turn_capture_retains_completeness_and_legacy_jobs_default_to_unknown() {
    let v = vault();
    let learning = Learning::load(&v).unwrap();
    {
        let mut s = learning.settings.write().unwrap();
        s.analysis.enabled = true;
        s.analysis.provider = "local".into();
    }
    let mut event: Event = serde_json::from_value(json!({
        "id":1,"time_ms":now_ms(),"provider":"openai","connection_id":null,
        "status":200,"outcome":"ok","duration_ms":1,"sent":true,
        "usage":crate::traffic::Usage::default(),"session_id":"no-turn-full"
    }))
    .unwrap();
    assert!(event.turn.is_none());
    let mut messages = json!([{"role":"tool","content":"PID=4242"}]);
    let full = question::capture(&messages).into_input();
    messages.as_array_mut().unwrap().push(json!({
        "role":"tool","content":" ".repeat(MAX_SOURCE)
    }));
    let partial = question::capture(&messages).into_input();
    assert_eq!(full["parts"], partial["parts"]);
    assert_eq!(partial["partial"], true);

    enqueue_event(&v, &learning, &event, Some(&full)).unwrap();
    let read = |id| {
        record::<Job>(&v, &format!("learning:job:turn:{id:020}"))
            .unwrap()
            .unwrap()
    };
    let full = read(1);
    assert!(full.question.is_none());
    assert!(full.source_complete);

    event.id = 2;
    event.session_id = Some("no-turn-partial".into());
    enqueue_event(&v, &learning, &event, Some(&partial)).unwrap();
    let partial = read(2);
    assert!(partial.question.is_none());
    assert!(!partial.source_complete);
    assert_eq!(partial.source, full.source);
    assert_eq!(partial.context, full.context);
    let settings = learning.snapshot();
    let fingerprint = |j: &Job| {
        discovery_fingerprint(
            &settings.analysis,
            &settings.categorization,
            &j.source,
            &j.context,
            j.source_complete,
            &digest(&j.source),
        )
    };
    assert_ne!(fingerprint(&full), fingerprint(&partial));

    let mut stored = serde_json::to_value(&full).unwrap();
    stored.as_object_mut().unwrap().remove("source_complete");
    assert!(
        !serde_json::from_value::<Job>(stored)
            .unwrap()
            .source_complete
    );
}
#[test]
fn completed_turn_is_enqueued_once_and_cancelled_or_disabled_are_skipped() {
    let v = vault();
    let learning = Learning::load(&v).unwrap();
    {
        let mut s = learning.settings.write().unwrap();
        s.analysis.enabled = true;
        s.analysis.provider = "local".into();
    }
    let mut ev:Event=serde_json::from_value(json!({"id":1,"time_ms":now_ms(),"provider":"openai","connection_id":null,"status":200,"outcome":"ok","duration_ms":1,"sent":true,"usage":crate::traffic::Usage::default(),"session_id":"test-session"})).unwrap();
    let one = json!([{"role":"user","content":"project: Cedar Plum"}]);
    ev.request_kind = "session_title".into();
    enqueue_event(&v, &learning, &ev, Some(&one)).unwrap();
    assert_eq!(v.app_record_count("learning-job-queued").unwrap(), 0);
    ev.request_kind = "completion".into();
    enqueue_event(&v, &learning, &ev, Some(&one)).unwrap();
    assert_eq!(v.app_record_count("learning-job-queued").unwrap(), 1);
    ev.id = 2;
    enqueue_event(&v, &learning, &ev, Some(&one)).unwrap();
    assert_eq!(v.app_record_count("learning-job-queued").unwrap(), 1);
    ev.id = 3;
    let with_tool = json!([one[0], {"role":"assistant","content":"Reading the file"},
        {"role":"tool","content":"Budget: 2500"}]);
    enqueue_event(&v, &learning, &ev, Some(&with_tool)).unwrap();
    let delta = record::<Job>(&v, &format!("learning:job:turn:{:020}", ev.id))
        .unwrap()
        .unwrap();
    assert_eq!(delta.source, "Budget: 2500");
    assert!(
        !delta.source_complete,
        "legacy array capture has no completeness proof"
    );
    assert!(!delta.context.contains("Cedar Plum"));
    ev.id = 4;
    ev.outcome = "cancelled".into();
    enqueue_event(
        &v,
        &learning,
        &ev,
        Some(&json!([{"role":"user","content":"new content"}])),
    )
    .unwrap();
    assert_eq!(v.app_record_count("learning-job-queued").unwrap(), 2);
    learning.settings.write().unwrap().analysis.enabled = false;
    ev.outcome = "ok".into();
    enqueue_event(&v, &learning, &ev, Some(&one)).unwrap();
    assert_eq!(v.app_record_count("learning-job-queued").unwrap(), 2);
}

#[test]
fn startup_resolves_interrupted_learning_before_any_worker_tick() {
    check_startup_recovery(false);
    check_startup_recovery(true);
}

fn check_startup_recovery(broken_journal: bool) {
    let vault = vault();
    if broken_journal {
        vault
            .put_app_record(
                "rule-decision:pending:v1",
                "rule-decision-pending",
                b"malformed",
            )
            .unwrap();
    }
    let mut entry = new_entry(
        "fixture-job",
        "fixture",
        ("project BirchFixture", None),
        "BirchFixture",
        "PROJ",
        Some(0.99),
        "fixture",
    );
    entry.state = EntryState::RollingBack;
    let rule = decisions::learning_rule(&entry);
    store_entry(&vault, &entry).unwrap();
    let mut missing = new_entry(
        "other-job",
        "fixture",
        ("project CedarFixture", None),
        "CedarFixture",
        "PROJ",
        Some(0.99),
        "fixture",
    );
    missing.state = EntryState::Applying;
    store_entry(&vault, &missing).unwrap();
    let control = TestControl {
        rules: std::sync::Mutex::new(vec![rule]),
    };
    let st = State::new(
        kaponir_core::Engine::builder([11; 32]).build().unwrap(),
        vault,
        "test",
        Default::default(),
    )
    .unwrap()
    .with_control(Box::new(control));
    assert_eq!(st.recover_decisions().is_err(), broken_journal);
    let saved = |id: &str| {
        st.with_vault(|_, v| record::<Entry>(v, id))
            .unwrap()
            .unwrap()
    };
    assert_eq!(saved(&entry.id).state, EntryState::RolledBack);
    assert!(
        st.with_vault(|_, v| rejected_value(v, &entry.value))
            .unwrap()
    );
    assert_eq!(saved(&missing.id).state, EntryState::Pending);
    assert_eq!(saved(&missing.id).reason, "interrupted_application");
    assert!(st.control.as_ref().unwrap().rules().unwrap()[0].file.rules[0].disabled);
    let response = change_entry(
        &st,
        &entry.id,
        EntryAction::Rollback,
        Action::default(),
        false,
    )
    .unwrap_or_else(|_| panic!("retry must succeed"));
    assert_eq!(response.updated(), 0);
}

#[test]
fn rollback_recovery_only_blocks_a_confirmed_disable() {
    for (disabled, edited, blocked) in [
        (true, false, false),
        (false, true, false),
        (false, true, true),
    ] {
        let v = vault();
        let mut entry = new_entry(
            "job",
            "src",
            ("project BirchFixture", None),
            "BirchFixture",
            "PROJ",
            None,
            "fixture",
        );
        entry.state = EntryState::RollingBack;
        let mut rule = decisions::learning_rule(&entry);
        rule.disabled = disabled;
        rule.case_sensitive = edited;
        let key = block_id(&entry.value);
        if blocked {
            put(&v, &key, "learning-block", &json!({"created":42})).unwrap();
        }
        let before = v.app_record(&key).unwrap();
        store_entry(&v, &entry).unwrap();
        let st = State::new(
            kaponir_core::Engine::builder([11; 32]).build().unwrap(),
            v,
            "test",
            Default::default(),
        )
        .unwrap()
        .with_control(Box::new(TestControl {
            rules: std::sync::Mutex::new(vec![rule]),
        }));
        // Replaying the pre-crash snapshot must not alter a newer disposition.
        reconcile_entry(&st, &mut entry).unwrap();
        st.with_vault(|_, v| {
            assert_eq!(manual_only(v, &entry.value)?, edited);
            assert_eq!(rejected_value(v, &entry.value)?, disabled || blocked);
            if edited {
                assert_eq!(entry.state, EntryState::Pending);
                assert_eq!(v.app_record(&key)?, before);
            } else {
                assert_eq!(entry.state, EntryState::RolledBack);
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(
            st.control.as_ref().unwrap().rules().unwrap()[0].file.rules[0].disabled,
            disabled
        );
    }
}

#[test]
fn a_superseded_rollback_never_touches_the_rule_file() {
    let v = vault();
    let mut entry = new_entry(
        "job",
        "src",
        ("project BirchFixture", None),
        "BirchFixture",
        "PROJ",
        None,
        "fixture",
    );
    entry.state = EntryState::Active;
    store_entry(&v, &entry).unwrap();
    let rule = decisions::learning_rule(&entry);
    let st = State::new(
        kaponir_core::Engine::builder([11; 32]).build().unwrap(),
        v,
        "test",
        Default::default(),
    )
    .unwrap()
    .with_control(Box::new(TestControl {
        rules: std::sync::Mutex::new(vec![rule]),
    }));
    entry.state = EntryState::RollingBack;
    reconcile_entry(&st, &mut entry).unwrap();
    assert_eq!(entry.state, EntryState::Active);
    assert!(!st.control.as_ref().unwrap().rules().unwrap()[0].file.rules[0].disabled);
    assert!(
        !st.with_vault(|_, v| rejected_value(v, &entry.value))
            .unwrap()
    );
}

#[test]
fn legacy_learning_records_recover_and_round_trip_without_new_fields() -> anyhow::Result<()> {
    // Frozen wire format, deliberately independent of current serializers.
    let v = vault();
    v.put_app_record(
        "legacy-turn",
        "learning-job-running",
        br#"{"id":"legacy-turn","kind":"turn","name":"legacy","state":"running",
        "created":1,"updated":2,"source":"retained","context":"","revision":1,
        "attempts":1,"extracted":0,"error":""}"#,
    )?;
    v.put_app_record(
        "legacy-item",
        "learning-entry-pending",
        br#"{"id":"legacy-item","job_id":"legacy-turn","source":"turn","created":1,
        "updated":2,"value":"BirchFixture","quote":"BirchFixture","kind":"PROJ",
        "scope":"team","model":"fixture","classifier":"fixture","state":"pending",
        "reason":"","rule_id":"legacy-id","automatic":false}"#,
    )?;
    for _ in 0..2 {
        Learning::load(&v)?;
        let job = record::<Job>(&v, "legacy-turn")?.unwrap();
        assert_eq!(job.state, JobState::Queued);
        assert_eq!(job.source, "retained");
        assert!(!job.source_complete && job.question.is_none());
        assert_eq!(v.app_record_count("learning-job-running")?, 0);
        assert_eq!(v.app_record_count("learning-job-queued")?, 1);
        let entry = record::<Entry>(&v, "legacy-item")?.unwrap();
        assert_eq!(entry.state, EntryState::Pending);
        assert!(!entry.detached());
        assert!(entry.context_span.is_none() && entry.domain.is_none());
        store_entry(&v, &entry)?;
    }
    Ok(())
}

#[test]
fn a_missing_retention_timestamp_cannot_delete_a_job() -> anyhow::Result<()> {
    let v = vault();
    let j = job(27, "turn");
    store_job(&v, &j)?;
    put(
        &v,
        &format!("meta:{}", j.id),
        "learning-job-meta",
        &json!({"id":j.id,"kind":"turn","state":"queued","updated":1}),
    )?;
    assert!(cleanup(&v, MONTH + 1).is_err());
    assert_eq!(record::<Job>(&v, &j.id)?.unwrap().source, j.source);
    Ok(())
}

#[test]
fn reconcile_learning_across_pages_while_detaching_entries() -> anyhow::Result<()> {
    let v = vault();
    let st = State::new(
        kaponir_core::Engine::builder([11; 32]).build()?,
        v,
        "test",
        Default::default(),
    )?;
    st.with_vault(|_, v| {
        v.transaction(|| {
            for id in 0..513 {
                let value = format!("Fixture{id}");
                let mut e = new_entry("job", "src", (&value, None), &value, "PROJ", None, "test");
                e.state = EntryState::Active;
                store_entry(v, &e)?;
            }
            Ok(())
        })
    })?;
    reconcile_coverage(&st, &[])?;
    reconcile_coverage(&st, &[])?;
    st.with_vault(|_, v| {
        assert_eq!(v.app_record_count("learning-entry-active")?, 0);
        assert_eq!(v.app_record_count("learning-entry-pending")?, 513);
        assert_eq!(v.app_record_count("learning-manual")?, 513);
        Ok(())
    })
}
