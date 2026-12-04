//! Public HTTP contract with synthetic data and a loopback-only provider.
use super::*;
use axum::http::{HeaderMap, StatusCode};

const HOST: &str = "svc.mycompany.ru";
const SHORT: &str = "AN";
const QUERY: &str = "Проверь svc.mycompany.ru и café 🐈";
const CALL: &str = "call_JqPyR82qWnQ5SsKf";
const ITEM: &str = "fc_a163c92e79b83072";

async fn provider(Axs(seen): Axs<Seen>, Json(body): Json<Value>) -> Response {
    seen.lock().unwrap().push(body.clone());
    if body["model"] == "rate-limited" {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({"error":{"message":"fixture busy"}})),
        )
            .into_response();
    }
    let input = &body["input"][0]["content"];
    let text = input
        .as_str()
        .or_else(|| input[0]["text"].as_str())
        .unwrap_or("OK");
    let output = json!([
        {"type":"message","id":"msg_123","role":"assistant","phase":"final_answer","status":"completed",
         "content":[{"type":"output_text","text":text,"annotations":[],"logprobs":[]}]},
        {"type":"function_call","id":ITEM,"call_id":CALL,"name":"read_status","status":"completed",
         "arguments":json!({"текст":text,"example":"a \"b\" and \\ c"}).to_string()}
    ]);
    let response = json!({"id":"resp_123","object":"response","status":"completed","error":null,
        "model":body["model"],"output":output,"usage":{"input_tokens":12,"output_tokens":7},
        "instructions":body.get("instructions"),"tools":body.get("tools")});
    if body["stream"] == true {
        return stream_response(&response, body["model"] == "stream-error");
    }
    Json(response).into_response()
}
async fn setup_responses() -> (String, Seen) {
    let seen = Seen::default();
    let up = spawn(
        Router::new()
            .route("/v1/responses", post(provider))
            .with_state(seen.clone()),
    )
    .await;
    (spawn(kaponir_proxy::router(state(&up, None))).await, seen)
}
#[tokio::test]
async fn stop_phrases_gate_normalized_responses_before_provider() {
    const PHRASE: &str = "garden notebook";
    let seen = Seen::default();
    let up = spawn(
        Router::new()
            .route("/v1/responses", post(provider))
            .with_state(seen.clone()),
    )
    .await;
    let vault = SqliteVault::open_in_memory(&[1; 32]).unwrap();
    vault
        .set_private_setting(
            "proxy:stop-phrases:v1",
            &serde_json::to_vec(&json!({"revision":1,"rules":[
                {"id":"a".repeat(32),"name":"Fixture policy","phrase":PHRASE,"action":"deny","field":"all"}
            ]}))
            .unwrap(),
        )
        .unwrap();
    let st = Arc::new(
        State::new(
            engine(),
            vault,
            "me",
            ProxyConfig {
                openai_upstream: up,
                ..ProxyConfig::default()
            },
        )
        .unwrap(),
    );
    let url = format!("{}/v1/responses", spawn(kaponir_proxy::router(st)).await);
    let fixtures = [
        json!({"model":"m","input":PHRASE}),
        json!({"model":"m","input":[{"role":"user","content":[{"type":"input_text","text":PHRASE}]}]}),
        json!({"model":"m","input":"Check the weather","instructions":PHRASE}),
        json!({"model":"m","input":[
            {"role":"user","content":"Make a note"},
            {"type":"function_call","call_id":"call_safe","name":"write_note",
             "arguments":json!({"note":PHRASE}).to_string()}
        ]}),
        json!({"model":"m","input":[
            {"role":"user","content":"Read a note"},
            {"type":"function_call","call_id":"call_safe","name":"read_note","arguments":"{}"},
            {"type":"function_call_output","call_id":"call_safe","output":PHRASE}
        ]}),
    ];
    for input in fixtures {
        let r = post_json(url.clone(), &input, &[]).await;
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
        let request_id = r.headers()["x-request-id"].to_str().unwrap().to_owned();
        assert!(!request_id.is_empty());
        let error: Value = r.json().await.unwrap();
        assert_eq!(error["request_id"], request_id);
        assert_eq!(error["error"]["type"], "permission_error");
        assert_eq!(error["error"]["code"], "policy_blocked");
        assert!(!error.to_string().contains(PHRASE));
        assert!(
            seen.lock().unwrap().is_empty(),
            "denied input reached the provider"
        );
    }

    let r = post_json(url, &json!({"model":"m","input":"Check the weather"}), &[]).await;
    assert_eq!(r.status(), StatusCode::OK);
    let response: Value = r.json().await.unwrap();
    assert_eq!(
        response["output"][0]["content"][0]["text"],
        "Check the weather"
    );
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0]["input"][0]["content"], "Check the weather");
}

