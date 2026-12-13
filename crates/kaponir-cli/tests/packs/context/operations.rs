//! Synthetic end-to-end cases for the default fast rules. All checks use byte
//! offsets on the input and restore the original text with an in-memory vault.
use super::{
    Engine, Escape, Input, MemoryVault, Principal, UUID, absent, engine, exact, opts, roundtrip,
};

fn boundaries(engine: &Engine, text: &str, private: &[&str], visible: &[&str]) {
    let mut vault = MemoryVault::new();
    let m = engine
        .mask_without_s1(&Input::text(text), &opts(), &mut vault)
        .unwrap();
    let original = engine
        .restore(&m.text, &Principal::local("me"), &vault, Escape::None)
        .unwrap();
    assert_eq!(original.text, text);
    for (targets, expected) in [(private, true), (visible, false)] {
        for &value in targets {
            let mut n = 0;
            for (start, _) in text.match_indices(value) {
                n += 1;
                for byte in start..start + value.len() {
                    assert_eq!(
                        m.replacements
                            .iter()
                            .any(|s| s.start <= byte && byte < s.end),
                        expected,
                        "unexpected protection of {value:?} in {text:?}, got {}",
                        m.text
                    );
                }
            }
            assert!(n > 0, "missing test target {value}");
        }
    }
}

#[test]
fn build_inventory_and_execution_are_location_bound() {
    let e = engine();
    let inputs = "📋 Консоль\r\n  chunks/chunk-A7D57PLW.js\r\n  chunks/chunk-93WPY5MA.js\r\n";
    let m = roundtrip(&e, inputs);
    exact(&m, "PATH", "chunks/chunk-A7D57PLW.js");
    exact(&m, "PATH", "chunks/chunk-93WPY5MA.js");
    for text in [
        "chunks/chunk-93WPY5MA.js",
        "https://cdn.example.org/chunks/chunk-A7D57PLW.js\nchunks/chunk-93WPY5MA.js",
        "chunks/chunk-A7D57PLW.js.map\nchunks/chunk-93WPY5MA.js",
        "Пример:\r\nchunks/chunk-A7D57PLW.js\r\nchunks/chunk-93WPY5MA.js",
        "Public example assets:\nchunks/chunk-A7D57PLW.js\nchunks/chunk-93WPY5MA.js",
    ] {
        boundaries(&e, text, &[], &["93WPY5MA"]);
    }
    let text =
        "for part in chunks/chunk-A7D57PLW.js chunks/chunk-93WPY5MA.js; do cat \"$part\"; done";
    let m = roundtrip(&e, text);
    exact(&m, "PATH", "chunk-A7D57PLW");
    exact(&m, "PATH", "chunk-93WPY5MA");
    let command = r#"{"command":"ls\nnode /tmp/fjordtool.js \"$INPUT\" --password ice_A8wzT6"}"#;
    boundaries(
        &e,
        command,
        &["/tmp/fjordtool.js", "ice_A8wzT6"],
        &["$INPUT", "--password"],
    );
    for s in [
        "echo /tmp/fjordtool.js",
        "node /tmp/fjordtool.jsx \"$FILE\"",
        "cat > /tmp/fjordtool.js <<'EOF'",
        "node /tmp/demo.js \"$DATA\"",
        "Example: node /tmp/fjordtool.js \"$FILE\"",
    ] {
        absent(&e, s, &["node-temp-exec"]);
    }
}

#[test]
fn checkout_paths_require_a_project_role() {
    let e = engine();
    let text = concat!(
        "Git root folder: /home/team/moss/projects/NXB\nIs directory a git repo: yes\n",
        "Found ~/.config/editor/plugins/aurora-frost.js\n",
        "Plugin path: \x60./aurora-widget.js\x60\n",
        "sleetlake_jobs.py\nsleetlake_worker.py\n",
        r#"{"command":"sed -n 1,23p crates/sleetlake-core/src/lib.rs"}"#
    );
    let m = roundtrip(&e, text);
    exact(&m, "PROJ", "NXB");
    for name in [
        "aurora-frost",
        "aurora-widget",
        "sleetlake_worker.py",
        "sleetlake_jobs.py",
        "sleetlake-core",
    ] {
        exact(&m, "PATH", name);
    }
    for line in [
        "Git root folder: /home/lab/source/SDK\nIs directory a git repo: yes",
        "Git root folder: /home/lab/source/NXB",
        "~/.config/editor/plugins/demo-plugin.js",
        "sleetlake_worker.py\notherproject_lease.py",
        "vendor/sleetlake-core/src/lib.rs",
        r#"{"command": "ls crates/sleetlake-core/src/../notes"}"#,
        "https://example.org/plugins/aurora-frost.js",
    ] {
        absent(
            &e,
            line,
            &[
                "workspace-root",
                "package-worker",
                "local-plugin",
                "checkout-command",
            ],
        );
    }
}

