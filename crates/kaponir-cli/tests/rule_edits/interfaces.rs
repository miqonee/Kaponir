//! Exercise the same journal row through the standalone CLI and both HTTP APIs.
use super::*;
use serde_json::Value;
use std::process::Command;

fn cli(home: &Home, args: &[&str]) {
    let output = Command::new(env!("CARGO_BIN_EXE_kaponir"))
        .arg("--home")
        .arg(&home.dir)
        .arg("review")
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

async fn post(base: &str, path: &str, body: Value, expected: u16) -> Value {
    let res = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("{base}/{path}"))
        .json(&body)
        .send()
        .await
        .unwrap();
    let code = res.status();
    let body: Value = res.json().await.unwrap();
    assert_eq!(code, expected, "{path}: {body}");
    body
}

#[tokio::test]
async fn first_cli_and_journal_rules_can_be_undone_from_review() {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let first = journal_fixture(home, "BirchFixture");
    let second = journal_fixture(home, "MapleFixture");
    cli(home, &["mask", &first.to_string(), "--scope", "team"]);
    let (_, base, server) = fixture.serve().await;
    post(
        &base,
        "journal/decide",
        json!({"ids":[first], "scope":"team","action":"mask"}),
        200,
    )
    .await;
    post(
        &base,
        "journal/decide",
        json!({"ids":[second], "scope":"team","action":"keep"}),
        200,
    )
    .await;
    server.abort();
    let _ = server.await;
    cli(home, &["keep", &second.to_string(), "--scope", "team"]);
    let (st, base, server) = fixture.serve().await;
    assert_eq!(home.scope_file(Scope::Team).unwrap().rules.len(), 2);
    assert!(masked(&st.engine(), "BirchFixture"));
    for id in [first, second] {
        let path = format!("ui/review/detector/{id}/rollback");
        for _ in 0..2 {
            assert_eq!(post(&base, &path, json!({}), 200).await["state"], "open");
        }
    }
    assert!(
        home.scope_file(Scope::Team)
            .unwrap()
            .rules
            .iter()
            .all(|r| r.disabled)
    );
    assert!(!masked(&st.engine(), "BirchFixture"));
    server.abort();
}

#[tokio::test]
async fn cli_domain_owns_only_the_domain_it_added() {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    home.set_corp_domains(Scope::Team, &["existing.example".into()])
        .unwrap();
    let first = journal_fixture(home, "birchzone.example");
    let second = journal_fixture(home, "existing.example");
    cli(
        home,
        &[
            "mask",
            &first.to_string(),
            &second.to_string(),
            "--kind",
            "DOM",
            "--scope",
            "team",
        ],
    );
    let corp = home.scope_file(Scope::Team).unwrap().corp;
    assert_eq!(corp.domain_rule_ids.len(), 1);
    assert!(corp.domain_rule_ids.contains_key("birchzone.example"));
    let (_, base, server) = fixture.serve().await;
    post(
        &base,
        &format!("ui/review/detector/{second}/rollback"),
        json!({}),
        400,
    )
    .await;
    post(
        &base,
        &format!("ui/review/detector/{first}/rollback"),
        json!({}),
        200,
    )
    .await;
    assert_eq!(
        home.scope_file(Scope::Team).unwrap().corp.domains,
        ["existing.example"]
    );
    server.abort();
}

#[tokio::test]
async fn cli_and_journal_share_template_and_dismissal_semantics() {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let id = journal_fixture(home, "BirchFixture");
    cli(home, &["dismiss", &id.to_string()]);
    let (_, base, server) = fixture.serve().await;
    post(
        &base,
        "journal/decide",
        json!({"action":"dismiss","ids":[id]}),
        200,
    )
    .await;
    post(
        &base,
        &format!("ui/review/detector/{id}/reopen"),
        json!({}),
        200,
    )
    .await;
    assert_eq!(
        post(
            &base,
            "journal/template",
            json!({"scope":"team","template":"{PROJ}"}),
            200
        )
        .await["closed"],
        1
    );
    server.abort();
    let _ = server.await;
    cli(home, &["template", "{PROJ}", "--scope", "team"]);
    assert_eq!(home.scope_file(Scope::Team).unwrap().rules.len(), 1);
}

