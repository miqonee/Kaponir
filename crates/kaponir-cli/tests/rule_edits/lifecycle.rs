//! Decisions must stay consistent across processes, expiry, and manual rule edits.
use super::{
    interfaces::{cli, post},
    *,
};
use kaponir_core::rules::RuleAction;
use kaponir_proxy::RuleSet;
use serde_json::Value;

fn vault(home: &Home) -> SqliteVault {
    SqliteVault::open(&home.vault_path(), &home.master_key().unwrap()).unwrap()
}

async fn rows(base: &str) -> Vec<Value> {
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("{base}/journal?status=all"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test]
async fn live_proxy_sees_cli_changes_and_recovers_after_invalid_toml() {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let id = journal_fixture(home, "BirchFixture");
    let (st, base, server) = fixture.serve().await;
    let plain = json!({"text":"notify BirchFixture tonight","session":"shared"});
    assert_eq!(
        post(&base, "anonymize", plain.clone(), 200).await["text"],
        plain["text"]
    );
    let old = st.engine();
    cli(home, &["mask", &id.to_string(), "--scope", "team"]);
    let current = post(
        &base,
        "journal/decide",
        json!({"action":"mask","ids":[id],"scope":"team"}),
        200,
    )
    .await;
    assert_eq!(current["already_covered"], true);
    let active = st.engine();
    assert!(!Arc::ptr_eq(&active, &old));
    assert_ne!(
        post(&base, "anonymize", plain.clone(), 200).await["text"],
        plain["text"]
    );
    let fresh = json!({"text":"notify BirchFixture today","commit":true});
    assert_ne!(
        post(&base, "ui/mask", fresh.clone(), 200).await["text"],
        fresh["text"]
    );
    assert!(Arc::ptr_eq(&active, &st.engine()));
    let path = home.rules_path(Scope::Team);
    let saved = fs::read(&path).unwrap();
    fs::write(&path, "[[invalid").unwrap();
    for route in ["ui/mask", "anonymize"] {
        let fail = post(&base, route, fresh.clone(), 503).await;
        assert_eq!(fail["error"]["message"], "rule_refresh_failed");
    }
    let proxy = base.strip_suffix("/api/v1").unwrap();
    // An invalid input file stops the proxy before forwarding or parsing
    // an upstream request. No upstream is configured in this fixture.
    for route in [
        "v1/messages",
        "v1/chat/completions",
        "v1/responses",
        "p/local/v1/messages",
    ] {
        let fail = post(proxy, route, json!({}), 503).await;
        assert_eq!(fail["error"]["message"], "rule_refresh_failed");
    }
    assert!(Arc::ptr_eq(&active, &st.engine()));
    fs::write(&path, saved).unwrap();
    assert_ne!(
        post(&base, "ui/mask", fresh.clone(), 200).await["text"],
        fresh["text"]
    );
    let rev = RuleSet::file_revision(&home.scope_file(Scope::Team).unwrap()).unwrap();
    fixture
        .0
        .set_rule_disabled(Scope::Team, 0, &rev, true)
        .unwrap();
    assert_eq!(
        post(&base, "ui/mask", fresh.clone(), 200).await["text"],
        fresh["text"]
    );
    server.abort();
}

#[tokio::test]
async fn purge_preserves_active_and_disabled_rules_and_never_reuses_ids() {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let first = journal_fixture(home, "BirchFixture");
    let second = journal_fixture(home, "PineFixture");
    let (_, base, server) = fixture.serve().await;
    post(
        &base,
        "journal/decide",
        json!({"ids":[first,second],"scope":"team","action":"mask"}),
        200,
    )
    .await;
    post(
        &base,
        &format!("ui/review/detector/{second}/rollback"),
        json!({}),
        200,
    )
    .await;
    let path = home.rules_path(Scope::Team);
    let old = fs::read_to_string(&path).unwrap();
    assert_eq!(vault(home).purge_journal(-1).unwrap(), 2);
    let next = journal_fixture(home, "MapleFixture");
    assert!(next > second);
    post(
        &base,
        "journal/decide",
        json!({"ids":[next],"scope":"team","action":"mask"}),
        200,
    )
    .await;
    post(
        &base,
        &format!("ui/review/detector/{next}/rollback"),
        json!({}),
        200,
    )
    .await;
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .starts_with(old.trim_end())
    );
    let file = home.scope_file(Scope::Team).unwrap();
    assert_eq!(file.rules.len(), 3);
    assert_eq!(file.rules.iter().filter(|r| !r.disabled).count(), 1);
    assert!(
        file.rules
            .iter()
            .any(|r| r.value.as_deref() == Some("BirchFixture") && !r.disabled)
    );
    server.abort();
}

