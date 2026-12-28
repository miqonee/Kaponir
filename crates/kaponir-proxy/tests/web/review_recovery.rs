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
async fn cached_coverage_follows_rules_repeat_observations_and_status_changes() {
    let mut v = SqliteVault::open_in_memory(&[8; 32]).unwrap();
    let value = "RepeatedFixture";
    let key = journal(&mut v, value, "open");
    let id = key.strip_prefix("detector:").unwrap().parse().unwrap();
    let (st, base) = serve_vault(v).await;
    let check = |count: usize| {
        let api = format!("{base}/api/v1/ui");
        async move {
            let (_, info) = call("GET", format!("{api}/info"), None).await;
            let (_, queue) = call("GET", format!("{api}/review?status=pending"), None).await;
            let (_, history) = call("GET", format!("{api}/review?status=history"), None).await;
            assert_eq!(info["review_pending"], count);
            assert_eq!(queue["total"], count);
            assert_eq!(history["pending"], count);
            assert_eq!(history["total"], 1 - count);
        }
    };
    check(1).await;
    let rule = json!({"scope":"team","rule":{"kind":"PROJ","regex":"example: (RepeatedFixture)"}});
    assert_eq!(
        call("POST", format!("{base}/api/v1/rules"), Some(rule))
            .await
            .0,
        200
    );
    check(0).await;
    // A second observation prevents a single excerpt from proving full coverage.
    st.with_vault(|_, v| {
        journal(v, value, "open");
        Ok(())
    })
    .unwrap();
    check(1).await;
    for (status, count) in [("dismissed", 0), ("open", 1)] {
        st.with_vault(|_, v| Ok(v.set_journal_status(id, status)?))
            .unwrap();
        check(count).await;
    }
    let literal = json!({"scope":"team","rule":{"kind":"PROJ","value":value}});
    assert_eq!(
        call("POST", format!("{base}/api/v1/rules"), Some(literal))
            .await
            .0,
        200
    );
    check(0).await;
    assert_eq!(
        call("DELETE", format!("{base}/api/v1/rules/team/1"), None)
            .await
            .0,
        200
    );
    check(1).await;
}

