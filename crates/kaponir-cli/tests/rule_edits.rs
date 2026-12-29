//! Exercise the real file-backed control through the same HTTP paths as the panel.
use kaponir_cli::{Home, HomeControl};
use kaponir_core::{Engine, Input, MaskOptions, MemoryVault, Scope};
use kaponir_proxy::{Control, PackManager, RuleEditor, State};
use kaponir_vault::SqliteVault;
use serde_json::json;
use std::{fs, sync::Arc};

#[path = "rule_edits/automatic.rs"]
mod automatic;
mod common;
#[path = "rule_edits/learning.rs"]
mod learning;
#[path = "rule_edits/lifecycle.rs"]
mod lifecycle;

struct Fixture(HomeControl);

impl Fixture {
    fn new() -> Self {
        let home = Home::new(common::temp_dir("rule-edits"));
        kaponir_cli::write_secret(&home.key_path(), &"14".repeat(32)).unwrap();
        fs::write(home.config_path(), "# test configuration\n").unwrap();
        Self(HomeControl { home })
    }
    async fn serve(
        &self,
    ) -> (
        Arc<State>,
        String,
        tokio::task::JoinHandle<anyhow::Result<()>>,
    ) {
        let home = &self.0.home;
        serve(
            home,
            Box::new(HomeControl {
                home: Home::new(home.dir.clone()),
            }),
        )
        .await
    }
}

async fn serve(
    home: &Home,
    control: Box<dyn Control>,
) -> (
    Arc<State>,
    String,
    tokio::task::JoinHandle<anyhow::Result<()>>,
) {
    let st = Arc::new(
        State::new(
            control.build_engine().unwrap(),
            SqliteVault::open(&home.vault_path(), &home.master_key().unwrap()).unwrap(),
            "test",
            Default::default(),
        )
        .unwrap()
        .with_control(control),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(kaponir_proxy::serve_on(st.clone(), listener));
    (st, base, server)
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0.home.dir);
    }
}

fn masked(engine: &Engine, text: &str) -> bool {
    let result = engine
        .mask(
            &Input::text(text),
            &MaskOptions::default(),
            &mut MemoryVault::new(),
        )
        .unwrap();
    result.text != text
}

