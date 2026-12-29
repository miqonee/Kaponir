use kaponir_cli::Home;
use kaponir_core::{Scope, rules::Rule};
use kaponir_vault::SqliteVault;
use serde_json::{Value, json};
use std::{path::PathBuf, process::Command};

mod common;

struct Temp(Home);
impl Temp {
    fn new() -> Self {
        let dir = common::temp_dir("settings");
        assert!(
            Command::new(env!("CARGO_BIN_EXE_kaponir"))
                .arg("--home")
                .arg(&dir)
                .arg("init")
                .output()
                .unwrap()
                .status
                .success()
        );
        Self(Home::new(dir))
    }
    fn vault(&self) -> SqliteVault {
        SqliteVault::open(&self.0.vault_path(), &self.0.master_key().unwrap()).unwrap()
    }
    fn seed(&self) {
        self.vault().set_private_setting("providers:v2", &serde_json::to_vec(&json!({
            "connections":[{"id":"route-a","kind":"openai","name":"Route","base_url":"https://example.com","api_key":"fixture-provider-key","enabled":true,"pool":true,"models":["fixture-model"],"all_models":false}],"managed":["openai"]
        })).unwrap()).unwrap();
        self.vault()
            .set_private_setting("s1:http-token", b"fixture-s1-key")
            .unwrap();
        let mut cfg = self.0.load_config().unwrap();
        cfg.serve.api_token = Some("fixture-access-key".into());
        std::fs::write(self.0.config_path(), toml::to_string(&cfg).unwrap()).unwrap();
        self.0
            .add_rule(
                Scope::Team,
                Rule {
                    kind: "PROJ".into(),
                    value: Some("Северный Вектор".into()),
                    ..Rule::default()
                },
            )
            .unwrap();
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0.dir);
    }
}

#[test]
fn panel_auth_preference_stays_with_destination() {
    let local = Temp::new();
    local.seed();
    let remote = Temp::new();
    let mut config = local.0.load_config().unwrap();
    config.serve.ui_token_required = false;
    std::fs::write(local.0.config_path(), toml::to_string(&config).unwrap()).unwrap();

    let mut bundle = local.0.export_settings(false).unwrap();
    assert_eq!(bundle["config"]["serve"]["ui_token_required"], true);
    bundle["config"]["serve"]["ui_token_required"] = json!(false);
    remote.0.import_settings(bundle).unwrap();
    assert!(remote.0.load_config().unwrap().serve.ui_token_required);

    let bundle = remote.0.export_settings(false).unwrap();
    local.0.import_settings(bundle).unwrap();
    assert!(!local.0.load_config().unwrap().serve.ui_token_required);
    let mut bundle = remote.0.export_settings(false).unwrap();
    bundle["config"]["serve"]["listen"] = json!("0.0.0.0:8787");
    assert!(local.0.import_settings(bundle).is_err());
    assert!(!local.0.load_config().unwrap().serve.ui_token_required);
}