#[tokio::test]
async fn mixed_approval_validates_the_whole_revision_before_publishing() {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let project = journal_fixture(home, "BirchFixture");
    let domain = journal_fixture_kind(home, "birchzone.example", "DOM");
    let mut manual = super::project("ManualFixture");
    manual.id = format!("review-{project}");
    home.add_rule(Scope::Team, manual).unwrap();
    let path = home.rules_path(Scope::Team);
    let initial = fs::read(&path).unwrap();
    let (st, base, server) = fixture.serve().await;
    let first = st.engine();
    let body = json!({"action":"mask","ids":[domain,project],"scope":"team"});
    let err = post(&base, "journal/decide", body.clone(), 409).await;
    assert_eq!(err["error"]["message"], "rule_was_edited");
    assert_eq!(fs::read(&path).unwrap(), initial);
    assert!(Arc::ptr_eq(&st.engine(), &first));
    let vault = SqliteVault::open(&home.vault_path(), &home.master_key().unwrap()).unwrap();
    assert_eq!(vault.journal(Some("open"), 5).unwrap().len(), 2);
    assert_eq!(vault.app_record_count("review-decision").unwrap(), 0);
    home.remove_rule(Scope::Team, 0).unwrap();
    for _ in 0..2 {
        assert_eq!(
            post(&base, "journal/decide", body.clone(), 200).await["closed"],
            2
        );
    }
    let file = home.scope_file(Scope::Team).unwrap();
    assert_eq!(file.rules.len(), 1);
    assert_eq!(file.corp.domains, ["birchzone.example"]);
    assert_eq!(file.corp.domain_rule_ids.len(), 1);
    assert!(masked(&st.engine(), "BirchFixture"));
    assert!(masked(&st.engine(), "birchzone.example"));
    assert_eq!(vault.app_record_count("review-decision").unwrap(), 2);
    post(
        &base,
        &format!("ui/review/detector/{project}/rollback"),
        json!({}),
        200,
    )
    .await;
    assert!(masked(&st.engine(), "birchzone.example"));
    post(
        &base,
        &format!("ui/review/detector/{domain}/rollback"),
        json!({}),
        200,
    )
    .await;
    assert_eq!(vault.journal(Some("open"), 5).unwrap().len(), 2);
    assert!(
        home.scope_file(Scope::Team)
            .unwrap()
            .corp
            .domains
            .is_empty()
    );
    server.abort();
}

#[tokio::test]
async fn all_three_interfaces_save_the_same_email_selector() {
    use kaponir_core::rules::MatchType;
    let mut saved = Vec::new();
    for interface in ["cli", "journal", "review"] {
        let fixture = Fixture::new();
        let home = &fixture.0.home;
        let id = journal_fixture_kind(home, "BirchFixture@example.net", "EMAIL");
        let body = json!({"action":"mask","ids":[id],"kind":"EMAIL","scope":"team"});
        if interface == "cli" {
            cli(
                home,
                &[
                    "mask",
                    &id.to_string(),
                    "--kind",
                    "email",
                    "--scope",
                    "team",
                ],
            );
        }
        let (_, base, server) = fixture.serve().await;
        if interface == "review" {
            post(
                &base,
                &format!("ui/review/detector/{id}/mask"),
                body.clone(),
                200,
            )
            .await;
        }
        post(&base, "journal/decide", body, 200).await;
        let file = home.scope_file(Scope::Team).unwrap();
        assert_eq!(file.rules.len(), 1);
        assert_eq!(file.rules[0].match_type, MatchType::Email);
        saved.push(json!(file.rules[0]));
        post(
            &base,
            &format!("ui/review/detector/{id}/rollback"),
            json!({}),
            200,
        )
        .await;
        assert!(home.scope_file(Scope::Team).unwrap().rules[0].disabled);
        server.abort();
        let _ = server.await;
    }
    for pair in saved.windows(2) {
        assert_eq!(pair[0], pair[1]);
    }
}

#[tokio::test]
async fn automatic_decisions_have_explicit_thresholds_and_reversible_ownership() {
    use kaponir_core::{rules::RuleAction, s1::RuleClassification};
    use kaponir_proxy::decisions::journal::{Journal, automatic::Policy};
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let id = journal_fixture(home, "BirchFixture");
    let vault = SqliteVault::open(&home.vault_path(), &home.master_key().unwrap()).unwrap();
    let journal = Journal::local(&fixture.0, &vault);
    let rows = journal.candidates(&[id]).unwrap();
    let mut results = [RuleClassification {
        explicit_action: true,
        action: RuleAction::Mask,
        scope: Scope::Team,
        kind: "PROJ".into(),
        confidence: 0.85,
        source: "fixture".into(),
    }];
    assert!(
        journal
            .classified(&rows, &[], Policy::Cli, true, 0.85)
            .is_err()
    );
    let api = journal
        .classified(&rows, &results, Policy::Api, true, 0.85)
        .unwrap();
    assert_eq!(api.auto_saved, 0);
    assert_eq!(json!(api.items)[0]["sensitive"], true);
    for (source, confidence) in [("fixture", f32::INFINITY), ("heuristic", 1.0)] {
        results[0].source = source.into();
        results[0].confidence = confidence;
        for policy in [Policy::Cli, Policy::Api] {
            assert_eq!(
                journal
                    .classified(&rows, &results, policy, true, 0.85)
                    .unwrap()
                    .auto_saved,
                0
            );
        }
    }
    assert!(home.scope_file(Scope::Team).unwrap().rules.is_empty());
    assert_eq!(vault.journal(Some("open"), 1).unwrap().len(), 1);
    results[0].source = "fixture".into();
    results[0].confidence = 0.85;
    let cli = journal
        .classified(&rows, &results, Policy::Cli, true, 0.85)
        .unwrap();
    assert_eq!(cli.auto_saved, 1);
    assert!(json!(cli.items)[0].get("sensitive").is_none());
    assert_eq!(vault.journal_row(id).unwrap().unwrap().status, "masked");
    let (_, base, server) = fixture.serve().await;
    post(
        &base,
        &format!("ui/review/detector/{id}/rollback"),
        json!({}),
        200,
    )
    .await;
    assert_eq!(vault.journal_row(id).unwrap().unwrap().status, "open");
    assert!(home.scope_file(Scope::Team).unwrap().rules[0].disabled);
    server.abort();
}