fn tool() -> Value {
    json!({"type":"function","name":"read_status","description":format!("Checks {HOST}"),
        "parameters":{"type":"object","properties":{
            "domain":{"type":"string","description":format!("Name: {HOST}")},"password":{"type":"string","enum":[SHORT]}
        },"required":["domain","password"],"additionalProperties":false},"strict":true})
}
#[tokio::test]
async fn native_json_two_turns_preserve_tools_and_support_incidental_fragments_inside_real_tokens()
{
    let (base, seen) = setup_responses().await;
    let url = format!("{base}/v1/responses");
    let initial = json!({"model":"oai-api/gpt-6.2-sol","input":QUERY,"instructions":format!("Check {HOST}"),"tools":[tool()]});
    let r = post_json(url.clone(), &initial, &[]).await;
    let status = r.status();
    let first: Value = r.json().await.unwrap();
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["instructions"], format!("Check {HOST}"));
    assert_eq!(
        first["tools"][0]["parameters"]["properties"]["password"]["enum"][0],
        SHORT
    );
    assert_eq!(first["output"][0]["content"][0]["text"], QUERY);
    let args: Value =
        serde_json::from_str(first["output"][1]["arguments"].as_str().unwrap()).unwrap();
    assert_eq!(args["текст"], QUERY);
    let next = json!({"model":"oai-api/gpt-6.2-sol","input":[
        {"role":"user","content":[{"type":"input_text","text":QUERY}]},first["output"][0],first["output"][1],
        {"type":"function_call_output","call_id":CALL,"output":[{"type":"input_text","text":
            json!({"password":SHORT,"domain":HOST}).to_string()}]},{"role":"user","content":"Дальше?"}],"tools":[tool()]});
    let r = post_json(url, &next, &[]).await;
    let status = r.status();
    let result: Value = r.json().await.unwrap();
    assert_eq!(status, 200, "{result}");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    for req in seen.iter() {
        assert_eq!(req["store"], false);
        assert!(req.get("messages").is_none() && req.get("system").is_none());
        assert!(!req.to_string().contains(HOST));
        assert!(
            req["tools"][0]["parameters"]["properties"]["password"]["enum"][0]
                .as_str()
                .unwrap()
                .starts_with("ANON_")
        );
    }
    assert_eq!(seen[1]["input"][2]["call_id"], CALL);
    assert_eq!(seen[1]["input"][2]["id"], ITEM);
    assert_eq!(seen[1]["input"][3]["call_id"], CALL);
    assert_eq!(seen[1]["input"][1]["phase"], "final_answer");
    assert_eq!(
        seen[0]["input"][0]["content"],
        seen[1]["input"][0]["content"][0]["text"]
    );
}
#[tokio::test]
async fn unsupported_state_and_payloads_do_not_contact_upstream() {
    let (base, seen) = setup_responses().await;
    let url = format!("{base}/v1/responses");
    let tests = [
        json!({"store":true}),
        json!({"background":true}),
        json!({"previous_response_id":"resp_123"}),
        json!({"conversation":"conv_fixture"}),
        json!({"tools":[{"type":"web_search"}]}),
        json!({"metadata":{"department":"fixture"}}),
        json!({"prompt":{"id":"template_fixture"}}),
        json!({"input":[{"type":"item_reference","id":"msg_123"}]}),
        json!({"input":[{"type":"reasoning","encrypted_content":"fixture opaque"}]}),
        json!({"input":[{"role":"user","content":[{"type":"input_file","file_id":"fixture"}]}]}),
        json!({"input":[{"role":"user","content":[{"type":"input_image","image_url":"https://example.invalid/x"}]}]}),
        json!({"input":[{"role":"user","content":"test","unknown":"fixture"}]}),
        json!({"tools":[{"type":"function","name":"lookup","parameters":{"$ref":"https://example.invalid/x"}}]}),
        json!({"text":{"format":{"type":"json_schema","schema":{"type":"object"}}}}),
    ];
    for options in tests {
        let mut b = json!({"model":"m","input":"Check the status"});
        b.as_object_mut()
            .unwrap()
            .extend(options.as_object().unwrap().clone());
        assert_eq!(post_json(url.clone(), &b, &[]).await.status(), 400, "{b}");
    }
    assert!(seen.lock().unwrap().is_empty());
    let r = post_json(url, &json!({"model":"rate-limited","input":"Status?"}), &[]).await;
    assert_eq!(r.status(), 429);
    assert_eq!(
        r.json::<Value>().await.unwrap()["error"]["message"],
        "fixture busy"
    );
}

