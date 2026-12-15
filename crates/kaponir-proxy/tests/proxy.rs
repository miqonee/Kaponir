//! Сквозные тесты: клиент → kaponir-proxy → имитация провайдера. Провайдер возвращает то, что
//! получил, нарезанным на мелкие чанки — так проверяется, что секреты до него не доходят,
//! а клиент получает оригиналы, в том числе в аргументах инструментов.

#[path = "proxy/chat_commands.rs"]
mod chat_commands;
#[path = "proxy/mock_provider.rs"]
mod mock_provider;
#[path = "proxy/responses.rs"]
mod responses;

use axum::Router;
use axum::extract::{Json, State as Axs};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use kaponir_core::{Engine, Lexicon};
use kaponir_proxy::sse::SseParser;
use kaponir_proxy::{ProxyConfig, State};
use kaponir_vault::SqliteVault;
use mock_provider::{chunks, last_user_text, mock_anthropic, mock_openai, sse_response};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

type Seen = Arc<Mutex<Vec<Value>>>;

const ORIGINAL: &str = "deploy /home/mgoloshanov/zorgbilling/k8s\npassword: 'p\"a\\ss'\nhost harbor.infra.mycompany.ru\nsee C:\\Users\\ivanov\\zorgproj\\main.rs\nnote password: InlineS3cret!; done\n";
const LEAKS: &[&str] = &[
    "mgoloshanov",
    "zorgbilling",
    "p\\\"a",
    "mycompany",
    "ivanov",
    "zorgproj",
    "InlineS3cret!",
];

fn engine() -> Engine {
    let mut b = Engine::builder([9; 32]);
    for id in ["lang-en", "domain-tech", "domain-web"] {
        b = b.pack(kaponir_packs::builtin(id).unwrap());
    }
    for r in kaponir_recognizers::builtin() {
        b = b.recognizer(r);
    }
    let mut lex = Lexicon::default();
    lex.corp_domains.insert("mycompany.ru".into());
    b.lexicon(&lex).build().unwrap()
}

fn state(up: &str, token: Option<&str>) -> Arc<State> {
    let cfg = ProxyConfig {
        anthropic_upstream: up.into(),
        openai_upstream: up.into(),
        api_token: token.map(Into::into),
        ..ProxyConfig::default()
    };
    Arc::new(
        State::new(
            engine(),
            SqliteVault::open_in_memory(&[1; 32]).unwrap(),
            "me",
            cfg,
        )
        .unwrap(),
    )
}

async fn spawn(router: Router) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, router).await.unwrap() });
    format!("http://{addr}")
}