#[test]
fn weak_operational_names_do_not_bypass_scoped_rules() {
    use kaponir_cli::{Config, build_engine, load_packs};
    use kaponir_core::{
        Scope,
        rules::{RuleFile, ScopedRules},
    };
    let cfg = Config::default();
    let file = RuleFile::parse(
        r#"
        [corp]
        domains = ["desk.example.org"]
        [[rule]]
        kind = "PATH"
        value = "aurora-bind"
        action = "keep"
        [[rule]]
        kind = "SVC"
        value = "sleetlake"
        action = "mask"
    "#,
    )
    .unwrap();
    let e = build_engine(
        &cfg,
        load_packs(&cfg).unwrap(),
        &[ScopedRules {
            scope: Scope::Personal,
            file,
        }],
        [4; 32],
        None,
    )
    .unwrap();
    let text = "~/.config/editor/plugins/aurora-bind.js\nsleetlake-db-1  postgres:16.1  Up 4m\ncache\nfonts\nfiles\n.\n..\ntimeline-indicator@desk.example.org\n";
    boundaries(
        &e,
        text,
        &["sleetlake", "timeline-indicator@desk.example.org"],
        &["aurora-bind"],
    );
}

#[test]
fn deployments_and_storage_need_matching_columns() {
    let e = engine();
    let uid2 = "0fca3354-dcdd-43b1-9118-c3ff90aea9a1";
    let s = format!(
        "persistentvolumeclaim/winter-data  Bound  pvc-{UUID}  24Gi  RWO  frost-ssd  21h\r\n\
         target=\"/var/lib/kubelet/pods/{uid2}/volumes/kubernetes.io~csi/pvc-{UUID}/mount\"\n\
         copy-winter713-djc42-master-1 1/1 Running 0 5m 10.4.2.15 winter713-djc42-master-1\n\
         route.route.openshift.io/relay  relay-openshift-custom.apps.[ORG].ru"
    );
    let m = roundtrip(&e, &s);
    exact(&m, "ID", uid2);
    exact(&m, "ID", &format!("pvc-{UUID}"));
    exact(&m, "SVC", "frost-ssd");
    exact(&m, "SVC", "copy-winter713-djc42-master-1");
    exact(&m, "HOST", "relay-openshift-custom.apps");
    absent(
        &e,
        &format!("example pvc-{UUID} 24Gi RWO frost-ssd"),
        &["named-storage-class", "claim-storage-class"],
    );
    absent(
        &e,
        "copy-winter713-djc42-master-1 1/1 Running 0 5m 10.4.2.15 winter713-djc42-master-2",
        &["pod-on-named-master"],
    );
    for t in [
        "See example: \x60demo-chart\x60 ConfigMap",
        "Пример: \x60winter-sync\x60 ConfigMap",
    ] {
        absent(&e, t, &["workload-report"]);
    }
    boundaries(
        &e,
        "Temporary \x60frost-clock\x60 ConfigMap",
        &["frost-clock"],
        &["ConfigMap"],
    );
}

#[test]
fn git_metadata_preserves_versions_and_public_remotes() {
    let e = engine();
    let s = concat!(
        "ssh://git@forge.north63.test:2222/iceflux/snowcap/v9/ice-environment/snow-database.git",
        "\t.helm\tv3.4.2-20261206\tSynced\tHealthy\n",
        "commit 1abf249\n"
    );
    boundaries(
        &e,
        s,
        &[
            "iceflux",
            "snowcap",
            "ice-environment",
            "snow-database",
            "20261206",
            "1abf249",
        ],
        &["v3.4.2-", "Synced", "Healthy"],
    );
    for t in [
        "release 20261206",
        "ssh://git@github.com:22/iceflux/snowcap/v9/ice-environment/app.git",
        "https://github.com/ice-environment/app.git .helm v3.4.2-20261206 Synced Healthy",
        "commit 1abf249-example",
        "value 1abf249",
    ] {
        absent(
            &e,
            t,
            &[
                "repository-team",
                "repository-owner",
                "gitops-target-revision",
                "short-git-revision",
            ],
        );
    }
}