#[tokio::test]
async fn structural_routes_keep_ordinary_headers_and_reject_policy_conflicts() {
    use kaponir_core::{
        Scope,
        rules::{Rule, RuleAction, RuleFile, ScopedRules},
    };
    let seen: Arc<Mutex<Vec<(String, String)>>> = Default::default();
    let received = seen.clone();
    let up = spawn(Router::new().route(
        "/v1/responses",
        post(move |h: HeaderMap, Json(body): Json<Value>| {
            let received = received.clone();
            async move {
                let get = |key: &str| {
                    h.get(key)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default()
                        .to_owned()
                };
                received
                    .lock()
                    .unwrap()
                    .push((get("openai-organization"), get("openai-project")));
                provider(Axs(Seen::default()), Json(body)).await
            }
        }),
    ))
    .await;
    let st = state(&up, Some("local-access"));
    let mut build = Engine::builder([9; 32]);
    for r in kaponir_recognizers::builtin() {
        build = build.recognizer(r);
    }
    let restricted = "proj_restricted_fixture";
    let rule = Rule {
        id: "fixture-project".into(),
        value: Some(restricted.into()),
        kind: "PROJ".into(),
        enforced: true,
        action: RuleAction::Mask,
        ..Default::default()
    };
    let recognizer = kaponir_recognizers::RulesRecognizer::new(&[ScopedRules {
        scope: Scope::Global,
        file: RuleFile {
            rules: vec![rule],
            ..Default::default()
        },
    }])
    .unwrap();
    st.replace_engine(build.recognizer(Box::new(recognizer)).build().unwrap());
    let base = spawn(kaponir_proxy::router(st)).await;
    let direct = format!("{base}/v1/responses");
    let c = reqwest::Client::new();
    let org = "org-MoP39gY5mD2Gs";
    let project = "proj_KoC28dH5nX7UsPzL";
    let post = |url: &str, p: &str, j: &Value| {
        c.post(url)
            .json(j)
            .bearer_auth("fixture-caller")
            .header("x-kaponir-token", "local-access")
            .header("x-kaponir-session", "fixture")
            .header("openai-organization", org)
            .header("openai-project", p)
            .send()
    };
    let seed = json!({"model":"m","input":"Status?"});
    assert_eq!(
        post(&direct, restricted, &seed).await.unwrap().status(),
        422
    );
    assert!(seen.lock().unwrap().is_empty());
    let r = post(&direct, project, &seed).await.unwrap();
    assert_eq!(r.status(), 200);
    let an: Value = r.json().await.unwrap();
    let replay = json!({"model":"m","input":[{"role":"user","content":"Status?"},an["output"][1],
        {"type":"function_call_output","call_id":CALL,"output":"OK"}]});
    assert_eq!(
        post(&direct, "proj_public_other", &replay)
            .await
            .unwrap()
            .status(),
        422
    );
    assert_eq!(post(&direct, project, &replay).await.unwrap().status(), 200);
    assert_eq!(
        *seen.lock().unwrap(),
        vec![(org.to_owned(), project.to_owned()); 2]
    );
    let p=add_connection(&c,&base,json!({"kind":"openai","name":"managed","base_url":up,"api_key":"fixture-managed","models":["m"]})).await;
    let managed = format!("{base}/p/{}/v1/responses", p["id"].as_str().unwrap());
    assert_eq!(
        post(&managed, restricted, &seed).await.unwrap().status(),
        200
    );
    assert_eq!(
        post(&managed, "proj_irrelevant", &replay)
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        &seen.lock().unwrap()[2..],
        &vec![(String::new(), String::new()); 2]
    );
}

