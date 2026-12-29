//! S1 reports describe per-row outcomes without leaking local paths.
use super::*;
use kaponir_core::{rules::RuleAction, s1::RuleClassification};
use kaponir_proxy::{
    DecisionStore, RuleChange, RuleEditError, RuleReader, RuleSet,
    decisions::{
        Prepared,
        journal::{
            Journal,
            automatic::{Policy, SaveReason},
        },
    },
};
use std::sync::Mutex;

struct Counting<'a> {
    home: &'a HomeControl,
    builds: Mutex<Vec<Scope>>,
    denied: Option<Scope>,
}
impl RuleReader for Counting<'_> {
    fn rules(&self) -> anyhow::Result<Vec<RuleSet>> {
        self.home.rules()
    }
}
impl DecisionStore for Counting<'_> {
    fn prepare_decision<'a>(
        &'a self,
        scope: Scope,
        revision: Option<&'a str>,
        change: RuleChange<'a>,
    ) -> Result<Prepared<'a>, RuleEditError> {
        self.builds.lock().unwrap().push(scope);
        if self.denied == Some(scope) {
            return Err(RuleEditError::Internal(
                std::io::Error::new(std::io::ErrorKind::PermissionDenied, "private-folder-name")
                    .into(),
            ));
        }
        self.home.prepare_decision(scope, revision, change)
    }
}
fn classification(scope: Scope) -> RuleClassification {
    RuleClassification {
        action: RuleAction::Mask,
        scope,
        kind: "PROJ".into(),
        confidence: 0.99,
        source: "fixture".into(),
        explicit_action: true,
    }
}

#[test]
fn one_build_per_scope_and_storage_failure_is_not_a_threshold_skip() {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let ids = [
        "BirchFixture",
        "PineFixture",
        "CedarFixture",
        "OakFixture",
        "ElmFixture",
        "MapleFixture",
        "PearFixture",
    ]
    .map(|s| journal_fixture(home, s));
    let vault = SqliteVault::open(&home.vault_path(), &home.master_key().unwrap()).unwrap();
    let store = Counting {
        home: &fixture.0,
        builds: Default::default(),
        denied: Some(Scope::Personal),
    };
    let journal = Journal::local(&store, &vault);
    let rows = journal.candidates(&ids).unwrap();
    let mut classified = vec![classification(Scope::Team); rows.len()];
    classified[1].action = RuleAction::Keep;
    classified[2].scope = Scope::Personal;
    classified[4].scope = Scope::Personal;
    classified[5].confidence = 0.3;
    classified[6].source = "heuristic".into();
    let preview = journal
        .classified(&rows, &classified, Policy::Api, false, 0.85)
        .unwrap();
    assert!(preview.items.iter().all(|i| i.save_reason.is_none()));
    assert!(store.builds.lock().unwrap().is_empty());
    let report = journal
        .classified(&rows, &classified, Policy::Api, true, 0.85)
        .unwrap();
    assert_eq!(
        *store.builds.lock().unwrap(),
        [Scope::Team, Scope::Personal]
    );
    assert_eq!(report.auto_saved, 3);
    assert_eq!(
        report.items[5].save_reason,
        Some(SaveReason::BelowThreshold)
    );
    assert_eq!(report.items[6].save_reason, Some(SaveReason::Heuristic));
    for i in [2, 4] {
        assert_eq!(report.items[i].save_reason, Some(SaveReason::StorageError));
        assert_eq!(
            vault.journal_row(rows[i].id).unwrap().unwrap().status,
            "open"
        );
    }
    let body = json!(report.items);
    assert!(!body.to_string().contains("private-folder-name"));
    assert_eq!(body[2]["save_reason"], "storage_error");
    assert_eq!(
        vault.journal_row(rows[1].id).unwrap().unwrap().status,
        "kept"
    );
    assert_eq!(home.scope_file(Scope::Team).unwrap().rules.len(), 3);
    assert!(home.scope_file(Scope::Personal).unwrap().rules.is_empty());
}

#[test]
fn conflicting_and_stale_groups_do_not_block_other_values() {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let ids = ["BirchFixture", "PineFixture", "CedarFixture", "OakFixture"]
        .map(|s| journal_fixture(home, s));
    let vault = SqliteVault::open(&home.vault_path(), &home.master_key().unwrap()).unwrap();
    let journal = Journal::local(&fixture.0, &vault);
    let rows = journal.candidates(&ids).unwrap();
    let results = vec![classification(Scope::Team); rows.len()];
    let mut manual = project(&rows[0].value);
    manual.action = RuleAction::Keep;
    manual.kind = "KEEP".into();
    home.add_rule(Scope::Team, manual).unwrap();
    vault.set_journal_status(rows[2].id, "dismissed").unwrap();
    let report = journal
        .classified(&rows, &results, Policy::Cli, true, 0.85)
        .unwrap();
    assert_eq!(report.auto_saved, 2);
    assert_eq!(report.items[0].save_reason, Some(SaveReason::RuleConflict));
    assert_eq!(report.items[2].save_reason, Some(SaveReason::ReviewStale));
    assert_eq!(
        vault.journal_row(rows[2].id).unwrap().unwrap().status,
        "dismissed"
    );
    assert!(report.items[1].auto_saved && report.items[3].auto_saved);
    assert_eq!(home.scope_file(Scope::Team).unwrap().rules.len(), 3);
}

