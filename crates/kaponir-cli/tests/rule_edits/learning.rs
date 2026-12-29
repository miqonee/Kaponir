//! Exercise both public learning routes with an encrypted, pre-transition record.
use super::{interfaces::post, *};
use serde_json::Value;

const ID: &str = "learning:entry:birch";
const VALUE: &str = "BirchFixture";

fn vault(home: &Home) -> SqliteVault {
    SqliteVault::open(&home.vault_path(), &home.master_key().unwrap()).unwrap()
}

fn seed(home: &Home, id: &str, value: &str) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let entry = json!({"id":id,"job_id":"test-job","source":"fixture.md","created":now,"updated":now,
        "value":value,"quote":format!("project {value}"),"kind":"PROJ","scope":"team","model":"fixture","classifier":"",
        "state":"pending","reason":"","rule_id":format!("learn-{id}"),"automatic":false});
    vault(home)
        .put_app_record(
            id,
            "learning-entry-pending",
            &serde_json::to_vec(&entry).unwrap(),
        )
        .unwrap();
}

async fn get(base: &str, path: &str) -> Value {
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("{base}/ui/{path}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn check(base: &str, state: &str, hidden: bool) {
    for (path, key) in [("learning", "entries"), ("review?status=all", "items")] {
        let response = get(base, path).await;
        let item = response[key]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["value"] == VALUE)
            .unwrap();
        assert_eq!(item["state"], state, "{path} {item}");
    }
    let text = post(base, "ui/mask", json!({"text":VALUE}), 200).await;
    assert_eq!(text["text"] != VALUE, hidden, "{text}");
}

async fn act(base: &str, route: &str, action: &str, expected: u16) -> Value {
    post(
        base,
        &format!("ui/{route}/{ID}/{action}"),
        json!({"kind":"PROJ","scope":"team"}),
        expected,
    )
    .await
}

const ROUTES: [(&str, &str, &str); 2] = [
    ("review/learning", "mask", "learning"),
    ("learning", "approve", "review/learning"),
];

#[tokio::test]
async fn stale_negative_actions_never_undo_an_approval() {
    for (via, approve, other) in ROUTES {
        let fixture = Fixture::new();
        let home = &fixture.0.home;
        seed(home, ID, VALUE);
        let (_, base, server) = fixture.serve().await;
        assert_eq!(act(&base, via, approve, 200).await["state"], "active");
        check(&base, "active", true).await;
        let path = home.rules_path(Scope::Team);
        let before = fs::read(&path).unwrap();
        for action in ["reject", "reject", "keep"] {
            let result = act(&base, other, action, 400).await;
            let expected = if action == "keep" {
                "rule_action_conflict"
            } else {
                "entry_not_pending"
            };
            assert_eq!(result["error"]["message"], expected);
            assert_eq!(fs::read(&path).unwrap(), before);
            assert_eq!(vault(home).app_record_count("learning-block").unwrap(), 0);
            check(&base, "active", true).await;
        }
        server.abort();
        let _ = server.await;
        let (_, base, server) = fixture.serve().await;
        check(&base, "active", true).await;
        assert_eq!(
            act(&base, other, "rollback", 200).await["state"],
            "rolled_back"
        );
        assert_eq!(act(&base, via, "rollback", 200).await["updated"], 0);
        check(&base, "rolled_back", false).await;
        assert_eq!(vault(home).app_record_count("learning-block").unwrap(), 1);
        server.abort();
    }
}