// Keep application-level fragments and HTTP byte fragmentation distinct.
fn stream_response(response: &Value, bad: bool) -> Response {
    let msg = &response["output"][0];
    let call = &response["output"][1];
    let text = msg["content"][0]["text"].as_str().unwrap();
    let args = call["arguments"].as_str().unwrap();
    let mut events = String::new();
    let mut sequence = 0;
    let mut push = |name: &str, mut value: Value| {
        value["type"] = json!(name);
        value["sequence_number"] = json!(sequence);
        sequence += 1;
        events.push_str(&format!("event: {name}\ndata: {value}\n\n"));
    };
    push(
        "response.created",
        json!({"response":{"id":"resp_123","status":"in_progress","output":[]}}),
    );
    let mut initial = call.clone();
    initial["arguments"] = json!("");
    push(
        "response.output_item.added",
        json!({"output_index":1,"item":initial}),
    );
    let mut text_chunks = chunks(text, 3).into_iter();
    let mut args_chunks = chunks(args, 5).into_iter();
    loop {
        let (t, a) = (text_chunks.next(), args_chunks.next());
        if t.is_none() && a.is_none() {
            break;
        }
        if let Some(t) = t {
            push(
                "response.output_text.delta",
                json!({"item_id":"msg_123","output_index":0,"content_index":0,"delta":t}),
            );
        }
        if let Some(a) = a {
            push(
                "response.function_call_arguments.delta",
                json!({"item_id":ITEM,"output_index":1,"delta":a}),
            );
        }
    }
    push(
        "response.output_text.done",
        json!({"item_id":"msg_123","output_index":0,"content_index":0,"text":text}),
    );
    push(
        "response.content_part.done",
        json!({"item_id":"msg_123","output_index":0,"content_index":0,"part":msg["content"][0]}),
    );
    push(
        "response.function_call_arguments.done",
        json!({"item_id":ITEM,"output_index":1,"arguments":args}),
    );
    push(
        "response.output_item.done",
        json!({"output_index":1,"item":call}),
    );
    if bad {
        push(
            "response.failed",
            json!({"response":{"id":"resp_123","status":"failed",
            "error":{"code":"server_error","message":"fixture upstream failure"}}}),
        );
    } else {
        push("response.completed", json!({"response":response}));
    }
    sse_response(events)
}

