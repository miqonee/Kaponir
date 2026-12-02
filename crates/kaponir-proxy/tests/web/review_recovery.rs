use super::*;
use kaponir_core::{Category, Vault, journal::JournalEntry, score::Verdict};
use tokio::sync::Notify;

fn journal(v: &mut SqliteVault, value: &str, status: &str) -> String {
    v.record(&JournalEntry {
        kind: "PROJ".into(),
        category: Category::Infra,
        recognizer: "fixture".into(),
        shape: "x".into(),
        value: value.into(),
        context: format!("Synthetic example: {value}"),
        context_span: None,
        probability: 0.5,
        applied: Verdict::Uncertain,
        evidence: vec![],
    })
    .unwrap();
    let id = v.journal_id("PROJ", value).unwrap().unwrap();
    v.set_journal_status(id, status).unwrap();
    format!("detector:{id}")
}

async fn serve_vault(v: SqliteVault) -> (Arc<State>, String) {
    let st = Arc::new(
        State::new(engine(&[], None), v, "me", ProxyConfig::default())
            .unwrap()
            .with_control(Box::<MemControl>::default()),
    );
    let endpoint = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", endpoint.local_addr().unwrap());
    let router = kaponir_proxy::router(st.clone());
    tokio::spawn(async move { axum::serve(endpoint, router).await.unwrap() });
    (st, base)
}

#[tokio::test]
async fn recent_history_has_the_same_page_and_pins_the_old_order() {
    let mut v = SqliteVault::open_in_memory(&[3; 32]).unwrap();
    for i in 0..1002 {
        journal(&mut v, &format!("FixtureHistory{i}"), "dismissed");
    }
    let key = journal(&mut v, "StillPendingFixture", "open");
    let (_, base) = serve_vault(v).await;
    let review = format!("{base}/api/v1/ui/review");
    let (_, normal) = call(
        "GET",
        format!("{review}?status=history&stable=true&limit=1000"),
        None,
    )
    .await;
    let (_, reference) = call(
        "GET",
        format!("{review}?status=history&sort=full_recent&stable=true&limit=1000"),
        None,
    )
    .await;
    for k in ["total", "pending", "snapshot", "items"] {
        assert!(normal[k] == reference[k], "mismatch: {k}");
    }
    assert_eq!(normal["total"], 1002);
    assert_eq!(normal["pending"], 1);
    assert_eq!(normal["items"].as_array().unwrap().len(), 1000);
    let id = key.strip_prefix("detector:").unwrap();
    assert_eq!(
        call(
            "POST",
            format!("{review}/detector/{id}/dismiss"),
            Some(json!({}))
        )
        .await
        .0,
        200
    );
    let sid = normal["snapshot"].as_str().unwrap();
    let (_, tail) = call(
        "GET",
        format!("{review}?status=history&snapshot={sid}&limit=500&offset=1000"),
        None,
    )
    .await;
    assert_eq!(tail["total"], 1002);
    assert_eq!(tail["items"].as_array().unwrap().len(), 2);
    let (_, pending) = call("GET", format!("{review}?status=pending"), None).await;
    assert_eq!(pending["total"], 0);
}

#[tokio::test]
async fn a_rule_published_during_normal_api_slot_wait_excludes_only_covered_targets() {
    let reached = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let reviewed = Arc::new(Mutex::new(Vec::<String>::new()));
    let model = {
        let reached = reached.clone();
        let release = release.clone();
        let reviewed = reviewed.clone();
        move |axum::Json(body): axum::Json<Value>| {
            let reached = reached.clone();
            let release = release.clone();
            let reviewed = reviewed.clone();
            async move {
                let input: Value =
                    serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
                let result = if input["source"].is_string() {
                    // A real document-discovery job owns the one shared API slot.
                    reached.notify_one();
                    release.notified().await;
                    json!({"candidates":[]})
                } else {
                    let candidates = input["items"].as_array().unwrap();
                    let decisions=candidates.iter().map(|item| {
                        reviewed.lock().unwrap().push(item["value"].as_str().unwrap().to_owned());
                        json!({"id":item["id"],"verdict":"review","reason":"Synthetic fixture."})
                    }).collect::<Vec<_>>();
                    json!({"decisions":decisions})
                };
                axum::Json(
                    json!({"choices":[{"finish_reason":"stop","message":{"content":result.to_string()}}]}),
                )
            }
        }
    };
    let endpoint = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/v1/chat/completions",
        endpoint.local_addr().unwrap()
    );
    tokio::spawn(async move {
        axum::serve(
            endpoint,
            axum::Router::new().route("/v1/chat/completions", axum::routing::post(model)),
        )
        .await
        .unwrap()
    });
    let mut v = SqliteVault::open_in_memory(&[4; 32]).unwrap();
    let covered = journal(&mut v, "CoveredReviewFixture", "open");
    let useful = journal(&mut v, "UsefulReviewFixture", "open");
    let (_, base) = serve_vault(v).await;
    let api = format!("{base}/api/v1/ui");
    let (s, r) = call(
        "PUT",
        format!("{api}/analysis"),
        Some(json!({"settings":{
            "provider":"api","model":"fixture-only","url":url,"enabled":true,
            "parallelism":1,"background":false,"auto_review":false
        }})),
    )
    .await;
    assert_eq!(s, 200, "{r}");
    let (s,r)=call("POST",format!("{api}/analysis/documents"),Some(json!({"documents":[{
        "name":"notification-fixture.txt","text":"An innocuous local-only benchmark of the review queue."}]}))).await;
    assert_eq!(s, 200, "{r}");
    tokio::time::timeout(std::time::Duration::from_secs(5), reached.notified())
        .await
        .unwrap();
    let (s, job) = call(
        "POST",
        format!("{api}/review/jobs"),
        Some(json!({"keys":[covered,useful],"model_source":"analysis"})),
    )
    .await;
    assert_eq!(s, 200, "{job}");
    let id = job["id"].as_str().unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let (_, jobs) = call("GET", format!("{api}/jobs"), None).await;
            if jobs["api_active"] == 1
                && jobs["model_activity"][id]["calls"]
                    .as_array()
                    .is_some_and(|calls| calls.iter().any(|call| call["phase"] == "waiting_slot"))
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
    let (s, r) = call(
        "POST",
        format!("{base}/api/v1/rules"),
        Some(json!({"scope":"team","rule":{"kind":"PROJ","value":"CoveredReviewFixture"}})),
    )
    .await;
    assert_eq!(s, 200, "{r}");
    release.notify_one();
    let done = tokio::time::timeout(std::time::Duration::from_secs(6), async {
        loop {
            let (_, job) = call("GET", format!("{api}/review/jobs/{id}"), None).await;
            if matches!(job["state"].as_str(), Some("succeeded" | "failed")) {
                break job;
            }
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(done["state"], "succeeded", "{done}");
    assert_eq!(done["processed"], 1, "{done}");
    assert_eq!(done["total"], 1, "{done}");
    assert_eq!(done["skipped"], 1, "{done}");
    assert_eq!(done["results"][&covered], "skipped", "{done}");
    assert_eq!(*reviewed.lock().unwrap(), ["UsefulReviewFixture"]);
}
