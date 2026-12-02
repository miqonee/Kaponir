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