#[tokio::test]
async fn disabled_dataset_preserves_examples_and_receipt_retention() {
    let st = state("http://127.0.0.1", None);
    st.with_vault(|_, vault| {
        vault.put_app_record("feedback/old", "dataset-example", br#"{"created":0}"#)?;
        vault.put_app_record("collection:expired", "dataset-collection", br#"{"created":0}"#)?;
        vault.put_app_record("collection:recent", "dataset-collection", &serde_json::to_vec(&json!({
            "created": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis()
        }))?)?;
        Ok(())
    }).unwrap();
    let _router = kaponir_proxy::router(st.clone());
    st.with_vault(|_, vault| {
        assert!(vault.app_record("feedback/old")?.is_some());
        assert!(vault.app_record("collection:recent")?.is_some());
        assert!(vault.app_record("collection:expired")?.is_none());
        Ok(())
    })
    .unwrap();
}

#[tokio::test]
async fn dataset_admin_requires_a_token_and_editable_control() {
    let base = spawn(kaponir_proxy::router(state(
        "http://127.0.0.1",
        Some("fixture-token"),
    )))
    .await;
    let client = reqwest::Client::new();
    let url = format!("{base}/api/v1/ui/admin/dataset");
    let update = || client.put(&url).json(&json!({"enabled":true}));
    assert_eq!(update().send().await.unwrap().status(), 401);
    let token = "fixture-token";
    assert_eq!(
        update().bearer_auth(token).send().await.unwrap().status(),
        403
    );
    let settings: Value = client
        .get(url)
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(settings["enabled"], false);
}

async fn setup(token: Option<&str>) -> (String, Seen) {
    let seen: Seen = Seen::default();
    let up = spawn(
        Router::new()
            .route("/v1/messages", post(mock_anthropic))
            .route("/v1/chat/completions", post(mock_openai))
            .with_state(seen.clone()),
    )
    .await;
    let proxy = spawn(kaponir_proxy::router(state(&up, token))).await;
    (proxy, seen)
}

async fn post_json(url: String, body: &Value, headers: &[(&str, &str)]) -> reqwest::Response {
    let mut req = reqwest::Client::new()
        .post(url)
        .header("content-type", "application/json")
        .body(body.to_string());
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    req.send().await.unwrap()
}

fn assert_no_leaks(sent: &Value) {
    let s = sent.to_string();
    for leak in LEAKS {
        assert!(!s.contains(leak), "`{leak}` reached the provider: {s}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn anthropic_stream_and_session_memory() {
    let (proxy, seen) = setup(None).await;
    let body = json!({"model": "m", "max_tokens": 10, "stream": true, "system": "be brief",
                      "messages": [{"role": "user", "content": ORIGINAL}]});
    let resp = post_json(format!("{proxy}/v1/messages"), &body, &[("x-api-key", "k")]).await;
    assert_eq!(resp.status(), 200);
    let raw = resp.text().await.unwrap();
    let (mut text, mut args, mut thinking) = (String::new(), String::new(), String::new());
    for e in SseParser::default().push(raw.as_bytes()) {
        let v: Value = serde_json::from_str(&e.data).unwrap();
        if v["type"] == "content_block_delta" {
            match v["delta"]["type"].as_str().unwrap() {
                "text_delta" => text += v["delta"]["text"].as_str().unwrap(),
                "input_json_delta" => args += v["delta"]["partial_json"].as_str().unwrap(),
                "thinking_delta" => thinking += v["delta"]["thinking"].as_str().unwrap(),
                _ => {}
            }
        }
    }
    assert_eq!(text, ORIGINAL);
    let args: Value = serde_json::from_str(&args).expect("tool input stays valid JSON");
    assert_eq!(args["cmd"], ORIGINAL);
    let snapshot = traffic_snapshot(&proxy, 1).await;
    assert_eq!(snapshot["traffic"]["events"][0]["outcome"], "ok");
    assert_eq!(
        thinking, "ANON_PROJ_1",
        "thinking is signed and must pass unchanged"
    );

    let first = seen.lock().unwrap()[0].clone();
    assert_no_leaks(&first);
    assert_eq!(first["system"], "be brief");

    // Второй ход: восстановленный ответ в истории и упоминание в прозе, которое детекторы
    // сами не ловят, — оба маскируются по памяти сессии.
    let body2 = json!({"model": "m", "max_tokens": 10, "system": "be brief", "messages": [
        {"role": "user", "content": ORIGINAL},
        {"role": "assistant", "content": [{"type": "text", "text": text}, {"type": "tool_use", "id": "t1", "name": "bash", "input": args}]},
        {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "zorgbilling ok"}]},
        {"role": "user", "content": "is zorgbilling healthy? ask ivanov"}
    ]});
    let resp = post_json(
        format!("{proxy}/v1/messages"),
        &body2,
        &[("x-api-key", "k")],
    )
    .await;
    let out: Value = resp.json_or_panic().await;
    let second = seen.lock().unwrap()[1].clone();
    assert_no_leaks(&second);
    assert_eq!(
        second["messages"][0], first["messages"][0],
        "history prefix must stay byte-stable for prompt caching"
    );
    assert_eq!(
        out["content"][0]["text"],
        "is zorgbilling healthy? ask ivanov"
    );
    assert_eq!(
        out["content"][1]["input"]["cmd"],
        "is zorgbilling healthy? ask ivanov"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn openai_stream_and_buffered() {
    let (proxy, seen) = setup(None).await;
    for stream in [true, false] {
        let body = json!({"model": "m", "stream": stream, "messages": [
            {"role": "system", "content": "sys"}, {"role": "user", "content": ORIGINAL}]});
        let resp = post_json(
            format!("{proxy}/v1/chat/completions"),
            &body,
            &[("authorization", "Bearer k")],
        )
        .await;
        assert_eq!(resp.status(), 200);
        let (text, args) = if stream {
            let raw = resp.text().await.unwrap();
            let (mut text, mut args, mut reasoning) = (String::new(), String::new(), String::new());
            let mut done = false;
            for e in SseParser::default().push(raw.as_bytes()) {
                if e.data == "[DONE]" {
                    done = true;
                    continue;
                }
                let v: Value = serde_json::from_str(&e.data).unwrap();
                let d = &v["choices"][0]["delta"];
                text += d["content"].as_str().unwrap_or_default();
                reasoning += d["reasoning_content"].as_str().unwrap_or_default();
                if let Some(a) = d
                    .pointer("/tool_calls/0/function/arguments")
                    .and_then(Value::as_str)
                {
                    args += a;
                }
            }
            assert!(done);
            assert_eq!(reasoning, ORIGINAL, "reasoning_content is restored too");
            let snapshot = traffic_snapshot(&proxy, 1).await;
            assert_eq!(snapshot["traffic"]["events"][0]["outcome"], "ok");
            (text, args)
        } else {
            let v: Value = resp.json_or_panic().await;
            let m = &v["choices"][0]["message"];
            (
                m["content"].as_str().unwrap().to_string(),
                m["tool_calls"][0]["function"]["arguments"]
                    .as_str()
                    .unwrap()
                    .to_string(),
            )
        };
        assert_eq!(text, ORIGINAL, "stream={stream}");
        let args: Value = serde_json::from_str(&args).expect("arguments stay valid JSON");
        assert_eq!(args["cmd"], ORIGINAL, "stream={stream}");
    }
    let sent = seen.lock().unwrap().clone();
    for s in &sent {
        assert_no_leaks(s);
        assert_eq!(s["messages"][0]["content"], "sys");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn sidecar_api_with_token() {
    let (proxy, _) = setup(Some("t0ken")).await;
    let req = json!({"text": ORIGINAL, "session": "gw-1"});
    let denied = post_json(format!("{proxy}/api/v1/anonymize"), &req, &[]).await;
    assert_eq!(denied.status(), 401);
    let denied = post_json(
        format!("{proxy}/v1/messages"),
        &json!({"messages": []}),
        &[],
    )
    .await;
    assert_eq!(denied.status(), 401);

    let auth = [("authorization", "Bearer t0ken")];
    let m: Value = post_json(format!("{proxy}/api/v1/anonymize"), &req, &auth)
        .await
        .json_or_panic()
        .await;
    let masked = m["text"].as_str().unwrap().to_string();
    for leak in LEAKS {
        assert!(
            !masked.contains(&leak.replace("\\\"", "\"")),
            "{leak} in {masked}"
        );
    }

    let r: Value = post_json(
        format!("{proxy}/api/v1/deanonymize"),
        &json!({"text": masked, "session": "gw-1"}),
        &auth,
    )
    .await
    .json_or_panic()
    .await;
    assert_eq!(r["text"], ORIGINAL);

    // Потоковое восстановление чанками по 4 символа.
    let mut out = String::new();
    let parts = chunks(&masked, 4);
    for (i, c) in parts.iter().enumerate() {
        let done = i + 1 == parts.len();
        let body = json!({"session": "gw-1", "stream": "s1", "chunk": c, "done": done});
        let v: Value = post_json(format!("{proxy}/api/v1/deanonymize/stream"), &body, &auth)
            .await
            .json_or_panic()
            .await;
        out += v["text"].as_str().unwrap();
    }
    assert_eq!(out, ORIGINAL);
}

trait JsonOrPanic {
    async fn json_or_panic(self) -> Value;
}

impl JsonOrPanic for reqwest::Response {
    async fn json_or_panic(self) -> Value {
        let status = self.status();
        let text = self.text().await.unwrap();
        assert!(status.is_success(), "{status}: {text}");
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}"))
    }
}

async fn traffic_snapshot(base: &str, requests: u64) -> Value {
    for _ in 0..50 {
        let response = reqwest::get(format!("{base}/api/v1/metrics"))
            .await
            .unwrap();
        let value: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
        if value["traffic"]["total"]["requests"].as_u64() == Some(requests)
            && value["traffic"]["in_flight"] == 0
        {
            return value;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("traffic did not settle");
}

#[tokio::test(flavor = "multi_thread")]
async fn dashboard_counts_cached_proxy_traffic_and_excludes_manual_operations() {
    let (proxy, _) = setup(None).await;
    for path in ["/api/v1/anonymize", "/api/v1/ui/mask"] {
        let result = post_json(
            format!("{proxy}{path}"),
            &json!({"text":ORIGINAL,"session":"lab"}),
            &[],
        )
        .await;
        assert_eq!(result.status(), 200);
        result.bytes().await.unwrap();
    }
    assert_eq!(
        traffic_snapshot(&proxy, 0).await["traffic"]["total"]["usage"]["replacements"],
        0
    );
    let request =
        json!({"model":"m","stream":false,"messages":[{"role":"user","content":ORIGINAL}]});
    let mut replacements = 0;
    for index in 1..=2 {
        let result = post_json(
            format!("{proxy}/v1/chat/completions"),
            &request,
            &[("x-kaponir-session", "cached")],
        )
        .await;
        assert_eq!(result.status(), 200);
        result.bytes().await.unwrap();
        let m = traffic_snapshot(&proxy, index).await;
        let current = m["traffic"]["total"]["usage"]["replacements"]
            .as_u64()
            .unwrap();
        if index == 1 {
            replacements = current;
            assert!(replacements > 0);
        }
        assert_eq!(current, replacements);
        assert_eq!(
            m["traffic"]["total"]["usage"]["cached_replacements"]
                .as_u64()
                .unwrap(),
            replacements * (index - 1)
        );
        assert!(m["traffic"]["total"]["usage"]["restored"].as_u64().unwrap() > 0);
        let categories: u64 = m["traffic"]["total"]["usage"]["categories"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_u64().unwrap())
            .sum();
        assert_eq!(categories, current);
        let wire = m["traffic"].to_string();
        for secret in LEAKS {
            assert!(!wire.contains(secret));
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn streaming_traffic_includes_restoration_and_bad_requests_are_blocked() {
    let (proxy, _) = setup(None).await;
    let request =
        json!({"model":"m","stream":true,"messages":[{"role":"user","content":ORIGINAL}]});
    let result = post_json(format!("{proxy}/v1/chat/completions"), &request, &[]).await;
    assert_eq!(result.status(), 200);
    result.bytes().await.unwrap();
    let m = traffic_snapshot(&proxy, 1).await;
    assert_eq!(m["traffic"]["events"][0]["outcome"], "ok");
    assert!(m["traffic"]["total"]["usage"]["restored"].as_u64().unwrap() > 0);
    let result = reqwest::Client::new()
        .post(format!("{proxy}/v1/chat/completions"))
        .body("not-json")
        .send()
        .await
        .unwrap();
    assert_eq!(result.status(), 400);
    result.bytes().await.unwrap();
    let m = traffic_snapshot(&proxy, 2).await;
    assert_eq!(m["traffic"]["total"]["blocked"], 1);
    assert_eq!(m["traffic"]["total"]["errors"], 1);
}

#[tokio::test]
async fn sse_client_close_after_final_event_is_not_a_cancellation() {
    use axum::body::{Body, Bytes};
    use futures_util::{StreamExt, stream};

    // Keep the upstream HTTP body open. The client stops reading at the SSE
    // event, so the proxy cannot use transport EOF to classify the request.
    async fn provider(Json(body): Json<Value>) -> Response {
        let data = match body["model"].as_str().unwrap() {
            "done" => "[DONE]",
            "stop" => r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
            "tool" => r#"{"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#,
            "both" => {
                r#"{"choices":[{"index":1,"finish_reason":"stop"},{"index":0,"finish_reason":"stop"}]}"#
            }
            "duplicate" => {
                r#"{"choices":[{"index":0,"finish_reason":"stop"},{"index":0,"finish_reason":"stop"}]}"#
            }
            "partial" => r#"{"choices":[{"delta":{"content":"[DONE]"},"finish_reason":null}]}"#,
            "delta" => r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"}}"#,
            "message" => r#"{"type":"message_stop"}"#,
            "block" => r#"{"type":"content_block_stop","index":0}"#,
            "response" => r#"{"type":"response.completed","response":{"status":"completed"}}"#,
            "item" => r#"{"type":"response.output_item.done","output_index":0}"#,
            _ => unreachable!(),
        };
        let bytes = Bytes::from(format!("data: {data}\n\n"));
        let stream =
            stream::iter([Ok::<_, std::convert::Infallible>(bytes)]).chain(stream::pending());
        Response::builder()
            .header("content-type", "text/event-stream")
            .body(Body::from_stream(stream))
            .unwrap()
    }

    let upstream = spawn(
        Router::new()
            .route("/v1/chat/completions", post(provider))
            .route("/v1/messages", post(provider))
            .route("/v1/responses", post(provider)),
    )
    .await;
    let base = spawn(kaponir_proxy::router(state(&upstream, None))).await;
    let mut cancelled = 0;
    for (i, (route, model, n, outcome)) in [
        ("chat/completions", "done", 1, "ok"),
        ("chat/completions", "done", 2, "cancelled"),
        ("chat/completions", "stop", 1, "ok"),
        ("chat/completions", "tool", 1, "ok"),
        ("chat/completions", "stop", 2, "cancelled"),
        ("chat/completions", "both", 2, "ok"),
        ("chat/completions", "duplicate", 2, "cancelled"),
        ("chat/completions", "partial", 1, "cancelled"),
        ("messages", "delta", 1, "ok"),
        ("messages", "message", 1, "ok"),
        ("messages", "block", 1, "cancelled"),
        ("responses", "response", 1, "ok"),
        ("responses", "item", 1, "cancelled"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut request = json!({"model":model,"stream":true});
        if route == "responses" {
            request["input"] = json!("Hello");
        } else {
            request["messages"] = json!([{"role":"user","content":"Hello"}]);
            if n > 1 {
                request["n"] = json!(n);
            }
        }
        let mut response = post_json(format!("{base}/v1/{route}"), &request, &[]).await;
        assert_eq!(response.status(), 200);
        assert!(response.chunk().await.unwrap().is_some());
        drop(response);
        let snapshot = traffic_snapshot(&base, i as u64 + 1).await;
        let traffic = &snapshot["traffic"];
        assert_eq!(traffic["events"][0]["outcome"], outcome, "{model} n={n}");
        cancelled += u64::from(outcome == "cancelled");
        assert_eq!(traffic["total"]["cancelled"], cancelled);
        assert_eq!(traffic["total"]["errors"], 0);
    }
}

#[tokio::test]
async fn sse_eof_requires_a_valid_final_event_and_keeps_trailing_usage() {
    const DONE: &str = "data: [DONE]\n\n";
    let event = |data: Value| format!("data: {data}\n\n");
    let finish = |index: u64, reason: Value| {
        event(json!({"choices":[{"index":index,"delta":{},"finish_reason":reason}]}))
    };
    let stop = finish(0, json!("stop"));
    let usage = event(json!({"choices":[],"usage":{"prompt_tokens":30,"completion_tokens":10}}));
    let failed = event(json!({"type":"response.completed","response":{"status":"failed"}}));
    let wire = Arc::new(Mutex::new(String::new()));
    let provider = post(|Axs(wire): Axs<Arc<Mutex<String>>>| async move {
        sse_response(wire.lock().unwrap().clone())
    });
    let upstream = spawn(
        Router::new()
            .route("/v1/chat/completions", provider.clone())
            .route("/v1/messages", provider.clone())
            .route("/v1/responses", provider)
            .with_state(wire.clone()),
    )
    .await;
    let base = spawn(kaponir_proxy::router(state(&upstream, None))).await;
    for (i, (route, n, input, outcome)) in [
        ("chat/completions", 1, format!("{stop}{usage}{DONE}"), "ok"),
        ("chat/completions", 1, format!("{stop}{usage}"), "ok"),
        ("chat/completions", 1, usage.clone(), "cancelled"),
        ("chat/completions", 1, stop.trim_end().into(), "cancelled"),
        (
            "chat/completions",
            2,
            format!("{stop}{stop}{DONE}"),
            "cancelled",
        ),
        (
            "chat/completions",
            2,
            format!("{stop}{}{usage}", finish(1, json!("tool_calls"))),
            "ok",
        ),
        (
            "chat/completions",
            2,
            format!("{stop}{}{DONE}", finish(2, json!("stop"))),
            "cancelled",
        ),
        (
            "chat/completions",
            1,
            format!("{}{DONE}", finish(0, json!(true))),
            "cancelled",
        ),
        (
            "chat/completions",
            1,
            format!("event: error\n{stop}{DONE}"),
            "cancelled",
        ),
        (
            "messages",
            1,
            "event: message_stop\ndata: {\n\n".into(),
            "cancelled",
        ),
        (
            "messages",
            1,
            format!("event: ping\n{}", event(json!({"type":"message_stop"}))),
            "cancelled",
        ),
        (
            "messages",
            1,
            event(json!({"type":"message_delta","delta":{"stop_reason":""}})),
            "cancelled",
        ),
        (
            "responses",
            1,
            "event: response.completed\ndata: {}\n\n".into(),
            "cancelled",
        ),
        ("responses", 1, format!("{failed}{DONE}"), "cancelled"),
        (
            "responses",
            1,
            event(json!({"type":"response.output_text.delta","delta":"hello"})),
            "cancelled",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        *wire.lock().unwrap() = input.clone();
        let request = match route {
            "responses" => json!({"model":"m","stream":true,"input":"Hello"}),
            "messages" => {
                json!({"model":"m","stream":true,"messages":[{"role":"user","content":"Hello"}]})
            }
            _ => {
                json!({"model":"m","stream":true,"n":n,"messages":[{"role":"user","content":"Hello"}]})
            }
        };
        let response = post_json(format!("{base}/v1/{route}"), &request, &[]).await;
        assert_eq!(response.status(), 200);
        let raw = response.text().await.unwrap();
        let snapshot = traffic_snapshot(&base, i as u64 + 1).await;
        let event = &snapshot["traffic"]["events"][0];
        assert_eq!(event["outcome"], outcome, "{input}");
        if input.contains(&usage) {
            assert!(raw.contains(&usage));
            assert_eq!(event["usage"]["total_tokens"], 40);
        }
        assert_eq!(raw.ends_with(DONE), input.ends_with(DONE));
    }
}

#[tokio::test]
async fn managed_provider_routes_keys_models_and_preserves_masking() {
    use axum::http::HeaderMap;
    use axum::routing::get;
    let upstream = spawn(
        Router::new()
            .route(
                "/gateway/v1/models",
                get(|h: HeaderMap| async move {
                    assert_eq!(h["authorization"], "Bearer fixture-provider-key");
                    assert!(!h.contains_key("x-kaponir-token"));
                    Json(json!({"data":[{"id":"vendor/model-b"},{"id":"vendor/model-a"}]}))
                }),
            )
            .route(
                "/gateway/v1/chat/completions",
                post(|h: HeaderMap, Json(body): Json<Value>| async move {
                    assert_eq!(h["authorization"], "Bearer fixture-provider-key");
                    assert!(!h.contains_key("x-api-key"));
                    assert!(!h.contains_key("cookie"));
                    assert_eq!(body["model"], "vendor/model-a");
                    let text = last_user_text(&body);
                    assert!(!text.contains("InlineS3cret!"));
                    Json(json!({"choices":[{"message":{"role":"assistant","content":text}}]}))
                }),
            ),
    )
    .await;
    let st = state("http://127.0.0.1:1", Some("local-access"));
    let proxy = spawn(kaponir_proxy::router(st.clone())).await;
    let c = reqwest::Client::new();
    let draft =
        json!({"base_url":format!("{upstream}/gateway/v1/"),"api_key":"fixture-provider-key"});
    assert_eq!(
        c.put(format!("{proxy}/api/v1/providers/openai"))
            .json(&draft)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let tested: Value = c
        .post(format!("{proxy}/api/v1/providers/openai/test"))
        .bearer_auth("local-access")
        .json(&draft)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        tested["models"],
        json!(["vendor/model-a", "vendor/model-b"])
    );
    let before: Value = c
        .get(format!("{proxy}/api/v1/providers"))
        .bearer_auth("local-access")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(before["openai"].is_null(), "testing must not save");
    let saved = c
        .put(format!("{proxy}/api/v1/providers/openai"))
        .bearer_auth("local-access")
        .json(&draft)
        .send()
        .await
        .unwrap();
    assert!(saved.status().is_success());
    assert!(!saved.text().await.unwrap().contains("fixture-provider-key"));
    let list = c
        .get(format!("{proxy}/api/v1/providers"))
        .bearer_auth("local-access")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!list.contains("fixture-provider-key"));
    let models: Value = c
        .get(format!("{proxy}/v1/models"))
        .bearer_auth("local-access")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(models["data"][0]["id"], "vendor/model-b");
    let response = c.post(format!("{proxy}/v1/chat/completions")).bearer_auth("local-access")
        .header("x-api-key","must-not-leak").header("cookie","must-not-leak")
        .json(&json!({"model":"vendor/model-a","messages":[{"role":"user","content":"password: InlineS3cret!"}]})).send().await.unwrap();
    assert!(response.status().is_success());
    let response: Value = response.json().await.unwrap();
    assert_eq!(
        response["choices"][0]["message"]["content"],
        "password: InlineS3cret!"
    );
    // Empty key preserves a saved credential only for the same normalized URL.
    assert!(
        c.put(format!("{proxy}/api/v1/providers/openai"))
            .bearer_auth("local-access")
            .json(&json!({"base_url":format!("{upstream}/gateway")}))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    assert_eq!(
        c.put(format!("{proxy}/api/v1/providers/openai"))
            .bearer_auth("local-access")
            .json(&json!({"base_url":"https://other.example/v1"}))
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
}

#[tokio::test]
async fn provider_checks_validate_urls_redact_errors_and_do_not_follow_redirects() {
    use axum::http::StatusCode;
    use axum::routing::get;
    let upstream = spawn(
        Router::new()
            .route(
                "/v1/models",
                get(|| async { (StatusCode::UNAUTHORIZED, "fixture-secret-key") }),
            )
            .route(
                "/redirect/v1/models",
                get(|| async { axum::response::Redirect::temporary("/v1/models") }),
            ),
    )
    .await;
    let proxy = spawn(kaponir_proxy::router(state(&upstream, None))).await;
    let c = reqwest::Client::new();
    for url in [
        "http://example.com",
        "https://user:pass@example.com",
        "https://example.com?key=secret",
        "file:///etc/passwd",
        "https://example.com/#secret",
    ] {
        assert_eq!(
            c.put(format!("{proxy}/api/v1/providers/openai"))
                .json(&json!({"base_url":url,"api_key":"fixture-secret-key"}))
                .send()
                .await
                .unwrap()
                .status(),
            400
        );
    }
    for (base, code) in [
        (upstream.clone(), "provider_auth_failed"),
        (format!("{upstream}/redirect"), "provider_check_failed"),
    ] {
        let response = c
            .post(format!("{proxy}/api/v1/providers/openai/test"))
            .json(&json!({"base_url":base,"api_key":"fixture-secret-key"}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 502);
        let text = response.text().await.unwrap();
        assert!(text.contains(code));
        assert!(!text.contains("fixture-secret-key"));
    }
}

#[tokio::test]
async fn managed_anthropic_injects_key_and_version() {
    use axum::http::HeaderMap;
    let upstream = spawn(Router::new().route(
        "/v1/messages",
        post(|h: HeaderMap, Json(body): Json<Value>| async move {
            assert_eq!(h["x-api-key"], "anthropic-fixture");
            assert_eq!(h["anthropic-version"], "2023-06-01");
            assert!(!h.contains_key("authorization"));
            Json(json!({"type":"message","content":[{"type":"text","text":last_user_text(&body)}]}))
        }),
    ))
    .await;
    let proxy = spawn(kaponir_proxy::router(state(
        "http://127.0.0.1:1",
        Some("local-access"),
    )))
    .await;
    let c = reqwest::Client::new();
    assert!(
        c.put(format!("{proxy}/api/v1/providers/anthropic"))
            .bearer_auth("local-access")
            .json(&json!({"base_url":upstream,"api_key":"anthropic-fixture"}))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    let r=c.post(format!("{proxy}/v1/messages")).bearer_auth("local-access").json(&json!({"model":"claude-fixture","max_tokens":20,"messages":[{"role":"user","content":"password: InlineS3cret!"}]})).send().await.unwrap();
    assert!(r.status().is_success());
    let body: Value = r.json().await.unwrap();
    assert_eq!(body["content"][0]["text"], "password: InlineS3cret!");
}

async fn add_connection(c: &reqwest::Client, proxy: &str, body: Value) -> Value {
    let r = c
        .post(format!("{proxy}/api/v1/connections"))
        .bearer_auth("local-access")
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    r.json().await.unwrap()
}

#[tokio::test]
async fn connection_pools_balance_by_model_and_explicit_routes_pin_keys() {
    use axum::http::HeaderMap;
    let seen: Arc<Mutex<Vec<(String, Value)>>> = Default::default();
    let seen_up = seen.clone();
    let up = spawn(Router::new().route(
        "/gateway/v1/chat/completions",
        post(move |h: HeaderMap, Json(body): Json<Value>| {
            let seen = seen_up.clone();
            async move {
                assert!(!h.contains_key("x-kaponir-token"));
                assert!(!h.contains_key("cookie"));
                let text = last_user_text(&body);
                assert!(!text.contains("InlineS3cret!"));
                seen.lock()
                    .unwrap()
                    .push((h["authorization"].to_str().unwrap().to_owned(), body));
                Json(json!({"choices":[{"message":{"role":"assistant","content":text}}]}))
            }
        }),
    ))
    .await;
    let proxy = spawn(kaponir_proxy::router(state(
        "http://127.0.0.1:1",
        Some("local-access"),
    )))
    .await;
    let c = reqwest::Client::new();
    let create = |key: &str, models: Value| json!({"kind":"openai","name":"Test connection","base_url":format!("{up}/gateway/v1"),"api_key":key,"pool":true,"models":models});
    let a = add_connection(&c, &proxy, create("fixture-key-a", json!(["shared"]))).await;
    let b = add_connection(
        &c,
        &proxy,
        create("fixture-key-b", json!(["shared", "exclusive-b"])),
    )
    .await;
    let isolated=add_connection(&c,&proxy,json!({"kind":"openai","name":"isolated","base_url":format!("{up}/gateway"),"api_key":"isolated-key","pool":false,"models":["hidden"]})).await;
    let catalog: Value = c
        .get(format!("{proxy}/v1/models"))
        .bearer_auth("local-access")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        catalog["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["exclusive-b", "shared"]
    );
    let body =
        json!({"model":"shared","messages":[{"role":"user","content":"password: InlineS3cret!"}]});
    let results = futures_util::future::join_all((0..8).map(|_| {
        c.post(format!("{proxy}/v1/chat/completions"))
            .bearer_auth("local-access")
            .json(&body)
            .send()
    }))
    .await;
    for r in results {
        let r = r.unwrap();
        assert_eq!(r.status(), 200);
        let v: Value = r.json().await.unwrap();
        assert_eq!(
            v["choices"][0]["message"]["content"],
            "password: InlineS3cret!"
        );
    }
    {
        let rows = seen.lock().unwrap();
        assert_eq!(rows.len(), 8);
        assert!(rows.iter().all(|(key, _)| key == &rows[0].0));
    }
    for model in ["exclusive-b", "unknown"] {
        let r = c
            .post(format!("{proxy}/v1/chat/completions"))
            .bearer_auth("local-access")
            .json(&json!({"model":model,"messages":[{"role":"user","content":"Hello"}]}))
            .send()
            .await
            .unwrap();
        assert_eq!(
            r.status().as_u16(),
            if model == "unknown" { 503 } else { 200 }
        );
    }
    assert_eq!(
        seen.lock().unwrap().last().unwrap().0,
        "Bearer fixture-key-b"
    );
    for (p, key) in [
        (&a, "fixture-key-a"),
        (&b, "fixture-key-b"),
        (&isolated, "isolated-key"),
    ] {
        let r = c
            .post(format!(
                "{proxy}{}/v1/chat/completions?trace=test",
                p["endpoint"].as_str().unwrap()
            ))
            .bearer_auth("local-access")
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(
            seen.lock().unwrap().last().unwrap().0,
            format!("Bearer {key}")
        );
    }
    assert_eq!(seen.lock().unwrap().len(), 12);
    let list = c
        .get(format!("{proxy}/api/v1/connections"))
        .bearer_auth("local-access")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!list.contains("\"api_key\""));
    assert!(!list.contains("fixture-key"));
    let metrics: Value = c
        .get(format!("{proxy}/api/v1/metrics"))
        .bearer_auth("local-access")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        metrics["traffic"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["sent"] == true)
            .all(
                |e| [a["id"].clone(), b["id"].clone(), isolated["id"].clone()]
                    .contains(&e["connection_id"])
            )
    );

    assert_eq!(
        c.get(format!("{proxy}/api/v1/connections"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
}

#[tokio::test]
async fn disabling_and_deleting_connections_fail_closed() {
    let proxy = spawn(kaponir_proxy::router(state(
        "http://127.0.0.1:1",
        Some("local-access"),
    )))
    .await;
    let c = reqwest::Client::new();
    let p=add_connection(&c,&proxy,json!({"kind":"openai","name":"key","base_url":"https://example.com/v1","api_key":"fixture-secret","pool":true,"models":["shared"]})).await;
    let id = p["id"].as_str().unwrap();
    let body = json!({"model":"shared","messages":[]});
    let update = json!({"kind":"openai","base_url":"https://example.com/v1","enabled":false});
    assert_eq!(
        c.put(format!("{proxy}/api/v1/connections/{id}"))
            .bearer_auth("local-access")
            .json(&update)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    for route in [
        "/v1/chat/completions".to_owned(),
        format!("/p/{id}/v1/chat/completions"),
    ] {
        assert_eq!(
            c.post(format!("{proxy}{route}"))
                .bearer_auth("local-access")
                .json(&body)
                .send()
                .await
                .unwrap()
                .status(),
            503
        );
    }
    assert_eq!(
        c.post(format!("{proxy}/p/{id}/v1/messages"))
            .bearer_auth("local-access")
            .json(&body)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        c.delete(format!("{proxy}/api/v1/connections/{id}"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        c.delete(format!("{proxy}/api/v1/connections/{id}"))
            .bearer_auth("local-access")
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        c.post(format!("{proxy}/v1/chat/completions"))
            .bearer_auth("local-access")
            .json(&body)
            .send()
            .await
            .unwrap()
            .status(),
        503
    );
    assert_eq!(
        c.post(format!("{proxy}/p/{id}/v1/chat/completions"))
            .bearer_auth("local-access")
            .json(&body)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let models: Value = c
        .get(format!("{proxy}/v1/models"))
        .bearer_auth("local-access")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(models["data"], json!([]));
    assert_eq!(c.post(format!("{proxy}/api/v1/connections")).bearer_auth("local-access").json(&json!({"kind":"openai","name":"empty","base_url":"https://example.com","api_key":"key","pool":true,"auto_models":false})).send().await.unwrap().status(),400);
}

#[tokio::test]
async fn legacy_connections_migrate_persist_and_never_resurrect_after_removal() {
    let path = std::env::temp_dir().join(format!(
        "kaponir-connections-{}.db",
        kaponir_vault::key_to_hex(&kaponir_vault::generate_key().unwrap())
    ));
    let vault = SqliteVault::open(&path, &[1; 32]).unwrap();
    vault
        .set_private_setting(
            "provider:openai",
            br#"{"base_url":"https://example.com","api_key":"old-fixture-secret"}"#,
        )
        .unwrap();
    let st = Arc::new(State::new(engine(), vault, "me", ProxyConfig::default()).unwrap());
    let proxy = spawn(kaponir_proxy::router(st)).await;
    let c = reqwest::Client::new();
    let list: Value = c
        .get(format!("{proxy}/api/v1/connections"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["connections"][0]["id"], "openai");
    assert_eq!(list["connections"][0]["pool"], true);
    let p=add_connection(&c,&proxy,json!({"kind":"openai","name":"new","base_url":"https://example.org/v1","api_key":"new-fixture-secret"})).await;
    assert_eq!(
        c.delete(format!("{proxy}/api/v1/connections/openai"))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let reopened = Arc::new(
        State::new(
            engine(),
            SqliteVault::open(&path, &[1; 32]).unwrap(),
            "me",
            ProxyConfig::default(),
        )
        .unwrap(),
    );
    let second = spawn(kaponir_proxy::router(reopened)).await;
    let list: Value = c
        .get(format!("{second}/api/v1/connections"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["connections"].as_array().unwrap().len(), 1);
    assert_eq!(list["connections"][0]["id"], p["id"]);
    let key = c
        .put(format!(
            "{second}/api/v1/connections/{}",
            p["id"].as_str().unwrap()
        ))
        .json(&json!({"kind":"openai","base_url":"https://other.example","name":"replacement"}))
        .send()
        .await
        .unwrap();
    assert_eq!(key.status(), 400);
    let bytes = std::fs::read(&path).unwrap();
    for secret in [b"old-fixture-secret", b"new-fixture-secret"] {
        assert!(!bytes.windows(secret.len()).any(|b| b == secret));
    }
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn concurrent_connection_creates_do_not_lose_updates() {
    let proxy = spawn(kaponir_proxy::router(state("http://127.0.0.1:1", None))).await;
    let c = reqwest::Client::new();
    let responses=futures_util::future::join_all((0..12).map(|i|c.post(format!("{proxy}/api/v1/connections")).json(&json!({"kind":"openai","name":format!("key-{i}"),"base_url":"https://example.com","api_key":format!("fixture-{i}")})).send())).await;
    for r in responses {
        assert_eq!(r.unwrap().status(), 200);
    }
    let list: Value = c
        .get(format!("{proxy}/api/v1/connections"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["connections"].as_array().unwrap().len(), 12);
}

#[tokio::test]
async fn dedicated_endpoints_keep_sse_restoration_and_anthropic_models() {
    use axum::http::HeaderMap;
    use axum::routing::get;
    let seen: Seen = Default::default();
    let upstream = spawn(
        Router::new()
            .route("/v1/chat/completions", post(mock_openai))
            .route("/v1/messages", post(mock_anthropic))
            .route(
                "/v1/models",
                get(|h: HeaderMap| async move {
                    assert_eq!(h["x-api-key"], "anthropic-secret");
                    Json(json!({"data":[{"id":"claude-fixture"}],"has_more":false}))
                }),
            )
            .with_state(seen.clone()),
    )
    .await;
    let proxy = spawn(kaponir_proxy::router(state(
        "http://127.0.0.1:1",
        Some("local-access"),
    )))
    .await;
    let c = reqwest::Client::new();
    let p = add_connection(
        &c,
        &proxy,
        json!({"kind":"openai","name":"stream","base_url":upstream,"api_key":"stream-secret"}),
    )
    .await;
    let response = c
        .post(format!(
            "{proxy}{}/v1/chat/completions",
            p["endpoint"].as_str().unwrap()
        ))
        .bearer_auth("local-access")
        .json(&json!({"model":"m","stream":true,"messages":[{"role":"user","content":ORIGINAL}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let text = response.text().await.unwrap();
    assert!(text.contains("[DONE]"));
    let mut parser = SseParser::default();
    let mut content = String::new();
    for event in parser.push(text.as_bytes()) {
        if let Ok(v) = serde_json::from_str::<Value>(&event.data)
            && let Some(t) = v["choices"][0]["delta"]["content"].as_str()
        {
            content.push_str(t);
        }
    }
    assert_eq!(content, ORIGINAL);
    let p=add_connection(&c,&proxy,json!({"kind":"anthropic","name":"claude","base_url":upstream,"api_key":"anthropic-secret"})).await;
    let models = c
        .get(format!(
            "{proxy}{}/v1/models",
            p["endpoint"].as_str().unwrap()
        ))
        .bearer_auth("local-access")
        .send()
        .await
        .unwrap();
    assert_eq!(models.status(), 200);
    let response = c
        .post(format!(
            "{proxy}{}/v1/messages",
            p["endpoint"].as_str().unwrap()
        ))
        .bearer_auth("local-access")
        .json(&json!({"model":"m","max_tokens":20,"messages":[{"role":"user","content":ORIGINAL}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let v: Value = response.json().await.unwrap();
    assert_eq!(v["content"][0]["text"], ORIGINAL);
}

#[tokio::test]
async fn automatic_model_discovery_populates_shared_catalog_after_save() {
    use axum::routing::get;
    let upstream = spawn(Router::new().route(
        "/v1/models",
        get(|h: axum::http::HeaderMap| async move {
            assert_eq!(h["authorization"], "Bearer discovery-key");
            Json(json!({"object":"list","data":[{"id":"auto/alpha"},{"id":"auto/beta"}]}))
        }),
    ))
    .await;
    let proxy = spawn(kaponir_proxy::router(state(
        "http://127.0.0.1:1",
        Some("local-access"),
    )))
    .await;
    let c = reqwest::Client::new();
    let response = c.post(format!("{proxy}/api/v1/connections")).bearer_auth("local-access").json(&json!({
        "kind":"openai","name":"Automatic discovery","base_url":upstream,"api_key":"discovery-key","pool":true
    })).send().await.unwrap();
    assert_eq!(response.status(), 200);
    let saved: Value = response.json().await.unwrap();
    assert_eq!(saved["auto_models"], true);
    assert_eq!(saved["models"], json!(["auto/alpha", "auto/beta"]));
    let catalog: Value = c
        .get(format!("{proxy}/v1/models"))
        .bearer_auth("local-access")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        catalog["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["auto/alpha", "auto/beta"]
    );
}

#[tokio::test]
async fn session_affinity_and_429_failover_preserve_masking_for_both_apis() {
    use axum::http::{HeaderMap, StatusCode};
    for kind in ["openai", "anthropic"] {
        let attempts: Arc<Mutex<Vec<(String, Value)>>> = Default::default();
        let rejection: Arc<Mutex<Option<(String, u16)>>> = Default::default();
        let path = if kind == "openai" {
            "/v1/chat/completions"
        } else {
            "/v1/messages"
        };
        let seen = attempts.clone();
        let reject = rejection.clone();
        let up = spawn(Router::new().route(
            path,
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let seen = seen.clone();
                let reject = reject.clone();
                async move {
                    assert!(!headers.contains_key("x-kaponir-session"));
                    let key = if kind == "openai" {
                        headers["authorization"]
                            .to_str()
                            .unwrap()
                            .trim_start_matches("Bearer ")
                            .to_owned()
                    } else {
                        headers["x-api-key"].to_str().unwrap().to_owned()
                    };
                    assert!(!body.to_string().contains("InlineS3cret!"));
                    seen.lock().unwrap().push((key.clone(), body.clone()));
                    let failure = reject.lock().unwrap().clone();
                    if let Some((target, status)) = failure
                        && (target == "*" || target == key)
                    {
                        return (
                            StatusCode::from_u16(status).unwrap(),
                            [("retry-after", "17")],
                            "limited",
                        )
                            .into_response();
                    }
                    let fixture_seen = Default::default();
                    if kind == "openai" {
                        mock_openai(Axs(fixture_seen), Json(body)).await
                    } else {
                        mock_anthropic(Axs(fixture_seen), Json(body)).await
                    }
                }
            }),
        ))
        .await;
        let proxy = spawn(kaponir_proxy::router(state(
            "http://127.0.0.1:1",
            Some("local-access"),
        )))
        .await;
        let c = reqwest::Client::new();
        let mut connections = Vec::new();
        for key in ["a", "b", "isolated", "wrong-model", "disabled"] {
            let p = add_connection(
                &c,
                &proxy,
                json!({"kind":kind,"name":key,"base_url":up,"api_key":key,
                "retry_on_429":true,"pool":key!="isolated","enabled":key!="disabled","auto_models":false,
                "models":[if key=="wrong-model" {"other"} else {"shared"}]}),
            )
            .await;
            connections.push(p);
        }
        let body = json!({"model":"shared","max_tokens":128,"messages":[{"role":"user","content":"password: InlineS3cret!"}]});
        let request = |endpoint: String, data: Value| {
            c.post(endpoint)
                .bearer_auth("local-access")
                .header("x-kaponir-session", "stable-conversation")
                .json(&data)
                .send()
        };
        let url = format!("{proxy}{path}");
        let r = request(url.clone(), body.clone()).await.unwrap();
        assert_eq!(r.status(), 200);
        assert!(r.text().await.unwrap().contains("InlineS3cret!"));
        let first = attempts.lock().unwrap()[0].0.clone();
        assert!(first == "a" || first == "b");
        // A different first message must not override an explicit conversation ID.
        let mut next = body.clone();
        next["messages"][0]["content"] = json!("Second turn: password: InlineS3cret!");
        let r = request(url.clone(), next).await.unwrap();
        assert_eq!(r.status(), 200);
        let _ = r.text().await.unwrap();
        assert_eq!(attempts.lock().unwrap()[1].0, first);
        // Only 429 permits replay. Non-429 failures stay on the bound key.
        *rejection.lock().unwrap() = Some((first.clone(), 500));
        let before = attempts.lock().unwrap().len();
        assert_eq!(
            request(url.clone(), body.clone()).await.unwrap().status(),
            500
        );
        assert_eq!(attempts.lock().unwrap().len(), before + 1);
        *rejection.lock().unwrap() = Some((first.clone(), 429));
        let mut streaming = body.clone();
        streaming["stream"] = json!(true);
        let before = attempts.lock().unwrap().len();
        let r = request(url.clone(), streaming).await.unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(r.headers()["content-type"], "text/event-stream");
        let stream = r.text().await.unwrap();
        let mut parser = SseParser::default();
        let mut restored = String::new();
        for event in parser.push(stream.as_bytes()) {
            if let Ok(v) = serde_json::from_str::<Value>(&event.data) {
                let text = if kind == "openai" {
                    &v["choices"][0]["delta"]["content"]
                } else {
                    &v["delta"]["text"]
                };
                if let Some(text) = text.as_str() {
                    restored.push_str(text);
                }
            }
        }
        assert_eq!(restored, "password: InlineS3cret!");
        let second = {
            let rows = attempts.lock().unwrap();
            assert_eq!(rows.len(), before + 2);
            assert_eq!(rows[before].0, first);
            assert_ne!(rows[before + 1].0, first);
            assert_eq!(rows[before].1, rows[before + 1].1);
            rows[before + 1].0.clone()
        };
        *rejection.lock().unwrap() = None;
        let r = request(url.clone(), body.clone()).await.unwrap();
        assert_eq!(r.status(), 200);
        let _ = r.text().await.unwrap();
        assert_eq!(attempts.lock().unwrap().last().unwrap().0, second);
        // Exhaustion returns the last original 429 without cycling back to a tried key.
        *rejection.lock().unwrap() = Some(("*".into(), 429));
        let before = attempts.lock().unwrap().len();
        let r = request(url.clone(), body.clone()).await.unwrap();
        assert_eq!(r.status(), 429);
        assert_eq!(r.headers()["retry-after"], "17");
        assert_eq!(r.text().await.unwrap(), "limited");
        {
            let rows = attempts.lock().unwrap();
            assert_eq!(rows.len(), before + 2);
            assert_ne!(rows[before].0, rows[before + 1].0);
        }
        // Explicit routes never silently change credentials.
        let before = attempts.lock().unwrap().len();
        let r = request(
            format!(
                "{proxy}{}{path}",
                connections[0]["endpoint"].as_str().unwrap()
            ),
            body.clone(),
        )
        .await
        .unwrap();
        assert_eq!(r.status(), 429);
        assert_eq!(attempts.lock().unwrap().len(), before + 1);
        assert_eq!(attempts.lock().unwrap().last().unwrap().0, "a");
        // Removing a bound route sends subsequent turns to the remaining eligible key.
        *rejection.lock().unwrap() = None;
        let r = request(url.clone(), body.clone()).await.unwrap();
        assert_eq!(r.status(), 200);
        let _ = r.text().await.unwrap();
        let bound = attempts.lock().unwrap().last().unwrap().0.clone();
        let connection = connections.iter().find(|p| p["name"] == bound).unwrap();
        assert_eq!(
            c.delete(format!(
                "{proxy}/api/v1/connections/{}",
                connection["id"].as_str().unwrap()
            ))
            .bearer_auth("local-access")
            .send()
            .await
            .unwrap()
            .status(),
            200
        );
        let r = request(url, body).await.unwrap();
        assert_eq!(r.status(), 200);
        let _ = r.text().await.unwrap();
        assert_ne!(attempts.lock().unwrap().last().unwrap().0, bound);
        assert!(
            attempts
                .lock()
                .unwrap()
                .iter()
                .all(|(key, _)| key == "a" || key == "b")
        );
    }
}

#[tokio::test]
async fn default_proxy_preserves_agent_envelope_and_returns_429_without_replay() {
    use axum::http::{HeaderMap, StatusCode};
    for kind in ["openai", "anthropic"] {
        let attempts: Arc<Mutex<Vec<(HeaderMap, Value)>>> = Default::default();
        let seen = attempts.clone();
        let path = if kind == "openai" {
            "/v1/chat/completions"
        } else {
            "/v1/messages"
        };
        let upstream = spawn(Router::new().route(
            path,
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                seen.lock().unwrap().push((headers, body));
                async {
                    (
                        StatusCode::TOO_MANY_REQUESTS,
                        [("retry-after", "23"), ("x-request-id", "provider-request")],
                        "rate limited",
                    )
                }
            }),
        ))
        .await;
        let proxy = spawn(kaponir_proxy::router(state(
            "http://127.0.0.1:1",
            Some("local-access"),
        )))
        .await;
        let c = reqwest::Client::new();
        let source = add_connection(
            &c,
            &proxy,
            json!({"kind":kind,"name":"source","base_url":upstream,"api_key":"source-key",
            "pool":true,"auto_models":false,"models":["m"]}),
        )
        .await;
        assert_eq!(source["retry_on_429"], false);
        let mut body = json!({"model":"m","max_tokens":128,"temperature":0.2,"stream":false,
            "metadata":{"user_id":"agent-user","conversation_id":"agent-conversation"},
            "messages":[{"role":"user","content":"password: InlineS3cret!"}]});
        if kind == "openai" {
            body["messages"]
                .as_array_mut()
                .unwrap()
                .insert(0, json!({"role":"system","content":"be brief"}));
            body["tools"] = json!([{"type":"function","function":{"name":"lookup","parameters":{"type":"object","properties":{}}}}]);
            body["tool_choice"] = json!("auto");
        } else {
            body["system"] =
                json!([{"type":"text","text":"be brief","cache_control":{"type":"ephemeral"}}]);
            body["tools"] =
                json!([{"name":"lookup","input_schema":{"type":"object","properties":{}}}]);
            body["tool_choice"] = json!({"type":"auto"});
        }
        // No Kaponir session header. Ordinary agent correlation headers pass through.
        let send = || {
            c.post(format!("{proxy}{path}"))
                .bearer_auth("local-access")
                .header("x-session-id", "agent-session")
                .header("x-request-id", "agent-request")
                .json(&body)
                .send()
        };
        let response = send().await.unwrap();
        assert_eq!(response.status(), 429);
        assert_eq!(response.headers()["retry-after"], "23");
        assert_eq!(response.headers()["x-request-id"], "provider-request");
        assert_eq!(response.text().await.unwrap(), "rate limited");
        {
            let rows = attempts.lock().unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].0["x-session-id"], "agent-session");
            assert_eq!(rows[0].0["x-request-id"], "agent-request");
            assert!(!rows[0].0.contains_key("x-kaponir-session"));
            assert!(!rows[0].1.to_string().contains("InlineS3cret!"));
            let mut expected = body.clone();
            let messages = expected["messages"].as_array_mut().unwrap();
            let index = messages.len() - 1;
            messages[index]["content"] = rows[0].1["messages"][index]["content"].clone();
            assert_eq!(
                rows[0].1, expected,
                "only sensitive message content may change"
            );
        }
        // A second key exists but default behavior must still deliver 429 unchanged.
        let standby = add_connection(
            &c,
            &proxy,
            json!({"kind":kind,"name":"standby","base_url":upstream,"api_key":"standby-key",
            "pool":true,"auto_models":false,"models":["m"]}),
        )
        .await;
        assert_eq!(standby["retry_on_429"], false);
        assert_eq!(send().await.unwrap().status(), 429);
        assert_eq!(attempts.lock().unwrap().len(), 2);
        // Opt-in on the source alone does not permit an unapproved target or another API URL.
        assert_eq!(
            c.put(format!(
                "{proxy}/api/v1/connections/{}",
                source["id"].as_str().unwrap()
            ))
            .bearer_auth("local-access")
            .json(&json!({"kind":kind,"base_url":upstream,"retry_on_429":true}))
            .send()
            .await
            .unwrap()
            .status(),
            200
        );
        let foreign = spawn(Router::new().route(
            path,
            post(|| async { (StatusCode::IM_A_TEAPOT, "must not retry across API URLs") }),
        ))
        .await;
        add_connection(
            &c,
            &proxy,
            json!({"kind":kind,"name":"foreign","base_url":foreign,"api_key":"foreign-key",
            "pool":true,"auto_models":false,"retry_on_429":true,"models":["m"]}),
        )
        .await;
        assert_eq!(send().await.unwrap().status(), 429);
        assert_eq!(attempts.lock().unwrap().len(), 3);
    }
}

#[tokio::test]
async fn system_hint_is_opt_in_for_both_apis() {
    assert!(!ProxyConfig::default().system_hint);
    assert!(
        !serde_json::from_value::<ProxyConfig>(json!({}))
            .unwrap()
            .system_hint
    );
    let seen: Seen = Default::default();
    let upstream = spawn(
        Router::new()
            .route("/v1/messages", post(mock_anthropic))
            .route("/v1/chat/completions", post(mock_openai))
            .with_state(seen.clone()),
    )
    .await;
    let mut st = state(&upstream, None);
    Arc::get_mut(&mut st).unwrap().cfg.system_hint = true;
    let proxy = spawn(kaponir_proxy::router(st)).await;
    for path in ["/v1/messages", "/v1/chat/completions"] {
        let body =
            json!({"model":"m","messages":[{"role":"user","content":"hello"}],"max_tokens":16});
        assert_eq!(
            post_json(format!("{proxy}{path}"), &body, &[])
                .await
                .status(),
            200
        );
    }
    let rows = seen.lock().unwrap();
    assert!(rows[0]["system"].as_str().unwrap().contains("placeholders"));
    assert_eq!(rows[1]["messages"][0]["role"], "system");
    assert!(
        rows[1]["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("placeholders")
    );
}

#[tokio::test]
async fn saved_system_prompt_extends_client_instructions() {
    let (proxy, seen) = setup(None).await;
    let client = reqwest::Client::new();
    let settings = format!("{proxy}/api/v1/ui/system-prompt");
    let prompt = "Use Bash for ANON_AMOUNT_* calculations.\nParse amounts with Decimal.";
    let saved = client
        .put(&settings)
        .json(&json!({"prompt": prompt}))
        .send()
        .await
        .unwrap();
    assert_eq!(saved.status(), 204);
    let stored: Value = client
        .get(&settings)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stored["prompt"], prompt);

    let user = json!({"role":"user","content":"Calculate the total"});
    let openai = json!({
        "model":"m",
        "messages":[{"role":"developer","content":"OpenCode instructions"},user],
    });
    let system =
        json!({"type":"text","text":"Client instructions","cache_control":{"type":"ephemeral"}});
    let anthropic = json!({"model":"m","system":[system],"messages":[user],"max_tokens":16});
    let no_system = json!({"model":"m","messages":[user]});
    for (path, body) in [
        ("/v1/chat/completions", &openai),
        ("/v1/messages", &anthropic),
        ("/v1/chat/completions", &no_system),
    ] {
        let response = post_json(format!("{proxy}{path}"), body, &[]).await;
        assert_eq!(response.status(), 200);
    }
    {
        let rows = seen.lock().unwrap();
        assert_eq!(
            rows[0]["messages"],
            json!([{"role":"developer","content":format!("OpenCode instructions\n\n{prompt}")},user]),
        );
        assert_eq!(
            rows[1]["system"],
            json!([system, {"type":"text","text":prompt}]),
        );
        assert_eq!(
            rows[2]["messages"],
            json!([{"role":"system","content":prompt}, user]),
        );
    }

    let cleared = client
        .put(&settings)
        .json(&json!({"prompt": " \n"}))
        .send()
        .await
        .unwrap();
    assert_eq!(cleared.status(), 204);
    let response = post_json(format!("{proxy}/v1/chat/completions"), &openai, &[]).await;
    assert_eq!(response.status(), 200);
    assert_eq!(seen.lock().unwrap()[3]["messages"], openai["messages"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn session_metadata_groups_requests_and_sse_chunks_without_revealing_client_ids() {
    let (proxy, _) = setup(None).await;
    let first = json!({"model":"m","stream":true,"messages":[{"role":"user","content":"start a discussion"}]});
    let next = json!({"model":"m","stream":false,"messages":[{"role":"user","content":"start a discussion"},{"role":"assistant","content":"reply"},{"role":"user","content":"next"}]});
    for body in [&first, &next] {
        let r = post_json(
            format!("{proxy}/v1/chat/completions"),
            body,
            &[("x-kaponir-session", "private-client-id")],
        )
        .await;
        assert_eq!(r.status(), 200);
        r.bytes().await.unwrap();
    }
    for body in [&first, &next] {
        let r = post_json(format!("{proxy}/v1/chat/completions"), body, &[]).await;
        assert_eq!(r.status(), 200);
        r.bytes().await.unwrap();
    }
    let snapshot = traffic_snapshot(&proxy, 4).await;
    let events = snapshot["traffic"]["events"].as_array().unwrap();
    assert_eq!(events.len(), 4);
    assert_eq!(events[0]["session_source"], "inferred");
    assert_eq!(events[0]["session_id"], events[1]["session_id"]);
    assert_eq!(events[2]["session_source"], "explicit");
    assert_eq!(events[2]["session_id"], events[3]["session_id"]);
    assert_ne!(events[0]["session_id"], events[2]["session_id"]);
    assert!(events[1]["streaming"].as_bool().unwrap());
    assert!(!snapshot.to_string().contains("private-client-id"));
    let exported = reqwest::get(format!("{proxy}/api/v1/ui/sessions/export"))
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(exported["documents"].as_array().unwrap().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn opencode_subagents_follow_only_their_native_parent() {
    const START: &str = "You are a subagent spawned by another session.\nReview the tests";
    async fn send(base: &str, label: &str, prompt: &str, headers: &[(&str, &str)]) {
        let body = json!({"model":label,"messages":[{"role":"system","content":"Fixture"},
            {"role":"user","content":[{"type":"text","text":prompt}]}]});
        let response = post_json(format!("{base}/v1/chat/completions"), &body, headers).await;
        assert_eq!(response.status(), 200);
        response.bytes().await.unwrap();
    }
    fn tag<'a>(traffic: &'a Value, label: &str) -> &'a str {
        traffic["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["model"] == label)
            .unwrap()["session_id"]
            .as_str()
            .unwrap()
    }
    let upstream = spawn(Router::new().route("/v1/chat/completions", post(|| async {
        Json(json!({"choices":[{"message":{"role":"assistant","content":"Done"},"finish_reason":"stop"}]}))
    }))).await;
    let base = spawn(kaponir_proxy::router(state(&upstream, None))).await;
    let child_a = [
        ("x-opencode-session-id", "native-child-a"),
        ("x-opencode-parent-session-id", "native-parent-a"),
        ("x-opencode-session", "shared-affinity"),
    ];
    let child_b = [
        ("x-opencode-session-id", "native-child-b"),
        ("x-parent-session-id", "native-parent-b"),
        ("x-opencode-session", "shared-affinity"),
    ];
    tokio::join!(
        send(&base, "one", START, &child_a),
        send(&base, "two", START, &child_b)
    );
    // Even an affinity equal to the reported parent is not a native identity.
    send(
        &base,
        "affinity-only",
        "Same question",
        &[("x-opencode-session", "native-parent-a")],
    )
    .await;
    let early = traffic_snapshot(&base, 3).await;
    let early = &early["traffic"];
    assert_eq!(
        early["session_relations"][tag(early, "one")],
        json!({"kind":"subagent","parent_id":null,"pending_parent_id":tag(early, "affinity-only")})
    );
    let parent_a = [
        ("x-opencode-session-id", "native-parent-a"),
        ("x-opencode-session", "shared-affinity"),
    ];
    let parent_b = [
        ("x-opencode-session-id", "native-parent-b"),
        ("x-opencode-session", "shared-affinity"),
    ];
    tokio::join!(
        send(&base, "three", "Same question", &parent_a),
        send(&base, "four", "Same question", &parent_b)
    );
    send(
        &base,
        "grandchild",
        START,
        &[
            ("x-opencode-session-id", "native-grandchild"),
            ("x-parent-session-id", "native-child-a"),
        ],
    )
    .await;
    send(&base, "resumed", "Continue", &child_a).await;
    let weak = [("x-opencode-session", "native-parent-a")];
    send(&base, "legacy", START, &weak).await;
    send(&base, "second-legacy", START, &weak).await;
    send(
        &base,
        "quote",
        "What does this line mean?\nYou are a subagent spawned by another session.",
        &[("x-opencode-session-id", "native-quote")],
    )
    .await;
    send(
        &base,
        "branch",
        "Follow up",
        &[
            ("x-opencode-session-id", "native-branch"),
            ("x-parent-session-id", "native-parent-b"),
        ],
    )
    .await;
    send(
        &base,
        "override",
        START,
        &[
            ("x-opencode-session-id", "native-override"),
            ("x-parent-session-id", "native-parent-b"),
            ("x-kaponir-session", "explicit-session"),
        ],
    )
    .await;
    tokio::join!(
        send(&base, "stripped", START, &[]),
        send(&base, "stripped-twice", START, &[])
    );
    let snapshot = traffic_snapshot(&base, 14).await;
    let traffic = &snapshot["traffic"];
    let links = &traffic["session_relations"];
    for (child, parent) in [
        ("one", "three"),
        ("two", "four"),
        ("grandchild", "one"),
        ("resumed", "three"),
    ] {
        assert_eq!(
            links[tag(traffic, child)],
            json!({"kind":"subagent","parent_id":tag(traffic, parent)})
        );
    }
    assert_eq!(tag(traffic, "one"), tag(traffic, "resumed"));
    assert_ne!(tag(traffic, "one"), tag(traffic, "two"));
    assert_ne!(tag(traffic, "legacy"), tag(traffic, "three"));
    assert_ne!(tag(traffic, "legacy"), tag(traffic, "second-legacy"));
    assert_ne!(tag(traffic, "stripped"), tag(traffic, "stripped-twice"));
    assert_eq!(
        links[tag(traffic, "stripped")],
        json!({"kind":"possible_subagent","parent_id":null})
    );
    assert_eq!(
        links[tag(traffic, "legacy")],
        json!({"kind":"possible_subagent","parent_id":null})
    );
    assert_eq!(
        links[tag(traffic, "branch")],
        json!({"kind":"child","parent_id":tag(traffic,"four")})
    );
    for label in ["three", "four", "quote", "override"] {
        assert!(links.get(tag(traffic, label)).is_none());
    }
    assert!(!snapshot.to_string().contains("native-parent"));

    // Changing a claimed parent, contradicting the alias, and a cycle all leave
    // the affected session unlinked rather than moving it between conversations.
    send(
        &base,
        "reparent",
        START,
        &[
            ("x-opencode-session-id", "native-child-b"),
            ("x-parent-session-id", "native-parent-a"),
        ],
    )
    .await;
    send(
        &base,
        "aliases",
        START,
        &[
            ("x-opencode-session-id", "native-alias"),
            ("x-opencode-parent-session-id", "native-parent-a"),
            ("x-parent-session-id", "native-parent-b"),
        ],
    )
    .await;
    send(
        &base,
        "cycle",
        "Nested",
        &[
            ("x-opencode-session-id", "native-parent-a"),
            ("x-parent-session-id", "native-grandchild"),
        ],
    )
    .await;
    let after = traffic_snapshot(&base, 17).await;
    let after = &after["traffic"];
    for label in ["one", "two", "grandchild", "aliases", "cycle"] {
        assert_eq!(
            after["session_relations"][tag(after, label)]["parent_id"],
            Value::Null
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn opencode_titles_follow_the_native_session_across_protocols_and_ignore_partial_replies() {
    async fn provider(Json(body): Json<Value>) -> Response {
        if body["stream"] == true {
            let mut sse = String::new();
            for text in ["Проверка ", "лимитов"] {
                let chunk = json!({"choices":[{"index":0,"delta":{"content":text,"reasoning_content":"invisible reasoning"}}]});
                sse.push_str(&format!("data: {chunk}\n\n"));
            }
            if body["model"] != "interrupted" {
                sse.push_str("data: [DONE]\n\n");
            }
            return sse_response(sse);
        }
        Json(json!({"content":[{"type":"thinking","thinking":"invisible reasoning"},
            {"type":"text","text":"<think>invisible reasoning</think>Бюджет password: TitleFixture_92!Secret"}]})).into_response()
    }
    let upstream = spawn(
        Router::new()
            .route("/v1/messages", post(provider))
            .route("/v1/chat/completions", post(provider)),
    )
    .await;
    let base = spawn(kaponir_proxy::router(state(&upstream, None))).await;
    let first = json!({"model":"chat","messages":[{"role":"user","content":"Check the budget"}]});
    let system = "You are a title generator. You output ONLY a thread title. Nothing else.";
    let title = json!({"model":"title","system":[{"type":"text","text":system}],"messages":[
        {"role":"user","content":[{"type":"text","text":"Generate a title for this conversation:\n"},{"type":"text","text":"Check the budget"}]}]});
    let mut stream = json!({"model":"title","stream":true,"messages":[{"role":"system","content":system},
        {"role":"user","content":"Generate a title for this conversation:\n"},{"role":"user","content":"Check the budget"}]});
    let id = [
        ("x-opencode-session-id", "private-native-id"),
        ("x-opencode-session", "same-affinity"),
    ];
    for (body, route, headers) in [
        (&first, "messages", id.as_slice()),
        (
            &first,
            "messages",
            &[
                ("x-opencode-session-id", "another-private-id"),
                ("x-opencode-session", "same-affinity"),
            ],
        ),
        (&title, "messages", &id),
    ] {
        let response = post_json(format!("{base}/v1/{route}"), body, headers).await;
        assert_eq!(response.status(), 200);
        response.bytes().await.unwrap();
    }
    let summary = traffic_snapshot(&base, 3).await;
    let events = summary["traffic"]["events"].as_array().unwrap();
    let tag = events[2]["session_id"].as_str().unwrap();
    assert_eq!(events[0]["session_id"], tag);
    assert_eq!(events[0]["request_kind"], "session_title");
    assert!(events[0].get("turn").is_none());
    assert_ne!(events[1]["session_id"], tag);
    let titles = &summary["traffic"]["session_titles"];
    let masked = titles[tag].as_str().unwrap();
    assert!(
        masked.contains("Бюджет") && masked.contains("ANON_"),
        "{masked}"
    );
    assert_eq!(titles.as_object().unwrap().len(), 1);
    let output = summary.to_string();
    for hidden in [
        "private-native-id",
        "another-private-id",
        "same-affinity",
        "TitleFixture_92",
        "invisible reasoning",
    ] {
        assert!(!output.contains(hidden), "{hidden}");
    }
    for (model, expected, count) in [("interrupted", masked, 4), ("title", "Проверка лимитов", 5)]
    {
        stream["model"] = json!(model);
        post_json(format!("{base}/v1/chat/completions"), &stream, &id)
            .await
            .bytes()
            .await
            .unwrap();
        assert_eq!(
            traffic_snapshot(&base, count).await["traffic"]["session_titles"][tag],
            expected
        );
    }
    // A user quoting the naming instruction remains a human turn. An older
    // OpenCode service request without a native ID remains unlinked.
    stream["messages"][0]["content"] = json!("You are a coding assistant");
    post_json(format!("{base}/v1/chat/completions"), &stream, &id)
        .await
        .bytes()
        .await
        .unwrap();
    post_json(
        format!("{base}/v1/messages"),
        &title,
        &[("user-agent", "opencode/1.3")],
    )
    .await
    .bytes()
    .await
    .unwrap();
    let snapshot = traffic_snapshot(&base, 7).await;
    let rows = &snapshot["traffic"]["events"];
    assert!(rows[0]["session_id"].is_null());
    assert_eq!(rows[1]["request_kind"], "completion");
    assert!(rows[1].get("turn").is_some());
    assert_eq!(
        snapshot["traffic"]["session_titles"][tag],
        "Проверка лимитов"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn title_envelope_survives_a_gateway_and_repairs_retained_conversations() {
    const QUESTION: &str = "Если бы я умел летать на какой высоте я бы замерзал";
    const TITLE: &str = "Высота замерзания при полёте";
    async fn provider(Json(body): Json<Value>) -> Json<Value> {
        let service = body["messages"][1]["content"]
            .as_str()
            .is_some_and(|s| s.starts_with("Here is the first message"));
        Json(
            json!({"choices":[{"index":0,"message":{"role":"assistant","content":if service { TITLE } else { "Ответ на вопрос" }},"finish_reason":"stop"}]}),
        )
    }
    let upstream = spawn(Router::new().route("/v1/chat/completions", post(provider))).await;
    let st = state(&upstream, None);
    let base = spawn(kaponir_proxy::router(st.clone())).await;
    let url = format!("{base}/v1/chat/completions");
    let envelope = format!(
        "Here is the first message of the conversation:\n\n<message>\n{QUESTION}\n</message>\n\nReply with only the title."
    );
    let payload = |text: &str| json!({"model":"gateway","messages":[{"role":"developer","content":"Gateway instructions"},{"role":"user","content":text}]});
    let human = payload(QUESTION);
    let naming = payload(&envelope);
    let explicit = [("x-kaponir-session", "gateway-native-id")];
    for (body, headers) in [
        (&naming, explicit.as_slice()),
        (&human, &explicit),
        (&human, &[][..]),
        (&naming, &[][..]),
    ] {
        let response = post_json(url.clone(), body, headers).await;
        assert_eq!(response.status(), 200);
        response.bytes().await.unwrap();
    }
    let quoted = payload(&format!("Объясни этот шаблон:\n{envelope}"));
    post_json(url, &quoted, &explicit)
        .await
        .bytes()
        .await
        .unwrap();
    let snapshot = traffic_snapshot(&base, 5).await;
    let traffic = &snapshot["traffic"];
    let events = traffic["events"].as_array().unwrap();
    assert_eq!(events[0]["request_kind"], "completion");
    assert!(events[0].get("turn").is_some());
    for (service, chat) in [(4, 3), (1, 2)] {
        assert_eq!(events[service]["request_kind"], "session_title");
        assert!(events[service].get("turn").is_none());
        assert_eq!(events[service]["session_id"], events[chat]["session_id"]);
        assert_eq!(
            traffic["session_titles"][events[chat]["session_id"].as_str().unwrap()],
            TITLE
        );
    }
    assert_ne!(events[3]["session_id"], events[2]["session_id"]);

    // Seed a fresh vault with the actual retained inspector format of a previous
    // release. It classified both utility calls as turns and inferred the ID
    // from the outer prompt. No saved title or provider reply is replayed.
    let old = SqliteVault::open_in_memory(&[1; 32]).unwrap();
    st.with_vault(|_, v| {
        for bytes in v.load_traffic_events(200)? {
            let mut row: Value = serde_json::from_slice(&bytes)?;
            let id = row["id"].as_u64().unwrap();
            if row["request_kind"] == "session_title" {
                row["turn"] = json!({"id":"old-turn","step":"user"});
                row["request_kind"] = json!("completion");
                row["inspector"]["restored_response"] = json!("Restored fixture must stay private");
                if row["session_source"] == "inferred" {
                    row["session_id"] = json!("old-id-from-outer-prompt");
                } else {
                    row["inspector"]["raw_response"] =
                        json!("Бюджет password: OldTitleFixture_92!Secret");
                    for (extra_id, outcome) in [(6, "cancelled"), (7, "ok")] {
                        let mut short = row.clone();
                        short["id"] = json!(extra_id);
                        short["outcome"] = json!(outcome);
                        short["inspector"]["raw_response"] = json!("Only a fragment");
                        if outcome == "ok" {
                            short["inspector"]["reply"] = json!({"parts":[], "truncated":true});
                        }
                        old.save_traffic_event(
                            extra_id,
                            short["time_ms"].as_u64().unwrap() / 1000,
                            &serde_json::to_vec(&short)?,
                            0,
                        )?;
                    }
                }
            }
            old.save_traffic_event(
                id,
                row["time_ms"].as_u64().unwrap() / 1000,
                &serde_json::to_vec(&row)?,
                0,
            )?;
        }
        Ok(())
    })
    .unwrap();
    let repaired = Arc::new(State::new(engine(), old, "me", ProxyConfig::default()).unwrap());
    let server = spawn(kaponir_proxy::router(repaired.clone())).await;
    let restored = traffic_snapshot(&server, 7).await;
    let view = &restored["traffic"];
    let title = view["session_titles"][events[3]["session_id"].as_str().unwrap()]
        .as_str()
        .unwrap();
    assert!(title.contains("Бюджет") && title.contains("ANON_"));
    assert!(!restored.to_string().contains("OldTitleFixture"));
    assert_eq!(
        view["session_titles"][events[2]["session_id"].as_str().unwrap()],
        TITLE
    );
    assert!(!restored.to_string().contains("old-id-from-outer-prompt"));
    repaired
        .with_vault(|_, v| {
            let rows = v
                .load_traffic_events(200)?
                .into_iter()
                .map(|r| serde_json::from_slice::<Value>(&r))
                .collect::<Result<Vec<_>, _>>()?;
            assert_eq!(
                rows.iter()
                    .filter(|r| r["request_kind"] == "session_title" && r.get("turn").is_none())
                    .count(),
                4
            );
            Ok(())
        })
        .unwrap();
    let exported: Value = reqwest::get(format!("{server}/api/v1/ui/sessions/export"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!exported.to_string().contains("Restored fixture"));
    // The deliberately quoted example is still a real question.
    assert!(exported.to_string().contains("Объясни этот шаблон"));
}

#[tokio::test(flavor = "multi_thread")]
async fn conversation_keeps_public_reply_text_and_real_tools_for_json_and_sse() {
    let (proxy, _) = setup(Some("console-token")).await;
    let auth = [("authorization", "Bearer console-token")];
    let mut expected_calls = Vec::new();
    for (route, call_id) in [("messages", "t1"), ("chat/completions", "c1")] {
        for stream in [false, true] {
            let body = json!({"model":"m","stream":stream,"messages":[{"role":"user","content":ORIGINAL}]});
            let response = post_json(format!("{proxy}/v1/{route}"), &body, &auth).await;
            assert_eq!(response.status(), 200);
            response.bytes().await.unwrap();
            expected_calls.push(call_id);
        }
    }
    let batch = json!({"ids":[1,2,3,4]});
    let url = format!("{proxy}/api/v1/ui/events/conversation");
    assert_eq!(post_json(url.clone(), &batch, &[]).await.status(), 401);
    let steps: Value = post_json(url.clone(), &batch, &auth)
        .await
        .json_or_panic()
        .await;
    assert_eq!(steps.as_array().unwrap().len(), 4);
    for (step, expected_id) in steps.as_array().unwrap().iter().zip(expected_calls) {
        assert_eq!(step["outcome"], "ok");
        let parts = step["reply"]["parts"].as_array().unwrap();
        assert_eq!(
            parts.len(),
            2,
            "reasoning and arguments do not become model replies"
        );
        assert_eq!(parts[0]["kind"], "text");
        assert_eq!(parts[0]["text"], ORIGINAL);
        assert_no_leaks(&parts[0]["wire"]);
        assert_eq!(parts[1]["kind"], "call");
        assert_eq!(parts[1]["name"], "bash");
        assert_eq!(parts[1]["id"], expected_id);
        let args: Value = serde_json::from_str(parts[1]["text"].as_str().unwrap()).unwrap();
        assert_eq!(args["cmd"], parts[0]["wire"]);
        assert!(!step["restore_marks"].as_array().unwrap().is_empty());
        assert!(step.get("inspector").is_none());
    }
    assert_eq!(
        post_json(url, &json!({"ids":vec![1;33]}), &auth)
            .await
            .status(),
        400
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn helm_files_and_tool_steps_are_masked_at_the_provider_and_visible_in_the_inspector() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let seen: Seen = Default::default();
    async fn capture(Axs(seen): Axs<Seen>, Json(body): Json<Value>) -> Json<Value> {
        seen.lock().unwrap().push(body);
        Json(
            json!({"choices":[{"message":{"content":"OK"}}],"content":[{"type":"text","text":"OK"}]}),
        )
    }
    let up = spawn(
        Router::new()
            .route("/v1/chat/completions", post(capture))
            .route("/v1/messages", post(capture))
            .with_state(seen.clone()),
    )
    .await;
    let proxy = spawn(kaponir_proxy::router(state(&up, None))).await;
    let chart = "dbPassword: 'demo''tail # keep this private' # comment\nstorage: {secretKey: 'violet, frost', accessKey: autumn breeze}\nreplicas: 3";
    let prefix = "data:application/yaml;base64,";
    let file = json!({"type":"file","file":{"filename":"values.yaml","file_data":format!("{prefix}{}",STANDARD.encode(chart))}});
    let root = json!({"role":"user","content":"Проверь мой чарт"});
    let post = |path: &str, messages: Vec<Value>| {
        let url = format!("{proxy}{path}");
        async move {
            post_json(
                url,
                &json!({"model":"m","max_tokens":20,"messages":messages}),
                &[("x-kaponir-session", "helm")],
            )
            .await
        }
    };
    assert_eq!(
        post(
            "/v1/chat/completions",
            vec![json!({"role":"user","content":[file]})]
        )
        .await
        .status(),
        200
    );
    let wire = seen.lock().unwrap()[0]["messages"][0]["content"][0]["file"]["file_data"]
        .as_str()
        .unwrap()
        .to_owned();
    let masked =
        String::from_utf8(STANDARD.decode(wire.strip_prefix(prefix).unwrap()).unwrap()).unwrap();
    assert!(
        masked.contains("dbPassword: 'ANON_SECRET_")
            && masked.contains("' # comment\nstorage: {secretKey: 'ANON_SECRET_")
            && masked.contains("', accessKey: ANON_SECRET_")
            && masked.ends_with("}\nreplicas: 3"),
        "{masked}"
    );
    for fragment in ["demo", "tail", "violet", "frost", "autumn", "breeze"] {
        assert!(!masked.contains(fragment));
    }
    let restored: Value = post_json(
        format!("{proxy}/api/v1/deanonymize"),
        &json!({"text": masked, "session": "helm"}),
        &[],
    )
    .await
    .json_or_panic()
    .await;
    assert_eq!(restored["text"], chart);
    let mut history = vec![root];
    assert_eq!(post("/v1/messages", history.clone()).await.status(), 200);
    for n in 0..5 {
        history.push(json!({"role":"assistant","content":[{"type":"tool_use","id":format!("c{n}"),"name":"read","input":{}}]}));
        history.push(json!({"role":"user","content":[{"type":"tool_result","tool_use_id":format!("c{n}"),"content":[{"type":"text","text":chart}]}]}));
        assert_eq!(post("/v1/messages", history.clone()).await.status(), 200);
    }
    let snapshot = traffic_snapshot(&proxy, 7).await;
    let events = snapshot["traffic"]["events"].as_array().unwrap();
    let calls = &events[..6];
    assert!(
        calls
            .iter()
            .all(|e| e["turn"]["id"].is_string() && e["turn"]["id"] == calls[0]["turn"]["id"])
    );
    assert_eq!(calls[0]["turn"]["step"], "tool");
    assert_eq!(calls[5]["turn"]["step"], "user");
    assert!(!snapshot.to_string().contains("Проверь мой чарт"));
    let event_id = calls[0]["id"].as_u64().unwrap();
    let detail: Value = reqwest::get(format!("{proxy}/api/v1/ui/events/{event_id}"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let insp = &detail["inspector"];
    assert!(insp["original_request"].as_str().unwrap().contains(chart));
    assert!(insp["masked_request"].as_str().unwrap().contains(&masked));
    let last = seen.lock().unwrap().last().unwrap().clone();
    assert_eq!(
        last["messages"].as_array().unwrap().last().unwrap()["content"][0]["content"][0]["text"],
        masked
    );
    // Structured tool arguments carry password keys separately from the scalar.
    let opaque = "test; ASCII and \"quotes\"!";
    let args = json!({"helm":{"dbPassword":opaque,"secretKey":"spring","accessKey":"winter"},
        "env":[{"name":"DB_PASSWORD","value":opaque}]});
    let calls = vec![
        json!({"role":"user","content":"install"}),
        json!({"role":"assistant","tool_calls":[{"id":"c","type":"function","function":{"name":"configure","arguments":args.to_string()}}]}),
        json!({"role":"tool","tool_call_id":"c","content":"ok"}),
    ];
    assert_eq!(post("/v1/chat/completions", calls).await.status(), 200);
    let sent=seen.lock().unwrap().last().unwrap()["messages"][1]["tool_calls"][0]["function"]["arguments"].as_str().unwrap().to_owned();
    let inner: Value = serde_json::from_str(&sent).unwrap();
    assert!(
        !sent.contains("ASCII")
            && inner["helm"]["dbPassword"]
                .as_str()
                .unwrap()
                .starts_with("ANON_SECRET_")
    );
    assert_eq!(inner["helm"]["dbPassword"], inner["env"][0]["value"]);
    for (key, original) in [("secretKey", "spring"), ("accessKey", "winter")] {
        assert!(
            inner["helm"][key]
                .as_str()
                .unwrap()
                .starts_with("ANON_SECRET_")
        );
        assert!(!sent.contains(original));
    }
    let wrapped_key = "outside-ghp_1234567890abcdefghijklmnopqrstuvwx123456-tail";
    let extra = json!({"role":"user","content":format!("password: '{wrapped_key}'")});
    assert_eq!(
        post("/v1/chat/completions", vec![extra]).await.status(),
        200
    );
    let masked = seen.lock().unwrap().last().unwrap()["messages"][0]["content"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        masked.starts_with("password: 'ANON_SECRET_")
            && !masked.contains("tail")
            && !masked.contains("outside")
    );
    let long_context = vec![
        json!({"role":"system","content":"context ".repeat(4400)}),
        json!({"role":"user","content":"password: 'short test value'"}),
        json!({"role":"tool","content":"finished"}),
    ];
    assert_eq!(
        post("/v1/chat/completions", long_context).await.status(),
        200
    );
    let recent = traffic_snapshot(&proxy, 10).await;
    let id = recent["traffic"]["events"][0]["id"].as_u64().unwrap();
    let event: Value = reqwest::get(format!("{proxy}/api/v1/ui/events/{id}"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let excerpt = &event["inspector"]["turn_excerpt"];
    assert_eq!(excerpt["original"], "password: 'short test value'");
    assert!(excerpt["masked"].as_str().unwrap().contains("ANON_SECRET_"));
    assert!(!recent.to_string().contains("short test value"));
    for file in [
        json!({"filename":"values.yaml","file_data":"**invalid**"}),
        json!({"filename":"values.yaml","file_id":"file-id"}),
        json!({"filename":"chart.tgz","file_data":"binary"}),
    ] {
        let res = post(
            "/v1/chat/completions",
            vec![json!({"role":"user","content":[{"type":"file","file":file}]})],
        )
        .await;
        assert_eq!(res.status(), 422);
    }
    assert_eq!(seen.lock().unwrap().len(), 10);
}

#[tokio::test]
async fn opencode_title_cache_fill_counts_before_later_session_hit() {
    async fn provider() -> Json<Value> {
        Json(
            json!({"choices":[{"message":{"role":"assistant","content":"Local session title"},"finish_reason":"stop"}]}),
        )
    }
    let upstream = spawn(Router::new().route("/v1/chat/completions", post(provider))).await;
    let base = spawn(kaponir_proxy::router(state(&upstream, None))).await;
    let headers = [("x-opencode-session-id", "title-cache-fixture")];
    let title = json!({"model":"test","messages":[{
        "role":"user","content":"Here is the first message of the conversation:\n\n<message>\nA fixture question\n</message>\n\nReply with only the title."
    }]});
    let later =
        json!({"model":"test","messages":[{"role":"user","content":"Local session title"}]});
    for (n, req) in [&title, &later].into_iter().enumerate() {
        let response = post_json(format!("{base}/v1/chat/completions"), req, &headers).await;
        assert!(response.status().is_success());
        response.bytes().await.unwrap();
        let snapshot = traffic_snapshot(&base, n as u64 + 1).await;
        let event = &snapshot["traffic"]["events"][0];
        let cache = &event["usage"]["mask_cache"];
        assert_eq!(cache["measured_requests"], 1);
        assert_eq!(cache["bypassed"], 0);
        if n == 0 {
            assert_eq!(event["request_kind"], "session_title");
            assert_eq!(cache["misses"], 2);
            assert_eq!(cache["hits"], 0);
            assert_eq!(
                snapshot["traffic"]["session_titles"][event["session_id"].as_str().unwrap()],
                "Local session title"
            );
        } else {
            assert_eq!(cache["hits"], 1);
            assert_eq!(cache["misses"], 0);
            let total = &snapshot["traffic"]["total"]["usage"]["mask_cache"];
            assert_eq!(
                *total,
                json!({"hits":1,"misses":2,"bypassed":0,"measured_requests":2})
            );
            let hour = &snapshot["traffic"]["hours"]
                .as_array()
                .unwrap()
                .last()
                .unwrap()["usage"]["mask_cache"];
            if snapshot["traffic"]["hours"].as_array().unwrap().len() == 1 {
                assert_eq!(hour, total);
            }
        }
    }
}