#[test]
fn generated_identifiers_stay_in_their_original_context() {
    let e = engine();
    let test = concat!(
        "snowharbor-db-1  postgres:16.1  Up 4 minutes\n",
        "snowharbor-worker-2  snowharbor-worker  Created\n",
        "concurrency:\n  group: check-matrix-23-145-x86_64\n  cancel-in-progress: true\n"
    );
    boundaries(&e, test, &[], &["snowharbor"]);
    boundaries(
        &e,
        "prod-snowharbor-db-1  postgres:16.1  Up 4 minutes",
        &["snowharbor"],
        &[],
    );
    let id = "sh_RR5p51tXi3qYPAz3kdsWE56Su6";
    let log = format!(
        "<background-result kind=\"shell\" id=\"{id}\" state=\"completed\" command=\"date\">"
    );
    boundaries(&e, &log, &[], &[id]);
    boundaries(&e, &format!("token={id}"), &[id], &[]);
    boundaries(
        &e,
        "access_token = get_iam_token(MY_KEY_FILE)",
        &[],
        &["MY_KEY_FILE"],
    );
    boundaries(
        &e,
        "access_token = \"get_iam_token(MY_KEY_FILE)\"",
        &["MY_KEY_FILE"],
        &[],
    );
    boundaries(
        &e,
        "access_token = get_token('s8_Quay_49')",
        &["s8_Quay_49"],
        &[],
    );
    let token = "s8_Quay_49";
    let s = format!(
        "metadata:\n  name: test-secret\n  namespace: default\ndata:\n    username: admin\n    password: {token}"
    );
    boundaries(&e, &s, &[token], &["admin"]);
    boundaries(
        &e,
        "username: admin\npassword: secret7",
        &["admin", "secret7"],
        &[],
    );
}

#[test]
fn filenames_and_urls_cannot_cancel_actual_credentials() {
    let e = engine();
    boundaries(
        &e,
        "/log/session-4539148803436467.json.gz",
        &["4539148803436467"],
        &[],
    );
    boundaries(
        &e,
        "card 4539 1488 0343 6467",
        &["4539 1488 0343 6467"],
        &[],
    );
    let url = "https://api.example/v1/chat/completions";
    boundaries(
        &e,
        &format!("endpoint=\"{url}\""),
        &[],
        &["api.example/v1/chat/completions"],
    );
    boundaries(
        &e,
        &format!("endpoint=\"{url}?token=TxpV7hQ81zaK\""),
        &["TxpV7hQ81zaK"],
        &[],
    );
    let op = "https://gateway.lab.test:8443/AccountSearchREST";
    let settings = format!("'api_url' => '{op}'");
    boundaries(&e, &settings, &[], &["AccountSearchREST"]);
    boundaries(
        &e,
        &format!("'api_url' => '{op}?password=abc9d234'"),
        &["abc9d234"],
        &[],
    );
    boundaries(
        &e,
        "For help contact timeline-indicator@desk.example.org",
        &["timeline-indicator@desk.example.org"],
        &[],
    );
    boundaries(
        &e,
        "directory\r\n.\r\n..\r\nfolder\r\ntimeline-indicator@desk.example.org\r\nfiles\r\n",
        &[],
        &["timeline-indicator@desk.example.org"],
    );
}

#[test]
fn sharding_an_inventory_cannot_persist_state_between_inputs() {
    let e = engine();
    let text = "wintergate-jobs-prod\nwintergate-queue-prod\nwintergate-store-prod";
    boundaries(&e, text, &["wintergate-queue-prod"], &[]);
    absent(&e, "wintergate-queue-prod", &["environment-list"]);
    let s = "2026-02-10T13:01:15.120Z  [ORG] -winter-public  3821";
    absent(&e, s, &["dated-storage-inventory"]);
    let s = "2026-02-10T13:01:15.120Z  [ORG] -frost-mirror  3821";
    exact(&roundtrip(&e, s), "BUCKET", "frost-mirror");
}

#[test]
fn coverage_does_not_spread_between_adjacent_tables() {
    let e = engine();
    let head = "NAME READY STATUS RESTARTS AGE IP NODE NOMINATED NODE READINESS GATES";
    let pod = "frostwing-queue-archiver-76f887fc76-pzks7";
    let row = format!("{pod} 1/1 Running 0 4d 10.0.11.15 winter-worker-dkfp9 <none> <none>");
    let first = "busybox 1/1 Running 0 4d 10.0.11.14 winter-worker-dkfp9 <none> <none>";
    let text = format!("{head}\r\n{first}\r\n{row}\r\n");
    exact(&roundtrip(&e, &text), "SVC", pod);
    for other in [
        format!("{head}\n{first}\n\n{row}"),
        format!("{head}\n{first}\nOther report\n{row}"),
        format!("{head}\n{}", row.replace("10.0.11.15", "192.0.2.11")),
        format!("{head}\n{}", row.replace("Running", "Pending")),
        row,
    ] {
        absent(&e, &other, &["scheduled-replica"]);
    }
}

