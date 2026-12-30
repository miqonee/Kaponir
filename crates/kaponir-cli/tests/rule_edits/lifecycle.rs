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

#[tokio::test]
async fn template_checks_priority_slots_and_effective_output_after_restart() {
    for via_cli in [false, true] {
        let fixture = Fixture::new();
        let home = &fixture.0.home;
        let kept = journal_fixture(home, "BirchFixture");
        let masked_id = journal_fixture(home, "PineFixture");
        let mut exception = project("BirchFixture");
        exception.action = RuleAction::Keep;
        exception.kind = "KEEP".into();
        home.add_rule(Scope::Global, exception).unwrap();
        let template = "{PROJ:BirchFixture|PineFixture}";
        for restart in [false, true] {
            let (_, base, server) = fixture.serve().await;
            if !restart {
                if via_cli {
                    let result = std::process::Command::new(env!("CARGO_BIN_EXE_kaponir"))
                        .arg("--home")
                        .arg(&home.dir)
                        .args(["review", "template", template, "--scope", "team"])
                        .output()
                        .unwrap();
                    let msg = String::from_utf8_lossy(&result.stderr);
                    assert!(
                        result.status.success()
                            && msg.contains("closed 1 journal entry")
                            && msg.contains("rule_action_conflict"),
                        "{msg}"
                    );
                } else {
                    let report = post(
                        &base,
                        "journal/template",
                        json!({"template":template,"scope":"team"}),
                        200,
                    )
                    .await;
                    assert_eq!(report["closed"], 1);
                    assert_eq!(report["closed_ids"], json!([masked_id]));
                    assert_eq!(
                        report["skipped"],
                        json!([{"id":kept,"reason":"rule_action_conflict"}])
                    );
                }
            }
            let m = post(
                &base,
                "ui/mask",
                json!({"text":"notify BirchFixture and PineFixture tonight","commit":true}),
                200,
            )
            .await;
            assert_eq!(m["text"], "notify BirchFixture and ANON_PROJ_1 tonight");
            let all = rows(&base).await;
            let status = |id| {
                all.iter().find(|r| r["id"] == id).unwrap()["status"]
                    .as_str()
                    .unwrap()
            };
            assert_eq!(status(kept), "open");
            assert_eq!(status(masked_id), "masked");
            let retry = post(
                &base,
                "journal/template",
                json!({"template":template,"scope":"team"}),
                200,
            )
            .await;
            assert_eq!(retry["closed"], 0);
            assert_eq!(retry["closed_ids"], json!([]));
            let retry_cli = std::process::Command::new(env!("CARGO_BIN_EXE_kaponir"))
                .arg("--home")
                .arg(&home.dir)
                .args(["review", "--json", "template", template, "--scope", "team"])
                .output()
                .unwrap();
            assert!(retry_cli.status.success());
            assert_eq!(
                serde_json::from_slice::<Value>(&retry_cli.stdout).unwrap(),
                retry
            );
            assert_eq!(home.scope_file(Scope::Team).unwrap().rules.len(), 1);
            server.abort();
            let _ = server.await;
        }
    }
}

#[tokio::test]
async fn a_template_must_cover_the_sensitive_slot_of_the_actual_occurrence() {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let id = journal_fixture(home, "BirchFixture");
    let (st, base, server) = fixture.serve().await;
    let result = post(
        &base,
        "journal/template",
        json!({"template":"Birch{PROJ:Fixture}","scope":"team"}),
        200,
    )
    .await;
    assert_eq!(result["closed"], 0);
    assert_eq!(
        result["skipped"],
        json!([{"id":id,"reason":"rule_misses_occurrence"}])
    );
    assert_eq!(rows(&base).await[0]["status"], "open");
    assert!(masked(&st.engine(), "BirchFixture"));
    server.abort();
}

