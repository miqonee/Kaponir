//! Execute the real HTTP handler and terminate the child without unwinding.
//! The parent reopens the same files and checks startup recovery.
use super::*;
use kaponir_core::rules::Rule;
use kaponir_proxy::{RuleChange, RuleEditError, RuleSet, decisions::Prepared, discovery};
use serde_json::Value;
use std::process::Command;

const STOPPED: i32 = 73;

struct StopAtPublish {
    inner: HomeControl,
    before: bool,
}

impl kaponir_proxy::RuleReader for StopAtPublish {
    fn rules(&self) -> anyhow::Result<Vec<RuleSet>> {
        self.inner.rules()
    }
}

impl kaponir_proxy::DecisionStore for StopAtPublish {
    fn prepare_decision<'a>(
        &'a self,
        scope: Scope,
        revision: Option<&'a str>,
        change: RuleChange<'a>,
    ) -> Result<Prepared<'a>, RuleEditError> {
        let mut prepared = self.inner.prepare_decision(scope, revision, change)?;
        let publish = prepared.publish;
        prepared.publish = Box::new(move || {
            if !self.before {
                publish()?;
            }
            std::process::exit(STOPPED)
        });
        Ok(prepared)
    }
}

impl kaponir_proxy::RuleEditor for StopAtPublish {
    fn add_rule(&self, s: Scope, r: Rule) -> anyhow::Result<()> {
        self.inner.add_rule(s, r)
    }
    fn remove_rule(&self, s: Scope, i: usize) -> anyhow::Result<Rule> {
        self.inner.remove_rule(s, i)
    }
    fn set_corp_domains(&self, s: Scope, d: &[String]) -> anyhow::Result<()> {
        self.inner.set_corp_domains(s, d)
    }
    fn build_engine(&self) -> anyhow::Result<Engine> {
        self.inner.build_engine()
    }
}

impl kaponir_proxy::PackManager for StopAtPublish {}

impl kaponir_proxy::SettingsTransfer for StopAtPublish {}

impl kaponir_proxy::S1Settings for StopAtPublish {}

fn vault(home: &Home) -> SqliteVault {
    SqliteVault::open(&home.vault_path(), &home.master_key().unwrap()).unwrap()
}

fn interrupt(home: &Home, operation: &str) {
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "recovery::interrupted_review_and_discovery",
            "--nocapture",
        ])
        .env("KAPONIR_TEST_INTERRUPTED_DECISION", operation)
        .current_dir(&home.dir)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(STOPPED),
        "{operation}: {output:?}"
    );
    assert_eq!(
        vault(home)
            .app_record_count("rule-decision-pending")
            .unwrap(),
        1
    );
}

async fn post(base: &str, path: &str, payload: Value) -> Value {
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("{base}/{path}"))
        .json(&payload)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let data: Value = response.json().await.unwrap();
    assert_eq!(status, 200, "{data}");
    data
}

async fn child(operation: &str) {
    let home = Home::new(std::env::current_dir().unwrap());
    let control = StopAtPublish {
        inner: HomeControl {
            home: Home::new(home.dir.clone()),
        },
        before: operation == "before",
    };
    let (_st, base, _server) = serve(&home, Box::new(control)).await;
    if operation == "discover" {
        let report = discovery::load(&vault(&home)).unwrap().report();
        post(
            &base,
            "ui/discover/apply",
            json!({"saved":true,"ids":[report.suggestions[0].id],"scope":"team"}),
        )
        .await;
    } else {
        let id = vault(&home).journal(None, 1).unwrap()[0].id;
        let action = if operation == "rollback" {
            "rollback"
        } else {
            "mask"
        };
        let kind = if operation == "domain" { "DOM" } else { "PROJ" };
        post(
            &base,
            &format!("ui/review/detector/{id}/{action}"),
            json!({"scope":"team","kind":kind}),
        )
        .await;
    }
    panic!("expected to stop at the file publication boundary");
}