#[test]
fn grouping_never_moves_an_opposite_decision_ahead_of_the_first_scope() {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let ids = [
        journal_fixture(home, "BirchFixture"),
        journal_fixture(home, "PineFixture"),
        journal_fixture_kind(home, "PineFixture", "SVC"),
    ];
    let vault = SqliteVault::open(&home.vault_path(), &home.master_key().unwrap()).unwrap();
    let rows = ids.map(|id| vault.journal_row(id).unwrap().unwrap());
    let mut results = [Scope::Team, Scope::Personal, Scope::Team].map(classification);
    results[1].action = RuleAction::Keep;
    let journal = Journal::local(&fixture.0, &vault);
    let report = journal
        .classified(&rows, &results, Policy::Api, true, 0.85)
        .unwrap();
    assert!(report.items[0].auto_saved && report.items[1].auto_saved);
    assert_eq!(report.items[2].save_reason, Some(SaveReason::RuleConflict));
    assert_eq!(home.scope_file(Scope::Team).unwrap().rules.len(), 1);
    assert_eq!(
        home.scope_file(Scope::Personal).unwrap().rules[0].action,
        RuleAction::Keep
    );
    assert_eq!(vault.journal_row(ids[2]).unwrap().unwrap().status, "open");
}

#[test]
fn cli_and_api_require_fresh_classification_after_an_independent_edit() {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let id = journal_fixture(home, "BirchFixture");
    let vault = SqliteVault::open(&home.vault_path(), &home.master_key().unwrap()).unwrap();
    let journal = Journal::local(&fixture.0, &vault);
    let engine = fixture.0.build_engine().unwrap();
    let rows = journal.candidates(&[id]).unwrap();
    let results = [classification(Scope::Team)];
    let cli = journal.classification_snapshot(&engine).unwrap();
    let api = journal.classification_snapshot(&engine).unwrap();
    home.add_rule(Scope::Global, project("ManualFixture"))
        .unwrap();
    for (policy, before) in [(Policy::Cli, cli), (Policy::Api, api)] {
        let error = journal
            .finish_classification(&rows, &results, policy, Some(before), 0.85)
            .err()
            .unwrap();
        assert!(matches!(error, RuleEditError::Conflict(_)));
        assert_eq!(error.to_string(), "rule_list_changed");
        assert_eq!(vault.journal_row(id).unwrap().unwrap().status, "open");
        assert!(home.scope_file(Scope::Team).unwrap().rules.is_empty());
        let preview = journal
            .finish_classification(&rows, &results, policy, None, 0.85)
            .unwrap();
        assert_eq!(preview.auto_saved, 0);
    }
    let fresh = fixture.0.build_engine().unwrap();
    let before = journal.classification_snapshot(&fresh).unwrap();
    let saved = journal
        .finish_classification(&rows, &results, Policy::Cli, Some(before), 0.85)
        .unwrap();
    assert_eq!(saved.auto_saved, 1);
    assert_eq!(
        home.scope_file(Scope::Global).unwrap().rules[0].id,
        "ManualFixture"
    );
    assert_eq!(home.scope_file(Scope::Team).unwrap().rules.len(), 1);
}

#[test]
fn old_template_and_owned_rows_reopen_without_automatic_restoration() {
    let fixture = Fixture::new();
    let home = &fixture.0.home;
    let ids = ["BirchFixture", "PineFixture"].map(|value| journal_fixture(home, value));
    let vault = SqliteVault::open(&home.vault_path(), &home.master_key().unwrap()).unwrap();
    vault
        .set_private_setting("journal:covered-index:v1", b"1")
        .unwrap();
    for id in ids {
        vault.set_journal_status(id, "masked").unwrap();
    }
    // A legacy template had no decision. The other row used a rule snapshot
    // whose unknown fields cannot serve as proof for a rollback today.
    vault.put_app_record(&format!("review-decision:detector:{}",ids[1]),"review-decision",
        br#"{"action":"mask","scope":"team","kind":"PROJ","created":42,"rule_id":"old","rule":{"future":true}}"#).unwrap();
    home.add_rule(Scope::Global, project("BirchFixture"))
        .unwrap();
    let journal = Journal::local(&fixture.0, &vault);
    journal.reconcile_coverage().unwrap();
    assert_eq!(vault.journal_row(ids[0]).unwrap().unwrap().status, "masked");
    assert_eq!(vault.journal_row(ids[1]).unwrap().unwrap().status, "open");
    home.remove_rule(Scope::Global, 0).unwrap();
    journal.reconcile_coverage().unwrap();
    let rows = journal.candidates(&ids).unwrap();
    assert_eq!(rows.len(), 2);
    let results = vec![classification(Scope::Team); rows.len()];
    for policy in [Policy::Cli, Policy::Api] {
        let report = journal
            .classified(&rows, &results, policy, true, 0.85)
            .unwrap();
        assert_eq!(report.auto_saved, 0);
        assert!(
            report
                .items
                .iter()
                .all(|i| i.save_reason == Some(SaveReason::ReviewStale))
        );
    }
    assert!(home.scope_file(Scope::Team).unwrap().rules.is_empty());
    assert_eq!(journal.candidates(&ids).unwrap().len(), 2);
}