#[tokio::test]
async fn lost_ownership_reopens_for_manual_approval_only() {
    for (i, cause) in ["edit", "disable", "delete"].into_iter().enumerate() {
        let fixture = Fixture::new();
        let home = &fixture.0.home;
        seed(home, ID, VALUE);
        let (_, base, server) = fixture.serve().await;
        let (via, approve, other) = ROUTES[i % 2];
        act(&base, via, approve, 200).await;
        let path = home.rules_path(Scope::Team);
        match cause {
            "delete" => {
                home.remove_rule(Scope::Team, 0).unwrap();
            }
            "disable" => {
                let rev =
                    kaponir_proxy::RuleSet::file_revision(&home.scope_file(Scope::Team).unwrap())
                        .unwrap();
                fixture
                    .0
                    .set_rule_disabled(Scope::Team, 0, &rev, true)
                    .unwrap();
            }
            _ => fs::write(
                &path,
                fs::read_to_string(&path)
                    .unwrap()
                    .replace(VALUE, "CedarManual"),
            )
            .unwrap(),
        }
        let edited = fs::read(&path).ok();
        check(&base, "pending", false).await;
        server.abort();
        let _ = server.await;
        let (st, base, server) = fixture.serve().await;
        check(&base, "pending", false).await;
        assert!(
            get(&base, "review?status=pending").await["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["value"] == VALUE)
        );
        for route in [other, via] {
            assert_eq!(
                act(&base, route, "rollback", 400).await["error"]["message"],
                "rule_was_edited"
            );
            assert_eq!(vault(home).app_record_count("learning-block").unwrap(), 0);
            assert_eq!(fs::read(&path).ok(), edited);
        }
        assert_eq!(act(&base, via, approve, 200).await["state"], "active");
        check(&base, "active", true).await;
        act(&base, other, "rollback", 200).await;
        check(&base, "rolled_back", false).await;
        if cause == "edit" {
            assert!(masked(&st.engine(), "CedarManual"));
        }
        server.abort();
    }
}

#[tokio::test]
async fn substitute_mask_or_keep_never_grants_rollback() {
    for cause in ["rename", "keep", "scope", "substitute"] {
        let scope = if cause == "scope" {
            Scope::Personal
        } else {
            Scope::Team
        };
        let fixture = Fixture::new();
        let home = &fixture.0.home;
        seed(home, ID, VALUE);
        let (_, base, server) = fixture.serve().await;
        act(&base, "learning", "approve", 200).await;
        server.abort();
        let _ = server.await;
        let mut rule = home.remove_rule(Scope::Team, 0).unwrap();
        match cause {
            "rename" => rule.id = "manual-owner".into(),
            "keep" => rule.action = kaponir_core::rules::RuleAction::Keep,
            "scope" => {}
            _ => rule = project(VALUE),
        }
        home.add_rule(scope, rule).unwrap();
        let before = fs::read(home.rules_path(scope)).unwrap();
        let (_, base, server) = fixture.serve().await;
        check(&base, "covered", cause != "keep").await;
        for route in ["learning", "review/learning"] {
            act(&base, route, "rollback", 400).await;
            act(&base, route, "reject", 400).await;
            assert_eq!(vault(home).app_record_count("learning-block").unwrap(), 0);
            assert_eq!(fs::read(home.rules_path(scope)).unwrap(), before);
        }
        home.remove_rule(scope, 0).unwrap();
        check(&base, "pending", false).await;
        server.abort();
    }
}

#[tokio::test]
async fn job_rollback_reports_independent_outcomes_and_retries() {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let second = "learning:entry:pine";
    seed(home, ID, VALUE);
    seed(home, second, "PineFixture");
    let (st, base, server) = fixture.serve().await;
    for key in [ID, second] {
        post(&base, &format!("ui/learning/{key}/approve"), json!({}), 200).await;
    }
    let file = home.rules_path(Scope::Team);
    fs::write(
        &file,
        fs::read_to_string(&file)
            .unwrap()
            .replace(VALUE, "ManualFixture"),
    )
    .unwrap();
    for updated in [1, 0] {
        let r = post(&base, "ui/learning/test-job/rollback-job", json!({}), 200).await;
        assert_eq!(r["updated"], updated, "{r}");
        assert_eq!(r["failed"], 1);
        assert_eq!(r["ok"], false);
        assert_eq!(r["results"][0]["id"], ID);
        assert_eq!(r["results"][0]["error"], "rule_was_edited");
        assert_eq!(r["results"][1]["state"], "rolled_back");
        assert!(masked(&st.engine(), "ManualFixture"));
        assert!(!masked(&st.engine(), "PineFixture"));
        assert_eq!(vault(home).app_record_count("learning-block").unwrap(), 1);
    }
    server.abort();
}

#[tokio::test]
async fn explicit_negative_decisions_are_idempotent_across_routes() {
    for intent in ["keep", "reject"] {
        let fixture = Fixture::new();
        let home = &fixture.0.home;
        seed(home, ID, VALUE);
        let (_, base, server) = fixture.serve().await;
        assert_eq!(
            act(&base, "learning", intent, 200).await["state"],
            "rejected"
        );
        assert_eq!(
            act(&base, "review/learning", intent, 200).await["updated"],
            0
        );
        act(&base, "learning", "rollback", 400).await;
        assert_eq!(vault(home).app_record_count("learning-block").unwrap(), 1);
        assert!(!home.rules_path(Scope::Team).exists());
        check(&base, "rejected", false).await;
        server.abort();
    }
}