#[tokio::test]
async fn interrupted_review_and_discovery() {
    if let Ok(operation) = std::env::var("KAPONIR_TEST_INTERRUPTED_DECISION") {
        return child(&operation).await;
    }
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let id = journal_fixture(home, "BirchFixture");
    let status = || vault(home).journal_row(id).unwrap().unwrap().status;
    let path = home.rules_path(Scope::Team);
    let decision = || {
        vault(home)
            .app_record(&format!("review-decision:detector:{id}"))
            .unwrap()
    };
    interrupt(home, "before");
    home.recover_decisions(&vault(home)).unwrap();
    assert_eq!(status(), "open");
    assert!(!path.exists() && decision().is_none());

    interrupt(home, "mask");
    assert_eq!(status(), "open");
    assert!(path.exists() && decision().is_none());
    {
        let (st, base, server) = fixture.serve().await;
        assert_eq!(status(), "masked");
        assert!(masked(&st.engine(), "BirchFixture"));
        let owner = decision().unwrap();
        let file = fs::read(&path).unwrap();
        post(
            &base,
            &format!("ui/review/detector/{id}/mask"),
            json!({"scope":"team","kind":"PROJ"}),
        )
        .await;
        assert_eq!(decision().unwrap(), owner);
        assert_eq!(fs::read(&path).unwrap(), file);
        server.abort();
        let _ = server.await;
    }
    interrupt(home, "rollback");
    assert_eq!(status(), "masked");
    let (st, base, server) = fixture.serve().await;
    assert_eq!(status(), "open");
    assert!(!masked(&st.engine(), "BirchFixture"));
    let file = fs::read(&path).unwrap();
    post(
        &base,
        &format!("ui/review/detector/{id}/rollback"),
        json!({}),
    )
    .await;
    assert_eq!(fs::read(&path).unwrap(), file);
    assert_eq!(
        vault(home)
            .app_record_count("rule-decision-pending")
            .unwrap(),
        0
    );
    server.abort();
    let _ = server.await;

    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let documents = serde_json::from_value::<Vec<kaponir_core::discover::Document>>(
        json!([{"name":"budget","text":"Budget: 250 USD"}]),
    )
    .unwrap();
    let report = kaponir_core::discover::analyze(&fixture.0.build_engine().unwrap(), &documents);
    let id = report.suggestions[0].id.clone();
    discovery::update(&vault(home), |p| {
        p.merge(&report).map_err(anyhow::Error::msg)
    })
    .unwrap();
    interrupt(home, "discover");
    assert!(discovery::load(&vault(home)).unwrap().feedback.is_empty());
    let (_, base, server) = fixture.serve().await;
    let profile = discovery::load(&vault(home)).unwrap();
    assert_eq!(profile.feedback.len(), 1);
    assert_eq!(profile.feedback[0].id, id);
    assert!(profile.feedback[0].sensitive);
    let file = fs::read(home.rules_path(Scope::Team)).unwrap();
    post(
        &base,
        "ui/discover/apply",
        json!({"saved":true,"ids":[id],"scope":"team"}),
    )
    .await;
    assert_eq!(fs::read(home.rules_path(Scope::Team)).unwrap(), file);
    assert_eq!(discovery::load(&vault(home)).unwrap().feedback.len(), 1);
    server.abort();
    let _ = server.await;
}

#[test]
fn recovery_never_overwrites_a_newer_file_or_a_newer_journal_decision() {
    for change_file in [true, false] {
        let fixture = Fixture::new();
        let home = &fixture.0.home;
        let id = journal_fixture(home, "BirchFixture");
        interrupt(home, "mask");
        let v = vault(home);
        let path = home.rules_path(Scope::Team);
        if change_file {
            let text = fs::read_to_string(&path).unwrap();
            let edited = text.replace("BirchFixture", "ManualFixture");
            assert_ne!(text, edited);
            fs::write(&path, edited).unwrap();
        } else {
            v.set_journal_status(id, "dismissed").unwrap();
        }
        let current = fs::read(&path).unwrap();
        home.recover_decisions(&v).unwrap();
        home.recover_decisions(&v).unwrap();
        assert_eq!(current, fs::read(&path).unwrap());
        assert_eq!(
            v.journal_row(id).unwrap().unwrap().status,
            if change_file { "open" } else { "dismissed" }
        );
        assert!(
            v.app_record(&format!("review-decision:detector:{id}"))
                .unwrap()
                .is_none()
        );
        assert_eq!(v.app_record_count("rule-decision-pending").unwrap(), 0);
        let notice = json!(
            kaponir_proxy::decisions::last_skipped_recovery(&v)
                .unwrap()
                .unwrap()
        );
        assert_eq!(
            notice["reason"],
            if change_file {
                "revision_changed"
            } else {
                "source_changed"
            }
        );
        assert_eq!(notice["operation"], "journal");
        assert_eq!(notice["scope"], "team");
        assert!(notice["at_ms"].as_u64().unwrap() > 0);
        assert_eq!(notice.as_object().unwrap().len(), 4);
    }
}