#[tokio::test]
async fn sse_restores_interleaved_text_and_function_deltas_without_fabricating_success() {
    let (base, _) = setup_responses().await;
    for mode in ["stream-ok", "stream-error"] {
        let text = format!("{QUERY} AN");
        let r = post_json(
            format!("{base}/v1/responses"),
            &json!({"model":mode,"input":text,"stream":true}),
            &[],
        )
        .await;
        assert_eq!(r.status(), 200);
        let raw = r.text().await.unwrap();
        let (mut answer, mut arguments, mut completed, mut failed) =
            (String::new(), String::new(), false, false);
        for (i, event) in SseParser::default()
            .push(raw.as_bytes())
            .into_iter()
            .enumerate()
        {
            let v: Value = serde_json::from_str(&event.data).unwrap();
            assert_eq!(v["sequence_number"], i);
            match event.event.as_deref().unwrap() {
                "response.output_text.delta" => answer += v["delta"].as_str().unwrap(),
                "response.function_call_arguments.delta" => {
                    arguments += v["delta"].as_str().unwrap()
                }
                "response.output_text.done" => assert_eq!(v["text"], text),
                "response.content_part.done" => assert_eq!(v["part"]["text"], text),
                "response.function_call_arguments.done" => assert_eq!(v["arguments"], arguments),
                "response.output_item.done" => assert_eq!(v["item"]["arguments"], arguments),
                "response.completed" => {
                    completed = true;
                    assert_eq!(v["response"]["output"][0]["content"][0]["text"], text);
                }
                "response.failed" => {
                    failed = true;
                    assert_eq!(v["response"]["status"], "failed");
                }
                _ => {}
            }
        }
        assert_eq!(answer, text);
        assert_eq!(
            serde_json::from_str::<Value>(&arguments).unwrap()["текст"],
            text
        );
        assert_eq!(completed, mode == "stream-ok");
        assert_eq!(failed, !completed);
    }
}

#[tokio::test]
async fn disconnect_cancels_upstream_sse() {
    use axum::body::{Body, Bytes};
    use std::time::Duration;
    use tokio::sync::Notify;
    struct Guard(Arc<Notify>);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.notify_one();
        }
    }
    let closed = Arc::new(Notify::new());
    let c = closed.clone();
    let up=spawn(Router::new().route("/v1/responses",post(move ||{
        let c=c.clone();
        async move{
            let stream=futures_util::stream::unfold((Guard(c),0),|(guard,i)|async move{
                if i>0{tokio::time::sleep(Duration::from_millis(15)).await;}
                let value=json!({"type":"response.output_text.delta","item_id":"msg_1","output_index":0,
                    "content_index":0,"sequence_number":i,"delta":"x".repeat(2048)});
                let wire=Bytes::from(format!("event: response.output_text.delta\ndata: {value}\n\n"));
                Some((Ok::<_,std::convert::Infallible>(wire),(guard,i+1)))
            });
            Response::builder().header("content-type","text/event-stream").body(Body::from_stream(stream)).unwrap()
        }
    }))).await;
    let base = spawn(kaponir_proxy::router(state(&up, None))).await;
    let mut r = post_json(
        format!("{base}/v1/responses"),
        &json!({"model":"m","input":"Hello","stream":true}),
        &[],
    )
    .await;
    assert!(r.chunk().await.unwrap().is_some());
    drop(r);
    tokio::time::timeout(Duration::from_secs(4), closed.notified())
        .await
        .expect("upstream should disconnect promptly");
}

#[tokio::test]
async fn exact_cache_hits_keep_provenance_and_protection_for_short_recognized_values() {
    let (base, seen) = setup_responses().await;
    let url = format!("{base}/v1/responses");
    let original = json!({"model":"m","input":"password: 'q7'"});
    // The second identical call keeps this exact block warm after new credential discovery.
    for _ in 0..2 {
        assert_eq!(post_json(url.clone(), &original, &[]).await.status(), 200);
    }
    let check = json!({"model":"m","input":original["input"],"tools":[{"type":"function","name":"lookup",
        "parameters":{"type":"object","properties":{"refq7label":{"type":"number"}}}}]});
    assert_eq!(post_json(url, &check, &[]).await.status(), 422);
    let sent = seen.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert!(sent.iter().all(|b| !b.to_string().contains("q7")));
}

