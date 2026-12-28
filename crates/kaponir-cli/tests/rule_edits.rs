//! Exercise the real file-backed control through the same HTTP paths as the panel.
use kaponir_cli::{Home, HomeControl};
use kaponir_core::{Engine, Input, MaskOptions, MemoryVault, Scope};
use kaponir_proxy::{Control, State};
use kaponir_vault::SqliteVault;
use serde_json::json;
use std::{fs, sync::Arc};

mod common;

struct Fixture(HomeControl);

impl Fixture {
    fn new() -> Self {
        let home = Home::new(common::temp_dir("rule-edits"));
        kaponir_cli::write_secret(&home.key_path(), &"14".repeat(32)).unwrap();
        fs::write(home.config_path(), "# test configuration\n").unwrap();
        Self(HomeControl { home })
    }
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
    let st = Arc::new(
        State::new(
            fixture.0.build_engine().unwrap(),
            SqliteVault::open(&home.vault_path(), &home.master_key().unwrap()).unwrap(),
            "test",
            Default::default(),
        )
        .unwrap()
        .with_control(Box::new(HomeControl {
            home: Home::new(home.dir.clone()),
        })),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/api/v1/rules", listener.local_addr().unwrap());
    let server = tokio::spawn(kaponir_proxy::serve_on(st.clone(), listener));
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let add = |value: &str| {
        client
            .post(&url)
            .json(&json!({"scope":"team","rule":{"id":value,"kind":"PROJ","value":value}}))
            .send()
    };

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
        blake3::hash(&serde_json::to_vec(&ctl.home.load_rules().unwrap()[0].file).unwrap())
            .to_hex()
            .to_string();
    fs::write(ctl.home.config_path(), "[broken").unwrap();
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