#[tokio::test]
async fn failed_add_keeps_disk_live_engine_and_restart_in_sync() {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let path = home.rules_path(Scope::Team);
    let (st, base, server) = fixture.serve().await;
    let url = format!("{base}/rules");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let add = |value: &str| {
        client
            .post(&url)
            .json(&json!({"scope":"team","rule":{"id":value,"kind":"PROJ","value":value}}))
            .send()
    };

    assert!(!path.exists());
    // A storage failure is independent of the client's input. This also
    // exercises the error path when running the suite with elevated privileges.
    let empty = st.engine();
    fs::create_dir_all(&path).unwrap();
    assert_eq!(add("alderfixture").await.unwrap().status(), 500);
    assert!(Arc::ptr_eq(&empty, &st.engine()));
    fs::remove_dir(&path).unwrap();
    assert_eq!(add("").await.unwrap().status(), 400);
    assert!(!path.exists());
    assert_eq!(add("alderfixture").await.unwrap().status(), 200);
    let first = st.engine();
    assert!(masked(&first, "alderfixture"));
    let saved = fs::read(&path).unwrap();
    let config = fs::read(home.config_path()).unwrap();
    fs::write(home.config_path(), "[invalid").unwrap();
    assert_eq!(add("birchfixture").await.unwrap().status(), 500);
    fs::write(home.config_path(), config).unwrap();
    assert_eq!(fs::read(&path).unwrap(), saved);
    assert!(Arc::ptr_eq(&first, &st.engine()));
    assert!(!masked(&st.engine(), "birchfixture"));
    let restarted = fixture.0.build_engine().unwrap();
    assert!(masked(&restarted, "alderfixture"));
    assert!(!masked(&restarted, "birchfixture"));

    assert_eq!(add("birchfixture").await.unwrap().status(), 200);
    assert!(masked(&st.engine(), "birchfixture"));
    assert!(masked(&fixture.0.build_engine().unwrap(), "birchfixture"));
    assert_eq!(home.load_rules().unwrap()[0].file.rules.len(), 2);
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn discovery_publishes_domain_and_rule_together_after_a_failed_first_attempt() {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let path = home.rules_path(Scope::Personal);
    let (st, base, server) = fixture.serve().await;
    let first = st.engine();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let documents = json!([{
        "name":"hosts", "text":"Internal DNS zone manualzone.example. Budget: 250 USD",
        "model_candidates":[{"value":"manualzone.example","kind":"DOM","quote":"Internal DNS zone manualzone.example"}]
    }]);
    let preview: serde_json::Value = client
        .post(format!("{base}/ui/discover"))
        .json(&json!({"documents":documents}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let suggestions = preview["suggestions"].as_array().unwrap();
    let ids = ["DOM", "AMOUNT"]
        .map(|kind| suggestions.iter().find(|s| s["kind"] == kind).unwrap()["id"].clone());
    let request = json!({"ids":ids, "documents":documents,"scope":"personal"});
    let apply = || {
        client
            .post(format!("{base}/ui/discover/apply"))
            .json(&request)
            .send()
    };
    fs::write(home.config_path(), "[invalid").unwrap();
    assert_eq!(apply().await.unwrap().status(), 500);
    assert!(!path.exists());
    assert!(Arc::ptr_eq(&first, &st.engine()));

    fs::write(home.config_path(), "").unwrap();
    assert_eq!(apply().await.unwrap().status(), 200);
    let saved = fs::read(&path).unwrap();
    assert_eq!(apply().await.unwrap().status(), 200);
    assert_eq!(fs::read(&path).unwrap(), saved);
    let rules = home.load_rules().unwrap();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].scope, Scope::Personal);
    assert_eq!(rules[0].file.corp.domains, ["manualzone.example"]);
    assert_eq!(rules[0].file.rules.len(), 1);
    assert_eq!(rules[0].file.rules[0].kind, "AMOUNT");
    assert!(masked(&st.engine(), "manualzone.example"));
    assert!(masked(
        &fixture.0.build_engine().unwrap(),
        "manualzone.example"
    ));
    server.abort();
    let _ = server.await;
}

fn project(value: &str) -> kaponir_core::rules::Rule {
    kaponir_core::rules::Rule {
        id: value.into(),
        kind: "PROJ".into(),
        value: Some(value.into()),
        ..Default::default()
    }
}

#[test]
fn one_scope_is_published_as_a_unit_even_when_the_file_is_new() {
    use kaponir_proxy::{RuleChange, RuleEditError};
    let fixture = Fixture::new();
    let ctl = &fixture.0;
    let path = ctl.home.rules_path(Scope::Global);
    let batch = || RuleChange::Extend {
        rules: vec![project("alderfixture"), project("birchfixture")],
        domains: &[],
    };
    fs::write(ctl.home.config_path(), "[broken").unwrap();
    assert!(matches!(
        ctl.edit_rules(Scope::Global, None, batch()),
        Err(RuleEditError::Internal(_))
    ));
    assert!(!path.exists());
    fs::write(ctl.home.config_path(), "").unwrap();
    let invalid = RuleChange::Extend {
        rules: vec![project("partiallyapplied")],
        domains: &["https://invalid.example".into()],
    };
    assert!(matches!(
        ctl.edit_rules(Scope::Global, None, invalid),
        Err(RuleEditError::Edit(_))
    ));
    assert!(!path.exists());

    let engine = ctl.edit_rules(Scope::Global, None, batch()).unwrap();
    for word in ["alderfixture", "birchfixture"] {
        assert!(masked(&engine, word));
    }
    let saved = fs::read(&path).unwrap();
    let revision =
        kaponir_proxy::RuleSet::file_revision(&ctl.home.load_rules().unwrap()[0].file).unwrap();
    fs::write(ctl.home.config_path(), "[broken").unwrap();
    assert!(ctl.toggle_pack("public/developer-docs-v1", true).is_err());
    assert_eq!(fs::read(&path).unwrap(), saved);
    for change in [
        RuleChange::Disabled {
            indices: &[0, 1],
            disabled: true,
        },
        RuleChange::Domains(&["corp.test".into()]),
        RuleChange::Packs(&[kaponir_core::rules::PublicPack::DeveloperDocsV1]),
    ] {
        assert!(matches!(
            ctl.edit_rules(Scope::Global, Some(&revision), change),
            Err(RuleEditError::Internal(_))
        ));
        assert_eq!(fs::read(&path).unwrap(), saved);
    }
    fs::write(ctl.home.config_path(), "").unwrap();
    assert!(matches!(
        ctl.edit_rules(Scope::Global, Some("stale"), batch()),
        Err(RuleEditError::Conflict(_))
    ));
    assert_eq!(fs::read(&path).unwrap(), saved);
    let engine = ctl
        .edit_rules(
            Scope::Global,
            Some(&revision),
            RuleChange::Disabled {
                indices: &[0, 1],
                disabled: true,
            },
        )
        .unwrap();
    assert!(!masked(&engine, "alderfixture"));
    assert!(!masked(&ctl.build_engine().unwrap(), "birchfixture"));
}

#[cfg(unix)]
#[test]
fn edits_keep_symlinks_comments_and_permissions_and_reject_hard_links() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let file = home.rules_path(Scope::Team);
    let shared = home.dir.join("shared.toml");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&shared, "# retained\n").unwrap();
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o640)).unwrap();
    symlink(&shared, &file).unwrap();
    fixture
        .0
        .add_rule(Scope::Team, project("symlinkfixture"))
        .unwrap();
    let text = fs::read_to_string(&shared).unwrap();
    assert!(file.is_symlink() && text.starts_with("# retained") && text.contains("symlinkfixture"));
    assert_eq!(
        fs::metadata(&shared).unwrap().permissions().mode() & 0o777,
        0o640
    );
    fs::hard_link(&shared, home.dir.join("other.toml")).unwrap();
    assert!(
        home.add_rule(Scope::Team, project("anotherfixture"))
            .is_err()
    );
    assert_eq!(fs::read_to_string(&shared).unwrap(), text);
}