#[tokio::test]
async fn newly_confirmed_password_rechecks_earlier_cached_text() {
    let (base, seen) = setup_responses().await;
    let url = format!("{base}/v1/responses");
    let fixture = "forestpine99";
    let seed = json!({"model":"m","instructions":format!("Check {fixture}"),
        "input":[{"role":"user","content":format!("Does {fixture} need attention?")}]});
    assert_eq!(post_json(url.clone(), &seed, &[]).await.status(), 200);
    let with_password = json!({"model":"m","instructions":seed["instructions"],"input":[seed["input"][0],
        {"type":"function_call","call_id":"call_short","name":"lookup",
         "arguments":json!({"password":fixture}).to_string()}]});
    assert_eq!(
        post_json(url.clone(), &with_password, &[]).await.status(),
        200
    );
    assert_eq!(post_json(url, &seed, &[]).await.status(), 200);
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .skip(1)
            .all(|b| !b.to_string().contains(fixture))
    );
}

#[tokio::test]
async fn allowed_429_retry_keeps_ordinary_message_id_but_not_a_recipient_bound_call() {
    let calls: Arc<Mutex<Vec<String>>> = Default::default();
    let reject: Arc<Mutex<Option<String>>> = Default::default();
    let (s, x) = (calls.clone(), reject.clone());
    let up = spawn(Router::new().route(
        "/v1/responses",
        post(move |h: HeaderMap, Json(body): Json<Value>| {
            let (s, x) = (s.clone(), x.clone());
            async move {
                let key = h["authorization"].to_str().unwrap().to_owned();
                s.lock().unwrap().push(key.clone());
                if x.lock().unwrap().as_deref() == Some(key.as_str()) {
                    return (
                        StatusCode::TOO_MANY_REQUESTS,
                        Json(json!({"error":{"message":"fixture busy"}})),
                    )
                        .into_response();
                }
                provider(Axs(Seen::default()), Json(body)).await
            }
        }),
    ))
    .await;
    let base = spawn(kaponir_proxy::router(state(&up, Some("local-access")))).await;
    let c = reqwest::Client::new();
    for k in ["fixture-a", "fixture-b"] {
        add_connection(
            &c,
            &base,
            json!({"kind":"openai","name":k,"base_url":up,
            "api_key":k,"retry_on_429":true,"pool":true,"models":["m"]}),
        )
        .await;
    }
    let url = format!("{base}/v1/responses");
    let h = [
        ("x-kaponir-token", "local-access"),
        ("x-kaponir-session", "fixture"),
    ];
    let seed = json!({"model":"m","input":"Hello"});
    let issued: Value = post_json(url.clone(), &seed, &h)
        .await
        .json()
        .await
        .unwrap();
    let first = calls.lock().unwrap().last().unwrap().clone();
    *reject.lock().unwrap() = Some(first.clone());
    calls.lock().unwrap().clear();
    let replay = json!({"model":"m","input":[{"role":"user","content":"Hello"},issued["output"][0],
        {"role":"user","content":"Continue"}]});
    assert_eq!(post_json(url.clone(), &replay, &h).await.status(), 200);
    {
        let received = calls.lock().unwrap();
        assert_eq!(received.len(), 2);
        assert_eq!(received[0], first);
        assert_ne!(received[0], received[1]);
    }
    *reject.lock().unwrap() = None;
    let fresh: Value = post_json(url.clone(), &seed, &h)
        .await
        .json()
        .await
        .unwrap();
    let origin = calls.lock().unwrap().last().unwrap().clone();
    *reject.lock().unwrap() = Some(origin.clone());
    calls.lock().unwrap().clear();
    let tool_replay = json!({"model":"m","input":[{"role":"user","content":"Hello"},fresh["output"][1],
        {"type":"function_call_output","call_id":CALL,"output":"OK"}]});
    assert_eq!(post_json(url, &tool_replay, &h).await.status(), 429);
    assert_eq!(*calls.lock().unwrap(), vec![origin]);
}