#[tokio::test]
async fn unrelated_edit_in_same_scope_keeps_rules_and_leaves_one_private_notice() {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let id = journal_fixture(home, "BirchFixture");
    assert!(
        kaponir_proxy::decisions::last_skipped_recovery(&vault(home))
            .unwrap()
            .is_none()
    );
    interrupt(home, "mask");
    home.add_rule(Scope::Team, project("ManualFixture"))
        .unwrap();
    let file = home.rules_path(Scope::Team);
    let bytes = fs::read(&file).unwrap();
    let (_, base, server) = fixture.serve().await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let info = client
        .get(format!("{base}/ui/info"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let notice = &info["last_skipped_recovery"];
    assert_eq!(notice["reason"], "revision_changed");
    assert_eq!(notice.as_object().unwrap().len(), 4);
    server.abort();
    let _ = server.await;
    let out = Command::new(env!("CARGO_BIN_EXE_kaponir"))
        .arg("--home")
        .arg(&home.dir)
        .arg("stats")
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("journal recovery skipped in team"));
    for token in ["BirchFixture", "ManualFixture"] {
        assert!(!stdout.contains(token));
        assert!(!notice.to_string().contains(token));
    }
    let v = vault(home);
    assert_eq!(v.app_record_count("rule-decision-skipped").unwrap(), 1);
    assert_eq!(
        notice,
        &json!(
            kaponir_proxy::decisions::last_skipped_recovery(&v)
                .unwrap()
                .unwrap()
        )
    );
    assert_eq!(v.journal_row(id).unwrap().unwrap().status, "open");
    assert_eq!(home.scope_file(Scope::Team).unwrap().rules.len(), 2);
    assert_eq!(fs::read(file).unwrap(), bytes);
}

#[tokio::test]
async fn recovered_domain_keeps_its_rollback_identity() {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let id = journal_fixture(home, "birchzone.example");
    interrupt(home, "domain");
    let (_, base, server) = fixture.serve().await;
    let v = vault(home);
    assert_eq!(v.journal_row(id).unwrap().unwrap().status, "masked");
    let owner: Value = serde_json::from_slice(
        &v.app_record(&format!("review-decision:detector:{id}"))
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    let corp = home.scope_file(Scope::Team).unwrap().corp;
    assert_eq!(corp.domain_rule_ids["birchzone.example"], owner["rule_id"]);
    post(
        &base,
        "journal/decide",
        json!({"action":"mask","ids":[id],"scope":"team","kind":"DOM"}),
    )
    .await;
    assert_eq!(
        home.scope_file(Scope::Team).unwrap().corp.domain_rule_ids,
        corp.domain_rule_ids
    );
    post(
        &base,
        &format!("ui/review/detector/{id}/rollback"),
        json!({}),
    )
    .await;
    assert_eq!(v.journal_row(id).unwrap().unwrap().status, "open");
    let corp = home.scope_file(Scope::Team).unwrap().corp;
    assert!(corp.domains.is_empty() && corp.domain_rule_ids.is_empty());
    server.abort();
    let _ = server.await;
}

#[test]
fn cli_review_resumes_an_interrupted_batch_without_duplicates() {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let first = journal_fixture(home, "BirchFixture");
    interrupt(home, "mask");
    let second = journal_fixture(home, "MapleFixture");
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_kaponir"))
            .arg("--home")
            .arg(&home.dir)
            .args([
                "review",
                "mask",
                "--scope",
                "team",
                &first.to_string(),
                &second.to_string(),
                &second.to_string(),
            ])
            .output()
            .unwrap()
    };
    for _ in 0..2 {
        let out = run();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let v = vault(home);
        assert!(v.journal(Some("open"), 5).unwrap().is_empty());
        assert_eq!(v.journal(Some("masked"), 5).unwrap().len(), 2);
        assert_eq!(home.scope_file(Scope::Team).unwrap().rules.len(), 2);
        assert_eq!(v.app_record_count("rule-decision-pending").unwrap(), 0);
    }
}

#[tokio::test]
async fn journal_retries_must_match_the_active_kind_and_scope() {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let id = journal_fixture(home, "BirchFixture");
    let other = journal_fixture(home, "MapleFixture");
    let (_, base, server) = fixture.serve().await;
    let request = |scope: &str, kind: &str, ids: Vec<i64>| {
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(format!("{base}/journal/decide"))
            .json(&json!({"action":"mask","scope":scope,"kind":kind,"ids":ids}))
            .send()
    };
    assert_eq!(
        request("team", "svc", vec![id]).await.unwrap().status(),
        200
    );
    let path = home.rules_path(Scope::Team);
    let saved = fs::read(&path).unwrap();
    for (scope, kind, status) in [
        ("team", "SVC", 200),
        ("team", "PROJ", 409),
        ("personal", "SVC", 409),
    ] {
        assert_eq!(
            request(scope, kind, vec![id]).await.unwrap().status(),
            status
        );
        let out = Command::new(env!("CARGO_BIN_EXE_kaponir"))
            .arg("--home")
            .arg(&home.dir)
            .args([
                "review",
                "mask",
                "--scope",
                scope,
                "--kind",
                kind,
                &id.to_string(),
            ])
            .output()
            .unwrap();
        assert_eq!(out.status.success(), status == 200);
    }
    // Validate the closed part of a mixed batch before applying any open row.
    assert_eq!(
        request("team", "PROJ", vec![other, id])
            .await
            .unwrap()
            .status(),
        409
    );
    assert_eq!(
        vault(home).journal_row(other).unwrap().unwrap().status,
        "open"
    );
    assert_eq!(fs::read(&path).unwrap(), saved);
    assert!(home.scope_file(Scope::Personal).unwrap().rules.is_empty());
    fs::write(&path, "").unwrap();
    assert_eq!(
        request("team", "SVC", vec![id]).await.unwrap().status(),
        409
    );
    assert_eq!(fs::read(&path).unwrap(), b"");
    server.abort();
}

#[tokio::test]
async fn rolled_back_review_can_be_decided_again_from_the_journal_and_cli() {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let id = journal_fixture(home, "BirchFixture");
    let target = format!("ui/review/detector/{id}");
    let file = || home.scope_file(Scope::Team).unwrap().rules;
    let (st, base, server) = fixture.serve().await;
    post(&base, &format!("{target}/keep"), json!({"scope":"team"})).await;
    post(&base, &format!("{target}/rollback"), json!({})).await;
    let original = file();
    assert!(original[0].disabled);

    for _ in 0..2 {
        post(
            &base,
            "journal/decide",
            json!({
                "action":"mask","ids":[id],"kind":"SVC","scope":"team"
            }),
        )
        .await;
    }
    let rules = file();
    assert_eq!(rules.len(), 2);
    assert_eq!(json!(rules[0]), json!(original[0]));
    assert_ne!(rules[0].id, rules[1].id);
    assert!(masked(&st.engine(), "BirchFixture"));
    post(&base, &format!("{target}/rollback"), json!({})).await;
    assert!(file().iter().all(|r| r.disabled));
    assert!(!masked(&st.engine(), "BirchFixture"));
    server.abort();
    let _ = server.await;

    for _ in 0..2 {
        let out = Command::new(env!("CARGO_BIN_EXE_kaponir"))
            .arg("--home")
            .arg(&home.dir)
            .args(["review", "keep", "--scope", "team", &id.to_string()])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let rules = file();
    assert_eq!(rules.len(), 3);
    assert!(rules[..2].iter().all(|r| r.disabled && r.id != rules[2].id));
    assert!(!rules[2].disabled);
    assert_eq!(vault(home).journal_row(id).unwrap().unwrap().status, "kept");
    let (_, base, server) = fixture.serve().await;
    post(&base, &format!("{target}/rollback"), json!({})).await;
    assert!(file().iter().all(|r| r.disabled));

    // Editing the disabled rule manually must still prevent reuse of its identity.
    let path = home.rules_path(Scope::Team);
    let text = fs::read_to_string(&path)
        .unwrap()
        .replace("BirchFixture", "ManualFixture");
    fs::write(&path, &text).unwrap();
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("{base}/journal/decide"))
        .json(&json!({"action":"mask","ids":[id],"scope":"team"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 409);
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
    assert_eq!(vault(home).journal_row(id).unwrap().unwrap().status, "open");
    server.abort();
}