#[tokio::test]
async fn deleted_owned_rules_and_templates_are_actionable_after_rediscovery() {
    for source in ["mask", "keep", "template"] {
        let fixture = Fixture::new();
        let home = &fixture.0.home;
        let id = journal_fixture(home, "BirchFixture");
        let action = if source == "keep" { "keep" } else { "mask" };
        let decision = json!({"ids":[id],"action":action,"kind":"PROJ","scope":"team"});
        let target = format!("ui/review/detector/{id}");
        let (st, base, server) = fixture.serve().await;
        if source == "template" {
            let r = post(
                &base,
                "journal/template",
                json!({"template":"{PROJ:BirchFixture}","scope":"team"}),
                200,
            )
            .await;
            assert_eq!(r["closed"], 1);
        } else {
            post(&base, "journal/decide", decision.clone(), 200).await;
        }
        assert_eq!(
            rows(&base).await[0]["status"],
            if action == "keep" { "kept" } else { "masked" }
        );
        assert_eq!(masked(&st.engine(), "BirchFixture"), action == "mask");
        let rev = RuleSet::file_revision(&home.scope_file(Scope::Team).unwrap()).unwrap();
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .delete(format!("{base}/rules/team/0?revision={rev}"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert_eq!(journal_fixture(home, "BirchFixture"), id);
        assert_eq!(rows(&base).await[0]["status"], "open", "{source}");
        assert!(!masked(&st.engine(), "BirchFixture"));
        server.abort();
        let _ = server.await;
        let (st, base, server) = fixture.serve().await;
        assert_eq!(rows(&base).await[0]["status"], "open");
        post(&base, &format!("{target}/rollback"), json!({}), 400).await;
        post(&base, &format!("{target}/reopen"), json!({}), 200).await;
        assert!(home.scope_file(Scope::Team).unwrap().rules.is_empty());
        post(&base, &format!("{target}/{action}"), decision.clone(), 200).await;
        post(&base, "journal/decide", decision, 200).await;
        assert_eq!(masked(&st.engine(), "BirchFixture"), action == "mask");
        assert_eq!(home.scope_file(Scope::Team).unwrap().rules.len(), 1);
        post(&base, &format!("{target}/rollback"), json!({}), 200).await;
        assert_eq!(rows(&base).await[0]["status"], "open");
        assert!(home.scope_file(Scope::Team).unwrap().rules[0].disabled);
        server.abort();
    }
}

#[tokio::test]
async fn editing_or_disabling_an_owned_rule_never_grants_undo_on_manual_content() {
    for disabled in [false, true] {
        let fixture = Fixture::new();
        let home = &fixture.0.home;
        let id = journal_fixture(home, "BirchFixture");
        cli(home, &["mask", &id.to_string(), "--scope", "team"]);
        let path = home.rules_path(Scope::Team);
        let before = fs::read_to_string(&path).unwrap();
        if disabled {
            let rev = RuleSet::file_revision(&home.scope_file(Scope::Team).unwrap()).unwrap();
            fixture
                .0
                .set_rule_disabled(Scope::Team, 0, &rev, true)
                .unwrap();
        } else {
            fs::write(&path, before.replace("BirchFixture", "ManualFixture")).unwrap();
        }
        let retained = json!(home.scope_file(Scope::Team).unwrap().rules[0]);
        let (st, base, server) = fixture.serve().await;
        let target = format!("ui/review/detector/{id}");
        assert_eq!(rows(&base).await[0]["status"], "open");
        let decision = json!({"ids":[id],"action":"mask","scope":"team"});
        post(&base, "journal/decide", decision.clone(), 409).await;
        assert!(!masked(&st.engine(), "BirchFixture"));
        post(&base, &format!("{target}/rollback"), json!({}), 400).await;
        assert_eq!(journal_fixture(home, "BirchFixture"), id);
        post(&base, "journal/decide", decision, 200).await;
        assert!(masked(&st.engine(), "BirchFixture"));
        post(&base, &format!("{target}/rollback"), json!({}), 200).await;
        assert!(!masked(&st.engine(), "BirchFixture"));
        let rules = home.scope_file(Scope::Team).unwrap().rules;
        assert_eq!(json!(rules[0]), retained);
        assert_ne!(rules[0].id, rules[1].id);
        server.abort();
    }
}

#[tokio::test]
async fn the_exact_email_selector_survives_repeated_observations_and_restart() {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let value = "BirchFixture@example.net";
    let id = journal_fixture_kind(home, value, "EMAIL");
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
    assert_eq!(journal_fixture_kind(home, value, "EMAIL"), id);
    let (_, base, server) = fixture.serve().await;
    assert_eq!(rows(&base).await[0]["status"], "masked");
    post(
        &base,
        &format!("ui/review/detector/{id}/rollback"),
        json!({}),
        200,
    )
    .await;
    assert_eq!(rows(&base).await[0]["status"], "open");
    server.abort();
}

#[tokio::test]
async fn backup_rule_preserves_coverage_but_never_inherits_rollback() {
    for source in ["mask", "keep", "template"] {
        let fixture = Fixture::new();
        let home = &fixture.0.home;
        let id = journal_fixture(home, "BirchFixture");
        let keep = source == "keep";
        let expected = if keep { "kept" } else { "masked" };
        let (_, base, server) = fixture.serve().await;
        if source == "template" {
            let r = post(
                &base,
                "journal/template",
                json!({"template":"{PROJ:BirchFixture}","scope":"team"}),
                200,
            )
            .await;
            assert_eq!(r["closed"], 1);
        } else {
            post(
                &base,
                "journal/decide",
                json!({"ids":[id],"action":source,"scope":"team"}),
                200,
            )
            .await;
        }
        let mut other = project("BirchFixture");
        other.id = "independent".into();
        if keep {
            other.action = RuleAction::Keep;
            other.kind = "KEEP".into();
        }
        home.add_rule(Scope::Global, other.clone()).unwrap();
        home.remove_rule(Scope::Team, 0).unwrap();
        assert_eq!(rows(&base).await[0]["status"], expected);
        server.abort();
        let _ = server.await;

        let (st, base, server) = fixture.serve().await;
        assert_eq!(rows(&base).await[0]["status"], expected);
        assert_eq!(masked(&st.engine(), "BirchFixture"), !keep);
        let target = format!("ui/review/detector/{id}/rollback");
        post(&base, &target, json!({}), 400).await;
        assert_eq!(
            json!(home.scope_file(Scope::Global).unwrap().rules[0]),
            json!(other)
        );
        if keep {
            // The higher priority KEEP is the only thing blocking this mask.
            home.add_rule(Scope::Team, project("BirchFixture")).unwrap();
            assert_eq!(rows(&base).await[0]["status"], expected);
            assert!(!masked(&st.engine(), "BirchFixture"));
        }
        home.remove_rule(Scope::Global, 0).unwrap();
        assert_eq!(rows(&base).await[0]["status"], "open");
        assert_eq!(masked(&st.engine(), "BirchFixture"), keep);
        post(&base, &target, json!({}), 400).await;
        server.abort();
    }
}

fn one_masked(home: &Home) -> Vec<Value> {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_kaponir"))
        .arg("--home")
        .arg(&home.dir)
        .args(["review", "--json", "--status", "masked", "--limit", "1"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn cli_coverage_stamp_tracks_observations_links_and_external_rules() {
    const VERIFIED: &str = "journal:verified-coverage:cli:v1";
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let id = journal_fixture(home, "BirchFixture");
    cli(home, &["mask", &id.to_string(), "--scope", "team"]);
    let v = vault(home);
    let stamp = || v.private_setting(VERIFIED).unwrap().unwrap();
    assert_eq!(one_masked(home)[0]["id"], id);
    let before = stamp();
    // Same ID and status, but the latest encrypted excerpt changed.
    assert_eq!(journal_fixture(home, "BirchFixture"), id);
    assert_eq!(one_masked(home)[0]["count"], 2);
    assert_ne!(before, stamp());
    let before = stamp();
    let key = format!("review-covered:detector:{id}");
    let link = v.app_record(&key).unwrap().unwrap();
    v.put_app_record(&key, "review-coverage-v2", &link).unwrap();
    assert_eq!(one_masked(home)[0]["id"], id);
    assert_ne!(before, stamp());
    let before = stamp();
    v.delete_private_setting(VERIFIED).unwrap();
    std::thread::scope(|s| {
        let readers: Vec<_> = (0..3).map(|_| s.spawn(|| one_masked(home))).collect();
        for r in readers {
            assert_eq!(r.join().unwrap()[0]["id"], id);
        }
    });
    assert_eq!(before, stamp());
    let path = home.rules_path(Scope::Team);
    fs::write(
        &path,
        fs::read_to_string(&path)
            .unwrap()
            .replace("BirchFixture", "ManualFixture"),
    )
    .unwrap();
    assert!(one_masked(home).is_empty());
    assert_eq!(v.journal_row(id).unwrap().unwrap().status, "open");
    assert_eq!(v.app_record_count("review-retired").unwrap(), 1);
}

#[tokio::test]
async fn new_context_with_the_same_id_invalidates_cli_and_live_coverage() {
    for live in [false, true] {
        use kaponir_core::{Category, Vault, journal::JournalEntry, score::Verdict};
        let fixture = Fixture::new();
        let home = &fixture.0.home;
        let mut v = vault(home);
        let mut observation = JournalEntry {
            kind: "PROJ".into(),
            category: Category::Infra,
            recognizer: "fixture".into(),
            shape: "x".into(),
            value: "BirchFixture".into(),
            context: "Project-BirchFixture".into(),
            context_span: Some([8, 20]),
            probability: 0.5,
            applied: Verdict::Uncertain,
            evidence: vec![],
        };
        v.record(&observation).unwrap();
        let id = v.journal_id("PROJ", "BirchFixture").unwrap().unwrap();
        cli(home, &["template", "Project-{PROJ}", "--scope", "team"]);
        let first = one_masked(home);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0]["id"], id);
        let proxy = if live {
            let (st, base, server) = fixture.serve().await;
            assert_eq!(rows(&base).await[0]["status"], "masked");
            Some((st.engine(), st, base, server))
        } else {
            None
        };
        observation.context = "Report-BirchFixture".into();
        observation.context_span = Some([7, 19]);
        v.record(&observation).unwrap();
        assert_eq!(v.journal_row(id).unwrap().unwrap().count, 2);
        if let Some((engine, st, base, server)) = proxy {
            assert_eq!(rows(&base).await[0]["status"], "open");
            assert!(Arc::ptr_eq(&engine, &st.engine()));
            assert!(!v.has_journal_rechecks().unwrap());
            server.abort();
            let _ = server.await;
        }
        assert!(one_masked(home).is_empty());
        assert_eq!(v.journal_row(id).unwrap().unwrap().status, "open");
    }
}

#[test]
fn concurrent_init_publishes_one_complete_template_and_preserves_edits() {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let path = home.rules_path(Scope::Team);
    let start = std::sync::Barrier::new(8);
    std::thread::scope(|s| {
        let writers: Vec<_> = (0..8)
            .map(|_| {
                s.spawn(|| {
                    start.wait();
                    let created = home.initialize_rules(Scope::Team).unwrap();
                    assert_eq!(
                        fs::read_to_string(&path).unwrap(),
                        kaponir_cli::rules_template(Scope::Team)
                    );
                    created
                })
            })
            .collect();
        assert_eq!(
            writers
                .into_iter()
                .map(|t| t.join().unwrap())
                .filter(|&created| created)
                .count(),
            1
        );
    });
    fs::write(&path, "# operator change").unwrap();
    assert!(!home.initialize_rules(Scope::Team).unwrap());
    assert_eq!(fs::read_to_string(&path).unwrap(), "# operator change");
}

fn email_rule() -> kaponir_core::rules::Rule {
    kaponir_core::rules::Rule {
        kind: "EMAIL".into(),
        value: Some("@example.net".into()),
        match_type: kaponir_core::rules::MatchType::Email,
        ..Default::default()
    }
}

fn masked_email_rows(v: &mut SqliteVault, size: usize) -> anyhow::Result<()> {
    use kaponir_core::{Category, Vault, journal::JournalEntry, score::Verdict};

    v.begin()?;
    for index in 0..size {
        let value = format!("fixture{index}@example.net");
        v.record(&JournalEntry {
            kind: "EMAIL".into(),
            category: Category::Infra,
            recognizer: "fixture".into(),
            shape: "x".into(),
            value: value.clone(),
            context: value.clone(),
            context_span: Some([0, value.len()]),
            probability: 0.5,
            applied: Verdict::Uncertain,
            evidence: vec![],
        })?;
        let id = v.journal_id("EMAIL", &value)?.unwrap();
        assert!(v.set_journal_status(id, "masked")?);
    }
    v.commit()?;
    Ok(())
}

#[test]
fn coverage_reopens_only_lost_decisions_and_preserves_receipts() -> anyhow::Result<()> {
    use kaponir_proxy::decisions::journal::Journal;

    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let lost = journal_fixture(home, "BirchFixture");
    let backed = journal_fixture(home, "MapleFixture");
    let kept = journal_fixture(home, "AlderFixture");
    cli(
        home,
        &[
            "mask",
            &lost.to_string(),
            &backed.to_string(),
            "--scope",
            "team",
        ],
    );
    cli(home, &["keep", &kept.to_string(), "--scope", "team"]);
    home.add_rule(Scope::Global, project("MapleFixture"))?;
    let v = vault(home);
    let deferred = |id| format!("review-deferred:detector:{id}");
    for id in [lost, backed, kept] {
        v.put_app_record(&deferred(id), "review-deferred", b"fixture")?;
    }
    let decisions = v.app_record_versions("review-decision")?;
    assert_eq!(decisions.len(), 3);
    assert_eq!(journal_fixture(home, "BirchFixture"), lost);
    assert!(v.has_journal_rechecks()?);
    let path = home.rules_path(Scope::Team);
    fs::write(&path, "# removed")?;
    let journal = Journal::local(&fixture.0, &v);
    journal.reconcile_coverage()?;
    let retired = v.app_record_versions("review-retired")?;
    assert_eq!(retired.len(), 2);
    journal.reconcile_coverage()?;
    assert_eq!(v.app_record_versions("review-retired")?, retired);
    assert_eq!(v.app_record_versions("review-decision")?, decisions);
    assert_eq!(v.app_record_count("review-coverage-v2")?, 1);
    assert_eq!(v.journal_row(backed)?.unwrap().status, "masked");
    assert!(v.app_record(&deferred(backed))?.is_some());
    for id in [lost, kept] {
        assert_eq!(v.journal_row(id)?.unwrap().status, "open");
        assert!(v.app_record(&deferred(id))?.is_none());
        let link = v
            .app_record(&format!("review-covered:detector:{id}"))?
            .unwrap();
        let link: Value = serde_json::from_slice(&link)?;
        assert_eq!(link["retired"], true);
        assert_eq!(link["owned_at"], 1);
    }
    assert_eq!(v.journal_row(lost)?.unwrap().count, 2);
    assert!(!v.has_journal_rechecks()?);
    assert_eq!(fs::read_to_string(path)?, "# removed");
    Ok(())
}

#[test]
fn coverage_retries_only_the_incomplete_page() -> anyhow::Result<()> {
    use kaponir_proxy::{RuleEditError, decisions::journal::Journal};

    let fixture = Fixture::new();
    let mut v = vault(&fixture.0.home);
    masked_email_rows(&mut v, 260)?;
    let path = fixture.0.home.add_rule(Scope::Team, email_rule())?;
    let journal = Journal::local(&fixture.0, &v);
    journal.reconcile_coverage()?;
    // A newer writer may store fields the current reader cannot round-trip.
    let key = "review-covered:detector:259";
    let original = v.app_record(key)?.unwrap();
    let newer = br#"{"domain":null,"retired":false,"owned_at":null,"future":true}"#;
    v.put_app_record(key, "review-coverage-v2", newer)?;
    fs::write(path, "# removed")?;
    assert!(matches!(
        journal.reconcile_coverage(),
        Err(RuleEditError::Conflict(_))
    ));
    let first = v.app_record_versions("review-retired")?;
    assert_eq!(first.len(), 256);
    assert_eq!(v.stats()?.journal_open, 256);
    assert_eq!(v.app_record_count("review-coverage-v2")?, 4);
    assert_eq!(v.app_record(key)?.unwrap(), newer);
    v.put_app_record(key, "review-coverage-v2", &original)?;
    journal.reconcile_coverage()?;
    assert_eq!(v.stats()?.journal_open, 260);
    assert_eq!(v.app_record_count("review-coverage-v2")?, 0);
    let retired = v.app_record_versions("review-retired")?;
    assert_eq!(retired.len(), 260);
    assert!(first.iter().all(|version| retired.contains(version)));
    Ok(())
}

#[tokio::test]
async fn coverage_keeps_a_domain_override_until_the_last_domain_is_removed() -> anyhow::Result<()> {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let id = journal_fixture(home, "birchzone.example");
    cli(
        home,
        &["mask", &id.to_string(), "--kind", "DOM", "--scope", "team"],
    );
    let team = home.scope_file(Scope::Team)?;
    assert!(team.rules.is_empty());
    assert_eq!(team.corp.domains, ["birchzone.example"]);
    let (_, base, server) = fixture.serve().await;
    assert_eq!(rows(&base).await[0]["status"], "masked");
    home.set_corp_domains(Scope::Team, &[])?;
    assert_eq!(rows(&base).await[0]["status"], "open");
    assert_eq!(vault(home).app_record_count("review-retired")?, 1);
    server.abort();
    Ok(())
}

#[test]
fn coverage_scale_migrates_reuses_and_reopens_across_pages() -> anyhow::Result<()> {
    use kaponir_proxy::decisions::journal::Journal;
    use std::time::Instant;

    let mode = std::env::var("KAPONIR_TEST_LARGE_JOURNAL").ok();
    let through_cli = mode.as_deref() == Some("cli");
    let disk = through_cli || mode.as_deref() == Some("disk");
    let storage = if disk { "disk" } else { "memory" };
    let debug_assertions = cfg!(debug_assertions);
    for size in [1_000, 10_000, 100_000] {
        let fixture = Fixture::new();
        let home = &fixture.0.home;
        let path = home.add_rule(Scope::Team, email_rule())?;
        let mut v = if disk {
            vault(home)
        } else {
            SqliteVault::open_in_memory(&[17; 32])?
        };
        masked_email_rows(&mut v, size)?;
        let journal = Journal::local(&fixture.0, &v);
        let check = || -> anyhow::Result<_> {
            let started = Instant::now();
            if through_cli {
                cli(home, &["--json", "--limit", "1"]);
            } else {
                journal.reconcile_coverage()?;
            }
            Ok(started.elapsed())
        };
        let cold = check()?;
        assert_eq!(v.app_record_count("review-coverage-v2")?, size);
        let warm = check()?;
        assert_eq!(v.stats()?.journal_open, 0);
        // A new revision forces a full check, but no finding loses coverage.
        home.add_rule(Scope::Team, project("unrelated-project"))?;
        let unrelated = check()?;
        assert_eq!(v.stats()?.journal_open, 0);
        assert_eq!(v.app_record_count("review-coverage-v2")?, size);
        fs::write(&path, "# rule removed by operator")?;
        let changed = check()?;
        assert_eq!(v.stats()?.journal_open, size as i64);
        assert_eq!(v.app_record_count("review-retired")?, size);
        assert_eq!(v.app_record_count("review-coverage-v2")?, 0);
        let repeat = check()?;
        assert_eq!(v.stats()?.journal_open, size as i64);
        assert_eq!(v.app_record_count("review-retired")?, size);
        eprintln!(
            "journal rows={size} storage={storage} cli={through_cli} debug_assertions={debug_assertions} cold={cold:?} warm={warm:?} unrelated={unrelated:?} changed={changed:?} repeat={repeat:?}"
        );
        if mode.is_none() {
            break;
        }
    }
    Ok(())
}

#[tokio::test]
async fn pattern_errors_are_scoped_and_preserve_the_live_rule() -> anyhow::Result<()> {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let path = home.add_rule(Scope::Team, project("alderfixture"))?;
    let revision = RuleSet::file_revision(&home.scope_file(Scope::Team)?)?;
    let saved = fs::read(&path)?;
    let (st, base, server) = fixture.serve().await;
    let engine = st.engine();
    let client = reqwest::Client::builder().no_proxy().build()?;
    let patch = |text: &str| {
        client
            .patch(format!("{base}/rules/team/0"))
            .json(&json!({"revision":revision,"pattern":{"type":"regex","text":text}}))
            .send()
    };
    let invalid = patch("(").await?;
    assert_eq!(invalid.status(), 400);
    let response: Value = invalid.json().await?;
    let message = response["error"]["message"].as_str().unwrap();
    assert!(message.contains("regex parse error"));
    assert_eq!(fs::read(&path)?, saved);
    assert!(Arc::ptr_eq(&engine, &st.engine()));
    assert!(masked(&st.engine(), "alderfixture"));
    assert!(masked(&fixture.0.build_engine()?, "alderfixture"));

    let config = fs::read(home.config_path())?;
    fs::write(home.config_path(), "[private-config-fixture")?;
    let failed = client
        .delete(format!("{base}/rules/team/0?revision={revision}"))
        .send()
        .await?;
    assert_eq!(failed.status(), 500);
    let response: Value = failed.json().await?;
    assert_eq!(response["error"]["message"], "could not load config.toml");
    assert_eq!(fs::read(&path)?, saved);
    assert!(Arc::ptr_eq(&engine, &st.engine()));
    fs::write(home.config_path(), config)?;

    fs::write(
        home.rules_path(Scope::Global),
        "[[rule]]\nkind = 'PROJ'\nregex = 'private-other-scope('\n",
    )?;
    let unrelated = patch("validpattern").await?;
    assert_eq!(unrelated.status(), 500);
    let response: Value = unrelated.json().await?;
    assert_eq!(response["error"]["message"], "rule_edit_failed");
    assert_eq!(fs::read(&path)?, saved);
    assert!(Arc::ptr_eq(&engine, &st.engine()));
    server.abort();
    Ok(())
}