#[tokio::test]
async fn warm_job_pages_and_summary_match_full_results() {
    let (st, base) = serve_vault(SqliteVault::open_in_memory(&[9; 32]).unwrap()).await;
    let api = format!("{base}/api/v1/ui");
    st.with_vault(|_,v| {
        for i in 0..12 {
            let row = json!({"id":format!("id-{i}"), "state":"succeeded","name":format!("Run {i}"),"updated":i});
            v.put_app_record(&format!("job:{i}"),"review-job-succeeded",&serde_json::to_vec(&row)?)?;
        }
        Ok(())
    }).unwrap();
    let url = format!("{api}/jobs?offset=6&limit=2&family=review");
    let (_, first) = call("GET", url.clone(), None).await;
    let (_, next) = call("GET", url.clone(), None).await;
    assert_eq!(first["total"], 12);
    assert_eq!(first["jobs"][0]["name"], "Run 5");
    assert_eq!(next["jobs"], first["jobs"]);
    assert_eq!(next["preview"], first["preview"]);
    st.with_vault(|_, v| Ok(v.delete_app_record("job:5")?))
        .unwrap();
    let (_, refreshed) = call("GET", url, None).await;
    assert_eq!(refreshed["jobs"][0]["name"], "Run 4");
    let (_, full) = call("GET", format!("{api}/learning"), None).await;
    let (_, summary) = call("GET", format!("{api}/learning?summary_only=true"), None).await;
    assert_eq!(summary["summary"]["pending"], full["summary"]["pending"]);
    assert!(full["entries"].is_array() && full["jobs"].is_array());
    assert!(summary.get("entries").is_none() && summary.get("jobs").is_none());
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

#[tokio::test]
async fn compare_occurrences_is_bounded_read_only_and_scoped_to_the_original_group() {
    let v = SqliteVault::open_in_memory(&[9; 32]).unwrap();
    for (name, score, scope, kind, value, proposal) in [
        ("one", 0.6, "team", "PROJ", "Sample-A", "mask"),
        ("two", 0.7, "team", "PROJ", "Sample-A", "mask"),
        ("three", 0.7, "personal", "PROJ", "Sample-A", "mask"),
        ("four", 0.7, "team", "NAME", "Sample-A", "mask"),
        ("five", 0.7, "team", "PROJ", "Sample-B", "keep"),
    ] {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let id = format!("learning:entry:{name}");
        let item = json!({"id":id,"job_id":format!("document/{name}"),"source":name,
            "value":value,"quote":format!("private excerpt: {value}"),"created":now,"updated":now,
            "kind":kind,"scope":scope,"state":"pending","model":"m","classifier":"m",
            "categorization_state":"succeeded","classification_action":proposal,
            "extraction_confidence":0.6,"classification_confidence":score,
            "reason":"","rule_id":"","automatic":false});
        v.put_app_record(
            &id,
            "learning-entry-pending",
            &serde_json::to_vec(&item).unwrap(),
        )
        .unwrap();
    }
    let (_, base) = serve_vault(v).await;
    let api = format!("{base}/api/v1/ui/review");
    let (_, before) = call("GET", format!("{api}?status=pending"), None).await;
    let group = before["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["occurrence_keys"].is_array())
        .unwrap();
    assert_eq!(group["occurrence_keys"].as_array().unwrap().len(), 2);
    assert_ne!(
        group["proposal_conflict"], true,
        "a score difference is not a verdict conflict"
    );
    let body = json!({"key":group["key"],"expected_excerpt":group["excerpt_id"],
        "keys":["learning:learning:entry:two","learning:learning:entry:one"]});
    let (status, page) = call("POST", format!("{api}/compare"), Some(body.clone())).await;
    assert_eq!(status, 200, "{page}");
    let rows = page["items"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["proposal"]["action"], "mask");
    assert!(
        rows[0]["classification"].as_f64().unwrap() > rows[1]["classification"].as_f64().unwrap()
    );
    assert_eq!(rows[0]["detection"], rows[1]["detection"]);
    assert!(rows[0]["review"].is_null());
    assert!(!page.to_string().contains("Sample-A"));
    assert!(!page.to_string().contains("private excerpt"));
    for name in ["three", "four", "five", "missing"] {
        let mut changed = body.clone();
        changed["keys"][1] = json!(format!("learning:learning:entry:{name}"));
        assert_eq!(
            call("POST", format!("{api}/compare"), Some(changed))
                .await
                .0,
            400
        );
    }
    let mut stale = body.clone();
    stale["expected_excerpt"] = json!("0".repeat(64));
    assert_eq!(
        call("POST", format!("{api}/compare"), Some(stale)).await.0,
        400
    );
    for bad_keys in [
        json!([]),
        json!(["detector:2", "detector:2"]),
        json!((0..11).map(|i| format!("detector:{i}")).collect::<Vec<_>>()),
    ] {
        let mut invalid = body.clone();
        invalid["keys"] = bad_keys;
        assert_eq!(
            call("POST", format!("{api}/compare"), Some(invalid))
                .await
                .0,
            400
        );
    }
    let (_, after) = call("GET", format!("{api}?status=pending"), None).await;
    assert_eq!(after["items"], before["items"]);
}

#[tokio::test]
async fn selection_membership_and_close_receipt_use_the_right_ids_after_refresh() {
    // Distinct learning sources can contain the same exact value.
    let seed = |v: &SqliteVault, name: &str, offset: u64| {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let id = format!("learning:entry:{name}");
        let row = json!({"id":id,"job_id":format!("document/{name}"),"source":name,"created":now,"updated":now+offset,
            "value":"GroupedFixture","quote":"Example: GroupedFixture","kind":"PROJ","scope":"team",
            "model":"","classifier":"","state":"pending","reason":"","rule_id":"","automatic":false});
        v.put_app_record(
            &id,
            "learning-entry-pending",
            &serde_json::to_vec(&row).unwrap(),
        )
        .unwrap();
    };
    let v = SqliteVault::open_in_memory(&[8; 32]).unwrap();
    seed(&v, "first", 500);
    seed(&v, "second", 300);
    let old = "learning:learning:entry:first";
    let (st, base) = serve_vault(v).await;
    let api = format!("{base}/api/v1/ui/review");
    let (code, snapshot) = call(
        "POST",
        format!("{api}/selection"),
        Some(json!({"status":"pending"})),
    )
    .await;
    assert_eq!(code, 200, "{snapshot}");
    let snap = snapshot["snapshot"].as_str().unwrap();
    st.with_vault(|_, v| {
        seed(v, "later", 5000);
        seed(v, "backdated", 0);
        Ok(())
    })
    .unwrap();
    let (code, page) = call(
        "GET",
        format!("{api}?status=pending&selection_snapshot={snap}"),
        None,
    )
    .await;
    assert_eq!(code, 200, "{page}");
    let group = &page["items"][0];
    assert_ne!(group["key"], old, "{group}");
    assert_eq!(group["occurrence_keys"].as_array().unwrap().len(), 4);
    assert_eq!(group["selection_groups"][old]["size"], 2);
    assert_eq!(
        group["selection_groups"][old]["ids"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let (code, r) = call(
        "POST",
        format!("{api}/learning/{}/reject", group["id"].as_str().unwrap()),
        Some(
            json!({"occurrences":group["occurrence_keys"],"expected_excerpt":group["excerpt_id"]}),
        ),
    )
    .await;
    assert_eq!(code, 200, "{r}");
    assert_eq!(r["closed_keys"].as_array().unwrap().len(), 4);
    assert!(r["closed_keys"].as_array().unwrap().contains(&json!(old)));
}

#[tokio::test]
async fn pending_page_keeps_matching_decisions_and_the_exact_group_order() {
    let mut v = SqliteVault::open_in_memory(&[9; 32]).unwrap();
    let old = journal(&mut v, "Archived", "dismissed");
    let current = journal(&mut v, "Current", "open");
    journal(&mut v, "Second", "open");
    // Two decisions and two candidates: scanning the complete decision set
    // would parse the unrelated archived payload too.
    v.put_app_record(
        &format!("review-decision:{old}"),
        "review-decision",
        b"unrelated invalid JSON",
    )
    .unwrap();
    v.put_app_record(
        &format!("review-decision:{current}"),
        "review-decision",
        br#"{"rule_id":"r1"}"#,
    )
    .unwrap();
    let (_, base) = serve_vault(v).await;
    let url = format!("{base}/api/v1/ui/review?status=pending&sort=recent&stable=true&limit=1");
    let (code, first) = call("GET", format!("{url}&q="), None).await;
    assert_eq!(code, 200, "{first}");
    assert_eq!(first["total"], 2);
    assert_eq!(first, call("GET", url.clone(), None).await.1);
    let sid = first["snapshot"].as_str().unwrap();
    let (code, next) = call("GET", format!("{url}&snapshot={sid}&offset=1"), None).await;
    assert_eq!(code, 200, "{next}");
    assert_ne!(first["items"][0]["key"], next["items"][0]["key"]);
    assert_eq!(next["snapshot"], sid);
    let (code, filtered) = call("GET", format!("{url}&q=cUrRenT"), None).await;
    assert_eq!(code, 200, "{filtered}");
    assert_eq!(filtered["total"], 1);
    assert_eq!(filtered["items"][0]["key"], current);
    assert_eq!(filtered["items"][0]["decision"]["rule_id"], "r1");
}

#[tokio::test]
async fn compact_history_tracks_members_and_independent_decisions_across_pages() {
    let v = SqliteVault::open_in_memory(&[4; 32]).unwrap();
    // Keep the relative order and survive the background 30-day cleanup between pages.
    let start = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        - 6;
    for (i, name) in ["a", "b", "c", "c", "other", "other"].iter().enumerate() {
        let id = format!("learning:entry:test{i}");
        let value = format!("/src/{name}");
        let row = json!({"id":id,"job_id":format!("document/{}/{i}/{}",i/4,i+1),
            "source":"same-name.txt","created":start+i as u64,"updated":start+i as u64,
            "value":value,"quote":value,"kind":"PATH","scope":"team","state":"rejected",
            "model":"","classifier":"","reason":"human_keep","rule_id":"","automatic":false});
        v.put_app_record(
            &id,
            "learning-entry-rejected",
            &serde_json::to_vec(&row).unwrap(),
        )
        .unwrap();
    }
    let (st, base) = serve_vault(v).await;
    let url = format!("{base}/api/v1/ui/review?status=history&compact=true&stable=true&limit=1");
    let (_, head) = call("GET", url.clone(), None).await;
    assert_eq!(head["total"], 2, "{head}");
    assert_eq!(head["record_count"], 6);
    let snap = head["snapshot"].as_str().unwrap();
    let (_, tail) = call("GET", format!("{url}&offset=1&snapshot={snap}"), None).await;
    assert_eq!(tail["items"][0]["folder_group"]["files"], 3);
    assert_eq!(
        tail["items"][0]["occurrence_keys"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    let (_, reference) = call("GET", format!("{url}&offset=1&sort=full_recent"), None).await;
    for field in ["total", "pending", "snapshot", "items", "record_count"] {
        assert_eq!(tail[field], reference[field], "{field}");
    }
    // This write does not touch the entry itself. The warm index must split
    // the group even if every entry's clock and nonce remain unchanged.
    st.with_vault(|_, v| {
        Ok(v.put_app_record(
            "review-decision:learning:learning:entry:test5",
            "review-decision",
            br#"{"action":"keep","scope":"personal"}"#,
        )?)
    })
    .unwrap();
    let (_, changed) = call("GET", url, None).await;
    assert_eq!(changed["total"], 3, "{changed}");
    assert!(changed["items"][0]["occurrence_keys"].is_null());
}