#[test]
fn upgrade_reserves_old_toml_ids_when_the_journal_is_empty() {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let mut rule = project("OldFixture");
    rule.id = "review-93-legacy".into();
    rule.disabled = true;
    home.add_rule(Scope::Team, rule).unwrap();
    home.recover_decisions(&vault(home)).unwrap();
    assert!(journal_fixture(home, "NewFixture") > 93);
}

#[tokio::test]
async fn unowned_mask_and_keep_reopen_only_when_the_last_covering_rule_is_gone() {
    for keep in [false, true] {
        let fixture = Fixture::new();
        let home = &fixture.0.home;
        let id = journal_fixture(home, "BirchFixture");
        let mut rule = project("BirchFixture");
        let action = if keep {
            rule.action = RuleAction::Keep;
            rule.kind = "KEEP".into();
            "keep"
        } else {
            "mask"
        };
        let closed = if keep { "kept" } else { "masked" };
        home.add_rule(Scope::Team, rule.clone()).unwrap();
        let (_, base, server) = fixture.serve().await;
        let target = format!("ui/review/detector/{id}");
        let decision = json!({"ids":[id],"action":action,"kind":"PROJ","scope":"team"});
        assert_eq!(
            post(&base, &format!("{target}/{action}"), decision.clone(), 200).await["already_covered"],
            true
        );
        post(&base, &format!("{target}/rollback"), json!({}), 400).await;
        rule.id = "another".into();
        home.add_rule(Scope::Personal, rule).unwrap();
        home.remove_rule(Scope::Team, 0).unwrap();
        assert_eq!(rows(&base).await[0]["status"], closed);
        let rev = RuleSet::file_revision(&home.scope_file(Scope::Personal).unwrap()).unwrap();
        fixture
            .0
            .set_rule_disabled(Scope::Personal, 0, &rev, true)
            .unwrap();
        assert_eq!(journal_fixture(home, "BirchFixture"), id);
        assert_eq!(rows(&base).await[0]["status"], "open");
        post(&base, &format!("{target}/reopen"), json!({}), 200).await;
        post(&base, &format!("{target}/{action}"), decision.clone(), 200).await;
        post(&base, "journal/decide", decision, 200).await;
        assert_eq!(rows(&base).await[0]["status"], closed);
        assert!(home.scope_file(Scope::Personal).unwrap().rules[0].disabled);
        assert_eq!(home.scope_file(Scope::Team).unwrap().rules.len(), 1);
        server.abort();
    }
}

#[test]
fn cli_reopens_a_legacy_acknowledgement_without_claiming_the_manual_rule() {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let id = journal_fixture(home, "BirchFixture");
    home.add_rule(Scope::Team, project("BirchFixture")).unwrap();
    let v = vault(home);
    v.set_journal_status(id, "masked").unwrap();
    v.put_app_record(
        &format!("review-decision:detector:{id}"),
        "review-decision",
        br#"{"action":"mask","scope":"team","kind":"PROJ","created":42,"rule_id":null}"#,
    )
    .unwrap();
    home.remove_rule(Scope::Team, 0).unwrap();
    cli(home, &["mask", &id.to_string(), "--scope", "team"]);
    let file = home.scope_file(Scope::Team).unwrap();
    assert_eq!(file.rules.len(), 1);
    assert_eq!(file.rules[0].id, format!("review-{id}"));
    assert_eq!(v.journal_row(id).unwrap().unwrap().status, "masked");
}