#[test]
fn full_transfer_round_trip_and_cli_format() {
    let source = Temp::new();
    source.seed();
    let prompt = "Use Decimal for ANON_AMOUNT_* calculations.";
    kaponir_proxy::system_prompt::save(&source.vault(), prompt).unwrap();
    let target = Temp::new();
    let file: PathBuf = target.0.dir.join("settings.json");
    let result = Command::new(env!("CARGO_BIN_EXE_kaponir"))
        .arg("--home")
        .arg(&source.0.dir)
        .args(["config", "export", "--include-secrets", "--output"])
        .arg(&file)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let exported: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(exported["system_prompt"], prompt);
    assert_eq!(exported, source.0.export_settings(true).unwrap());
    let imported = Command::new(env!("CARGO_BIN_EXE_kaponir"))
        .arg("--home")
        .arg(&target.0.dir)
        .args(["config", "import"])
        .arg(&file)
        .output()
        .unwrap();
    assert!(
        imported.status.success(),
        "{}",
        String::from_utf8_lossy(&imported.stderr)
    );
    assert_eq!(target.0.export_settings(true).unwrap(), exported);
    assert_eq!(
        target
            .0
            .load_rules()
            .unwrap()
            .iter()
            .find(|r| r.scope == Scope::Team)
            .unwrap()
            .file
            .rules[0]
            .value
            .as_deref(),
        Some("Северный Вектор")
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(file).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[test]
fn redacted_transfer_preserves_matching_keys_and_disables_new_connections() {
    let source = Temp::new();
    source.seed();
    let bundle = source.0.export_settings(false).unwrap();
    let text = bundle.to_string();
    for key in [
        "fixture-provider-key",
        "fixture-s1-key",
        "fixture-access-key",
    ] {
        assert!(!text.contains(key));
    }
    source.0.import_settings(bundle.clone()).unwrap();
    assert_eq!(
        source.0.export_settings(true).unwrap()["providers"]["connections"][0]["api_key"],
        "fixture-provider-key"
    );
    assert_eq!(
        source.0.load_config().unwrap().serve.api_token.as_deref(),
        Some("fixture-access-key")
    );
    let target = Temp::new();
    target.0.set_dataset_enabled(false).unwrap();
    target.0.import_settings(bundle.clone()).unwrap();
    let output = target.0.export_settings(true).unwrap();
    assert_eq!(output["config"]["serve"]["dataset_enabled"], false);
    assert_eq!(output["providers"]["connections"][0]["enabled"], false);
    assert!(
        output["providers"]["connections"][0]
            .get("api_key")
            .is_none()
    );
    let mut changed = bundle;
    changed["providers"]["connections"][0]["base_url"] = json!("https://other.example.com");
    changed["config"]["s1"]["http"]["url"] = json!("https://other.example.com/s1");
    source.0.import_settings(changed).unwrap();
    let output = source.0.export_settings(true).unwrap();
    assert!(
        output["providers"]["connections"][0]
            .get("api_key")
            .is_none()
    );
    assert!(output.get("s1_key").is_none());
}

#[test]
fn rejected_import_does_not_modify_files_or_keys() {
    let home = Temp::new();
    home.seed();
    let original = home.0.export_settings(true).unwrap();
    let config = std::fs::read(home.0.config_path()).unwrap();
    let mut cases = vec![];
    let mut b = original.clone();
    b["version"] = json!(2);
    cases.push(b);
    let mut b = original.clone();
    b["rules"]["team"]["rule"][0]["regex"] = json!("[");
    b["rules"]["team"]["rule"][0]
        .as_object_mut()
        .unwrap()
        .remove("value");
    cases.push(b);
    let mut b = original.clone();
    b["config"]["s1"]["weight"] = json!(99);
    cases.push(b);
    let mut b = original.clone();
    b["providers"]["connections"][0]["id"] = json!("../bad");
    cases.push(b);
    let mut b = original.clone();
    b["providers"]["connections"][0]["base_url"] = json!("https://user:secret@example.com");
    cases.push(b);
    let mut b = original.clone();
    b["config"]["serve"]["listen"] = json!("not-an-address");
    cases.push(b);
    for bundle in cases {
        assert!(home.0.import_settings(bundle).is_err());
        assert_eq!(home.0.export_settings(true).unwrap(), original);
        assert_eq!(std::fs::read(home.0.config_path()).unwrap(), config);
    }
}

#[test]
fn removed_provider_keeps_protocol_managed() {
    let home = Temp::new();
    home.seed();
    let mut bundle = home.0.export_settings(false).unwrap();
    bundle["providers"] = json!({"connections":[],"managed":[]});
    home.0.import_settings(bundle).unwrap();
    assert_eq!(
        home.0.export_settings(false).unwrap()["providers"]["managed"],
        json!(["openai"])
    );
}

#[test]
fn pack_switch_survives_restart_and_preserves_shared_rule_files() {
    use kaponir_cli::HomeControl;
    use kaponir_proxy::{PackManager, RuleEditor};
    let tmp = Temp::new();
    let home = &tmp.0;
    let inherited = "public_packs = [\"developer-docs-v1\"]\n# shared selection\n";
    for scope in [Scope::Personal, Scope::Team] {
        std::fs::write(home.rules_path(scope), inherited).unwrap();
    }
    // Older installations are allowed to omit the global file.
    let _ = std::fs::remove_file(home.rules_path(Scope::Global));
    let control = HomeControl {
        home: Home::new(home.dir.clone()),
    };
    let key = "public/developer-docs-v1";
    let enabled =
        |engine: &kaponir_core::Engine| engine.lexicon().public_domains.contains("zod.dev");
    assert!(enabled(&control.build_engine().unwrap()));
    assert!(!enabled(&control.toggle_pack(key, false).unwrap()));
    assert!(!enabled(
        &home.build_engine(&home.load_config().unwrap()).unwrap()
    ));
    assert!(enabled(&control.toggle_pack(key, true).unwrap()));
    for scope in [Scope::Personal, Scope::Team] {
        assert_eq!(
            std::fs::read_to_string(home.rules_path(scope)).unwrap(),
            inherited
        );
    }
    std::fs::write(home.rules_path(Scope::Global), inherited).unwrap();
    assert!(!enabled(&control.toggle_pack(key, false).unwrap()));
    assert!(enabled(&control.toggle_pack(key, true).unwrap()));
    for scope in [Scope::Team, Scope::Personal] {
        std::fs::write(home.rules_path(scope), "").unwrap();
    }
    // The original global selection still applies when shared copies are later withdrawn.
    assert!(enabled(&control.build_engine().unwrap()));
    std::fs::remove_file(home.config_path()).unwrap();
    control.toggle_pack("lang-en", false).unwrap();
    assert!(
        !home
            .load_config()
            .unwrap()
            .packs
            .iter()
            .any(|id| id == "lang-en")
    );
}

#[test]
fn disabled_pack_replaced_by_a_file_does_not_hide_the_catalog() {
    use kaponir_cli::HomeControl;
    use kaponir_proxy::{PackManager, RuleEditor};

    let tmp = Temp::new();
    let home = &tmp.0;
    let broken = home.dir.join("former-pack");
    std::fs::write(&broken, "no longer a directory").unwrap();
    let mut cfg = home.load_config().unwrap();
    cfg.pack_dirs.push(broken.clone());
    cfg.disabled_pack_dirs.push(broken);
    cfg.pack_dirs
        .push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../detectors/community-build"));
    std::fs::write(home.config_path(), toml::to_string(&cfg).unwrap()).unwrap();
    let control = HomeControl {
        home: Home::new(home.dir.clone()),
    };
    let catalog = control.data_packs().unwrap().unwrap();
    let former = catalog.iter().find(|p| p.id == "former-pack").unwrap();
    assert!(!former.enabled);
    assert!(catalog.iter().any(|p| p.id == "lang-en" && p.enabled));
    assert!(
        catalog
            .iter()
            .any(|p| p.id == "community-build" && p.enabled)
    );
    assert!(control.build_engine().is_ok());
    assert!(control.toggle_pack(&former.key, true).is_err());
    assert_eq!(
        home.load_config().unwrap().disabled_pack_dirs,
        cfg.disabled_pack_dirs
    );
}

#[test]
fn disabled_directory_pack_stays_installed_and_failed_enable_preserves_config() {
    use kaponir_cli::HomeControl;
    use kaponir_proxy::{PackManager, RuleEditor};
    let tmp = Temp::new();
    let home = &tmp.0;
    let dir = home.dir.join("sample-pack");
    std::fs::create_dir(&dir).unwrap();
    let manifest = dir.join("pack.toml");
    std::fs::write(
        &manifest,
        "[pack]\nid='test-dict'\nkind='domain'\nversion='1'\n",
    )
    .unwrap();
    let mut cfg = home.load_config().unwrap();
    cfg.pack_dirs.push(dir.clone());
    std::fs::write(home.config_path(), toml::to_string(&cfg).unwrap()).unwrap();
    let control = HomeControl {
        home: Home::new(home.dir.clone()),
    };
    let custom = control
        .data_packs()
        .unwrap()
        .unwrap()
        .into_iter()
        .find(|p| p.id == "test-dict")
        .unwrap();
    assert!(custom.enabled);
    let has_pack = |e: &kaponir_core::Engine| e.packs().iter().any(|p| p.info().id == "test-dict");
    assert!(has_pack(&control.build_engine().unwrap()));
    assert!(!has_pack(&control.toggle_pack(&custom.key, false).unwrap()));
    assert_eq!(home.load_config().unwrap().pack_dirs, vec![dir]);
    let before = std::fs::read(home.config_path()).unwrap();
    std::fs::remove_file(manifest).unwrap();
    assert!(control.toggle_pack(&custom.key, true).is_err());
    assert_eq!(std::fs::read(home.config_path()).unwrap(), before);
    assert!(!has_pack(&control.build_engine().unwrap()));
}

#[test]
fn settings_v1_omits_stop_phrases_and_keeps_the_destination_policy() {
    const KEY: &str = "proxy:stop-phrases:v1";
    let source = Temp::new();
    let target = Temp::new();
    let baseline = source.0.export_settings(false).unwrap();
    let policy = |text| {
        serde_json::to_vec(&json!({"revision":1,"rules":[{
            "id":"a".repeat(32),"name":"Local fixture policy","phrase":text
        }]}))
        .unwrap()
    };
    source
        .vault()
        .set_private_setting(KEY, &policy("quiet\ngarden"))
        .unwrap();
    let existing = policy("separate local note");
    target.vault().set_private_setting(KEY, &existing).unwrap();
    for include_secrets in [false, true] {
        let bundle = source.0.export_settings(include_secrets).unwrap();
        assert!(bundle.get("stop_phrase_rules_omitted").is_none());
        assert!(!bundle.to_string().contains("quiet"));
        assert!(!bundle.to_string().contains("Local fixture policy"));
        if !include_secrets {
            assert_eq!(bundle, baseline);
        }
        target.0.import_settings(bundle).unwrap();
        assert_eq!(
            target.vault().private_setting(KEY).unwrap().unwrap(),
            existing
        );
    }
    let path = source.0.dir.join("transfer.json");
    let export = Command::new(env!("CARGO_BIN_EXE_kaponir"))
        .arg("--home")
        .arg(&source.0.dir)
        .args(["config", "export", "--output"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(export.status.success(), "{export:?}");
    assert!(
        String::from_utf8_lossy(&export.stderr)
            .contains("Stop phrases omitted from the settings file: 1 rule(s)")
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(&path).unwrap()).unwrap(),
        baseline
    );
    for omitted in [None, Some(0), Some(3)] {
        let mut incoming = baseline.clone();
        if let Some(count) = omitted {
            incoming["stop_phrase_rules_omitted"] = json!(count);
        }
        std::fs::write(&path, serde_json::to_vec(&incoming).unwrap()).unwrap();
        let import = Command::new(env!("CARGO_BIN_EXE_kaponir"))
            .arg("--home")
            .arg(&target.0.dir)
            .args(["config", "import"])
            .arg(&path)
            .output()
            .unwrap();
        assert!(import.status.success(), "{import:?}");
        let warning = String::from_utf8_lossy(&import.stderr);
        assert!(warning.contains("Local stop phrases were not changed"));
        assert_eq!(
            warning.contains("The settings file omitted"),
            omitted == Some(3)
        );
        if omitted == Some(3) {
            assert!(
                warning
                    .contains("The settings file omitted 3 stop-phrase rule(s) from the source.")
            );
        }
        assert_eq!(
            target.vault().private_setting(KEY).unwrap().unwrap(),
            existing
        );
    }
}

#[test]
fn filename_exceptions_are_global_opt_in_and_remember_the_selection() {
    use kaponir_cli::HomeControl;
    use kaponir_core::{Input, MaskOptions, MemoryVault};
    use kaponir_proxy::{PackManager, RuleEditor};
    let tmp = Temp::new();
    let home = &tmp.0;
    let control = HomeControl {
        home: Home::new(home.dir.clone()),
    };
    let key = "public/filename-extensions-v1";
    let before = control.build_engine().unwrap();
    assert!(before.lexicon().filename_exception_extensions.is_empty());
    assert!(control.toggle_pack(&format!("{key}/exe"), true).is_err());
    let off = control.toggle_pack(&format!("{key}/sh"), false).unwrap();
    assert!(off.lexicon().filename_exception_extensions.is_empty());
    let with = control.toggle_pack(key, true).unwrap();
    assert!(with.lexicon().filename_exception_extensions.contains("js"));
    assert!(!with.lexicon().filename_exception_extensions.contains("sh"));

    let text = "/home/mgoloshanov/src/zyxwidget.js";
    let mask = |engine: &kaponir_core::Engine, text: &str| {
        engine
            .mask(
                &Input::text(text),
                &MaskOptions::default(),
                &mut MemoryVault::new(),
            )
            .unwrap()
            .text
    };
    assert!(!mask(&before, text).contains("zyxwidget"));
    let selected = mask(&with, text);
    assert!(selected.contains("zyxwidget.js"), "{selected}");
    assert!(!selected.contains("mgoloshanov"), "{selected}");
    let script = "/srv/zyxwidget.sh";
    assert!(!mask(&with, script).contains("zyxwidget"));
    let host = "https://private-acme.md/zyxwidget.js";
    assert_eq!(mask(&before, host), mask(&with, host));

    home.add_rule(
        Scope::Personal,
        Rule {
            kind: "PROJ".into(),
            value: Some("zyxwidget".into()),
            ..Rule::default()
        },
    )
    .unwrap();
    let restarted = control.build_engine().unwrap();
    assert!(!mask(&restarted, text).contains("zyxwidget"));
    assert_eq!(
        restarted.lexicon().filename_exception_extensions,
        with.lexicon().filename_exception_extensions
    );
    let secret = "password = synthetic-secret-fixture-849271";
    assert!(!mask(&with, secret).contains("synthetic-secret-fixture-849271"));

    let off = control.toggle_pack(key, false).unwrap();
    assert!(off.lexicon().filename_exception_extensions.is_empty());
    let reenabled = control.toggle_pack(key, true).unwrap();
    assert!(
        !reenabled
            .lexicon()
            .filename_exception_extensions
            .contains("sh")
    );
}