#[tokio::test]
async fn unavailable_classifier_never_auto_saves_the_cli_fallback() {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let id = journal_fixture(home, "BirchFixture");
    let result = Command::new(env!("CARGO_BIN_EXE_kaponir"))
        .arg("--home")
        .arg(&home.dir)
        .args(["review", "--auto-save", "--json"])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["items"][0]["id"], id);
    assert_eq!(report["auto_saved"], 0);
    let (_, base, server) = fixture.serve().await;
    for path in ["journal/auto-review", "ui/journal/auto-review"] {
        let err = post(&base, path, json!({"auto_save":true}), 400).await;
        assert_eq!(err["error"]["message"], "categorization_disabled");
    }
    assert!(home.scope_file(Scope::Team).unwrap().rules.is_empty());
    let vault = SqliteVault::open(&home.vault_path(), &home.master_key().unwrap()).unwrap();
    assert_eq!(vault.journal_row(id).unwrap().unwrap().status, "open");
    server.abort();
}

#[tokio::test]
async fn keep_cannot_override_a_manual_mask_on_a_pending_finding() {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let id = journal_fixture(home, "BirchFixture");
    home.add_rule(Scope::Team, project("BirchFixture")).unwrap();
    let path = home.rules_path(Scope::Team);
    let initial = fs::read(&path).unwrap();
    let (st, base, server) = fixture.serve().await;
    for path in [
        "journal/decide".into(),
        format!("ui/review/detector/{id}/keep"),
    ] {
        let response = post(
            &base,
            &path,
            json!({"action":"keep","ids":[id],"scope":"team"}),
            400,
        )
        .await;
        assert_eq!(response["error"]["message"], "rule_action_conflict");
        assert_eq!(response["error"]["details"]["requested_action"], "keep");
        assert_eq!(
            response["error"]["details"]["active_rule"]["id"],
            "BirchFixture"
        );
    }
    assert!(masked(&st.engine(), "BirchFixture"));
    server.abort();
    let _ = server.await;
    let result = Command::new(env!("CARGO_BIN_EXE_kaponir"))
        .arg("--home")
        .arg(&home.dir)
        .args(["review", "keep", &id.to_string(), "--scope", "team"])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("rule_action_conflict"));
    assert_eq!(fs::read(&path).unwrap(), initial);
    let vault = SqliteVault::open(&home.vault_path(), &home.master_key().unwrap()).unwrap();
    assert_eq!(vault.journal_row(id).unwrap().unwrap().status, "open");
    assert_eq!(vault.app_record_count("review-decision").unwrap(), 0);
}

#[test]
fn automatic_duplicates_validate_all_occurrences_before_writing() {
    use kaponir_core::{rules::RuleAction, s1::RuleClassification};
    use kaponir_proxy::decisions::journal::{Journal, automatic::Policy};
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let ids =
        ["PROJ", "SVC", "MODULE"].map(|kind| journal_fixture_kind(home, "BirchFixture", kind));
    let vault = SqliteVault::open(&home.vault_path(), &home.master_key().unwrap()).unwrap();
    let journal = Journal::local(&fixture.0, &vault);
    let rows = journal.candidates(&ids).unwrap();
    assert_eq!(rows.len(), 3);
    let mut results = vec![
        RuleClassification {
            explicit_action: true,
            action: RuleAction::Mask,
            scope: Scope::Team,
            kind: "PROJ".into(),
            confidence: 0.98,
            source: "fixture".into()
        };
        3
    ];
    results[2].action = RuleAction::Keep;
    // A concurrent dismissal of the second occurrence invalidates the shared
    // rule. Neither the first occurrence nor its opposite may be saved.
    vault.set_journal_status(rows[1].id, "dismissed").unwrap();
    let stale = journal
        .classified(&rows, &results, Policy::Api, true, 0.85)
        .unwrap();
    assert_eq!(stale.auto_saved, 0);
    assert!(home.scope_file(Scope::Team).unwrap().rules.is_empty());
    assert_eq!(
        vault.journal_row(rows[0].id).unwrap().unwrap().status,
        "open"
    );
    vault.set_journal_status(rows[1].id, "open").unwrap();
    let report = journal
        .classified(&rows, &results, Policy::Api, true, 0.85)
        .unwrap();
    assert_eq!(report.auto_saved, 2);
    assert!(report.items[0].auto_saved && report.items[1].auto_saved);
    assert!(!report.items[2].auto_saved);
    assert_eq!(home.scope_file(Scope::Team).unwrap().rules.len(), 1);
    assert_eq!(
        vault.journal_row(rows[2].id).unwrap().unwrap().status,
        "open"
    );
    assert_eq!(vault.app_record_count("review-decision").unwrap(), 1);
}