fn journal_fixture(home: &Home, value: &str) -> i64 {
    journal_fixture_kind(home, value, "PROJ")
}

fn journal_fixture_kind(home: &Home, value: &str, kind: &str) -> i64 {
    use kaponir_core::{Category, Vault, journal::JournalEntry, score::Verdict};
    let mut vault = SqliteVault::open(&home.vault_path(), &home.master_key().unwrap()).unwrap();
    vault
        .record(&JournalEntry {
            kind: kind.into(),
            category: Category::Infra,
            recognizer: "fixture".into(),
            shape: "x".into(),
            value: value.into(),
            context: format!("Project {value}"),
            context_span: None,
            probability: 0.5,
            applied: Verdict::Uncertain,
            evidence: vec![],
        })
        .unwrap();
    vault.journal_id(kind, value).unwrap().unwrap()
}

#[tokio::test]
async fn retrying_a_journal_decision_does_not_duplicate_rules() {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let id = journal_fixture(home, "BirchFixture");
    let path = home.rules_path(Scope::Team);
    let (_state, base, server) = fixture.serve().await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let decide = |action: &str| {
        client
            .post(format!("{base}/journal/decide"))
            .json(&json!({"action":action,"ids":[id],"scope":"team"}))
            .send()
    };
    assert_eq!(decide("mask").await.unwrap().status(), 200);
    let saved = fs::read(&path).unwrap();
    assert_eq!(decide("mask").await.unwrap().status(), 200);
    assert_eq!(home.load_rules().unwrap()[0].file.rules.len(), 1);
    assert_eq!(fs::read(&path).unwrap(), saved);
    // Older releases could leave a rule on disk with an open journal row.
    // Reconcile it without appending and refuse a conflicting manual edit.
    let vault = SqliteVault::open(&home.vault_path(), &home.master_key().unwrap()).unwrap();
    vault.set_journal_status(id, "open").unwrap();
    assert_eq!(decide("mask").await.unwrap().status(), 200);
    assert_eq!(fs::read(&path).unwrap(), saved);
    assert_eq!(vault.journal_row(id).unwrap().unwrap().status, "masked");
    assert_eq!(decide("keep").await.unwrap().status(), 409);
    assert_eq!(fs::read(&path).unwrap(), saved);
    vault.set_journal_status(id, "open").unwrap();
    let edited = String::from_utf8(saved)
        .unwrap()
        .replace("BirchFixture", "ManualFixture");
    fs::write(&path, &edited).unwrap();
    assert_eq!(decide("mask").await.unwrap().status(), 409);
    assert_eq!(fs::read_to_string(&path).unwrap(), edited);
    assert_eq!(vault.journal_row(id).unwrap().unwrap().status, "open");
    server.abort();
    let _ = server.await;
}

#[path = "rule_edits/recovery.rs"]
mod recovery;

#[path = "rule_edits/interfaces.rs"]
mod interfaces;

#[path = "rule_edits/concurrency.rs"]
mod concurrency;