#[test]
fn cluster_records_check_ip_and_controller_owner() {
    let e = engine();
    let listing = concat!(
        "10.26.0.31 relay-jobs.apps.frostland733.dev.lab.test\r\n",
        "nginx-arctic\tk8s.io/ingress-nginx-arctic\t<none>\t32d\r\n",
    );
    let masks = roundtrip(&e, listing);
    exact(&masks, "HOST", "frostland733");
    exact(&masks, "SVC", "k8s.io/ingress-nginx-arctic");
    for entry in [
        "192.0.2.1 relay-jobs.apps.frostland733.dev.lab.test",
        "10.26.0.31 relay-jobs.apps.frostland733.dev.example.org",
        "nginx-public k8s.io/ingress-nginx-public <none> 32d",
        "nginx-sea k8s.io/ingress-nginx-arctic <none> 32d",
        "nginx-arctic k8s.io/ingress-nginx-arctic",
    ] {
        absent(
            &e,
            entry,
            &["cluster-route-record", "custom-ingress-controller"],
        );
    }
}

#[test]
fn a_configured_subject_is_not_a_free_form_company_reference() {
    let e = engine();
    let company = "Marshwind Systems,LLC";
    let settings = format!("'allowed_ou' => 'QA',\n'allowed_o' => ['HQ', '{company}']");
    exact(&roundtrip(&e, &settings), "ORG", company);
    let inline = format!("$subject['o'] ?? $cfg['allowed_o'] ?? ['{company}']");
    exact(&roundtrip(&e, &inline), "ORG", company);
    for s in [
        format!("'allowed_o' => ['{company}']"),
        format!("'allowed_ou' => 'QA',\n'notes' => ['{company}']"),
        settings.replace("Marshwind", "Example"),
    ] {
        absent(&e, &s, &["subject-organization-policy"]);
    }
}

#[test]
fn a_local_shell_entry_point_needs_path_or_execution_context() {
    let e = engine();
    let script = "glacier_rotate";
    for s in [
        format!("/home/winter/checkouts/payroll/{script}.sh"),
        format!("14:39 {script}.sh\n./{script}.sh\n"),
        format!("\x60\x60\x60bash\r\n./{script}.sh internal-bucket\r\n\x60\x60\x60"),
    ] {
        exact(&roundtrip(&e, &s), "PATH", script);
    }
    for s in [
        format!("./{script}.sh"),
        format!("\x60\x60\x60bash\nrun\n\x60\x60\x60\n./{script}.sh internal-bucket"),
        format!("14:39 another_job.sh\n./{script}.sh"),
        format!("/home/winter/../payroll/{script}.sh"),
        "/home/winter/checkouts/payroll/setup_helper.sh".into(),
    ] {
        absent(&e, &s, &["local-shell-entry"]);
    }
}

#[test]
fn image_revisions_and_private_forges_have_an_explicit_role() {
    let e = engine();
    exact(
        &roundtrip(&e, "Сборка Docker-образа начата из коммита \x60f8c16ad\x60"),
        "ID",
        "f8c16ad",
    );
    absent(
        &e,
        "Запись из коммита \x60f8c16ad\x60",
        &["short-git-revision"],
    );
    let remote = "ssh://git@forge.winter.test:2222/seasons/deploy/v4/ice-environment/west-lane";
    let chart = format!("{remote} .helm v3.1.9-20260119 Synced Healthy");
    exact(&roundtrip(&e, &chart), "PROJ", "20260119");
    for host in [
        "github.com",
        "gitlab.com",
        "bitbucket.org",
        "test.example.com",
    ] {
        let url = remote.replace("forge.winter.test", host);
        // A shared host can carry a private environment checkout. The
        // original explicit repository rule must still protect its name.
        exact(&roundtrip(&e, &format!("{url}.git")), "PROJ", "west-lane");
        absent(
            &e,
            &format!("{url}.git .helm v3.1.9-20260119 Synced Healthy"),
            &[
                "gitops-target-revision",
                "repository-team",
                "repository-port",
                "repository-owner",
            ],
        );
        absent(
            &e,
            &format!("repoURL: '{url}.git'\ntargetRevision: main"),
            &["gitops-owner"],
        );
    }
}
