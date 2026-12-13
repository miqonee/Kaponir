//! Positive/negative pairs exercise the installed packs and restoration,
//! independently of the Community export. All values here are synthetic.
use super::{Engine, Escape, Input, MemoryVault, Principal, engine, fast_suggestions, opts};

#[test]
fn explicit_rules_override_inferences_but_not_credential_safety() {
    use kaponir_cli::{Config, build_engine, load_packs};
    use kaponir_core::{
        Scope,
        rules::{RuleFile, ScopedRules},
    };
    let cfg = Config::default();
    let file = RuleFile::parse(
        r#"
        [corp]
        domains = ["storage.yandexcloud.net"]
        [[rule]]
        kind = "SVC"
        action = "keep"
        value = "sleetling-qa-raw"
        [[rule]]
        kind = "PATH"
        value = "app.asar"
        [[rule]]
        kind = "SECRET"
        action = "keep"
        value = "east_B9tr8wYp"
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
        [3; 32],
        None,
    )
    .unwrap();
    let text = concat!(
        "1: sleetling-qa-raw  Read\n2: sleetling-dev-raw  Data\n3: sleetling-prod-raw  Data\n",
        "/opt/icehouse/resources/app.asar\nendpoint: https://storage.yandexcloud.net\n",
        "Our access secret is east_B9tr8wYp."
    );
    let m = roundtrip(&e, text);
    assert!(m.iter().all(|(_, v)| v != "sleetling-qa-raw"));
    exact(&m, "PATH", "app.asar");
    assert!(
        m.iter().any(|(_, v)| v.contains("storage.yandexcloud.net")),
        "{m:?}"
    );
    exact(&m, "SECRET", "east_B9tr8wYp");
}

const UUID: &str = "516ad368-b18d-4ae3-9e71-2ab9de41f813";

fn roundtrip(e: &Engine, text: &str) -> Vec<(String, String)> {
    let mut vault = MemoryVault::new();
    let m = e
        .mask_without_s1(&Input::text(text), &opts(), &mut vault)
        .unwrap();
    let restored = e
        .restore(&m.text, &Principal::local("me"), &vault, Escape::None)
        .unwrap();
    assert_eq!(restored.text, text);
    m.replacements
        .into_iter()
        .map(|r| (r.kind, text[r.start..r.end].to_string()))
        .collect()
}

fn exact(m: &[(String, String)], kind: &str, value: &str) {
    assert!(
        m.iter().any(|(k, v)| k == kind && v == value),
        "{kind} {value} in {m:?}"
    );
}

fn absent(e: &Engine, text: &str, sources: &[&str]) {
    for c in e.analyze(&Input::text(text)) {
        assert!(
            !c.evidence
                .iter()
                .any(|ev| sources.contains(&ev.source.as_str())),
            "{text}: {} {:?}",
            c.surface(text),
            c.evidence
        );
    }
}

#[test]
fn machines_have_a_role_and_generated_components() {
    let e = engine();
    let node = "north42-gkpx2-worker-82nlw";
    let text = format!(
        "Строка: replica-{node}-pvc-{UUID}-mount\r\n\
        gkpx2-infra-east-82nlw Ready infra 10h v1.28.1\r\n\
        Nodes: worker-east-82nlw\n"
    );
    let m = roundtrip(&e, &text);
    exact(&m, "HOST", node);
    exact(&m, "ID", &format!("pvc-{UUID}"));
    exact(&m, "HOST", "worker-east-82nlw");
    for sample in [
        "north42-gkpx2-worker-aaaaa",
        "north42-gkpx2-worker-82nlw.example.org",
        "worker-east-82nlw is an example",
        "replica-north42-gkpx2-worker-82nlw-pvc-20",
    ] {
        absent(&e, sample, &["machine-set-node", "volume-attachment"]);
    }
}

#[test]
fn claims_and_mounts_keep_their_boundaries() {
    let e = engine();
    let claim = format!("pvc-{UUID}");
    for text in [
        format!("persistentvolumeclaim/sleet-rwx-data  Bound  {claim}  24Gi  RWX"),
        format!("MountVolume.SetUp failed for volume \"{claim}\""),
        format!("STATUS\tPV\r\nBound\t{claim}"),
        format!("appName=\"sleet-check-67589bf8b4-z45qp\" volumeId=\"{claim}\""),
    ] {
        exact(&roundtrip(&e, &text), "ID", &claim);
    }
    let path = format!("/{claim}");
    exact(
        &roundtrip(&e, &format!("10.2.3.4:{path} /work nfs4 rw")),
        "PATH",
        &path,
    );
    let path = format!("/mnt/{claim}-alpha");
    exact(&roundtrip(&e, &format!("ready at {path} ")), "PATH", &path);
    let text = concat!(
        "kind: PersistentVolumeClaim\nmetadata:\n  name: sleet-rwo-db\n",
        "sleet-rwx-c\tFailedMount\tfailed\n",
        "serviceaccount, provider \"sleet-scc-team\": blocked"
    );
    let m = roundtrip(&e, text);
    for value in ["sleet-rwo-db", "sleet-rwx-c", "sleet-scc-team"] {
        exact(&m, "SVC", value);
    }
    for text in [
        format!("inventory/{claim}"),
        format!("sleet-rwx-data Bound {claim} 2Gi RWX"),
        format!("persistentvolumeclaim/sleet-rwo-db Bound {claim} 2Gi RWX"),
        format!("999.1.2.3:/{claim} /data nfs rw"),
        "volumeId=\"pvc-00000000-0000-0000-0000-000000000000\"".into(),
    ] {
        absent(
            &e,
            &text,
            &["bound-volume", "volume-attachment", "nfs-volume"],
        );
    }
}

#[test]
fn named_controller_and_task_evidence() {
    let e = engine();
    let id = format!("containerd://{}", "af12".repeat(16));
    let data = format!(
        r#"{{"containerID":"{id}","kind":"DaemonSet","name":"sleet-bridge","uid":"{UUID}"}}"#
    );
    let m = roundtrip(&e, &data);
    exact(&m, "ID", UUID);
    exact(&m, "ID", &id);
    let one = "sleet-check-67589bf8b4-z45qp";
    let two = "sleet-probe-67589bf8b4-gkpx2";
    let m = roundtrip(
        &e,
        &format!("Created pod: {one}\n{one} -> {two}: {}", "4b".repeat(32)),
    );
    exact(&m, "SVC", one);
    exact(&m, "SVC", two);
    absent(
        &e,
        &format!(
            "\"kind\":\"Recipe\",\"name\":\"opaque\",\"uid\":\"{UUID}\"\nCreated pod: sleet-3"
        ),
        &["kubernetes-owner-uid", "task-event"],
    );
}

#[test]
fn workload_reports_and_gitops_do_not_promote_bare_versions() {
    let e = engine();
    let sha = "0abc".repeat(10);
    let text = format!(
        "git branch 'SKY-812'\nsync=Synced|{sha}|Healthy chart=sleet-backup-3.1.0\n\
        cluster report: namespace \x60north-data-backup\x60\n\
        pod ran on \x60master-3\x60\n\
        restic-backup-north-92715633\n\
        .helm/templates/sleet-backup-cronjob.yaml\n\
        project: sliver\n  env: uat\n\
        argocd-apps/prod-eu/foxglacier-v2.yaml\n"
    );
    let m = roundtrip(&e, &text);
    for v in ["SKY-812", &sha, "92715633"] {
        exact(&m, "ID", v);
    }
    for v in ["sleet-backup", "north-data-backup"] {
        exact(&m, "SVC", v);
    }
    exact(&m, "HOST", "master-3");
    exact(&m, "PROJ", "sleet-backup-cronjob");
    exact(&m, "PROJ", "sliver");
    exact(&m, "PATH", "foxglacier");
    for s in [
        "RFC-7540\nbranch 'ISO-812'\n20260131 Synced Healthy",
        &sha,
        "project: sample\n  env: dev\n",
        "docs/prod-eu/foxglacier-v2.yaml",
        "not-helm/templates/sleet-backup-cronjob.yaml",
        "not-helm/templates/sleet-backup-cronjob.yaml.bak",
    ] {
        absent(
            &e,
            s,
            &[
                "delivery-revision",
                "git-work-item",
                "backup-template",
                "project-environment",
                "argocd-app-manifest",
            ],
        );
    }
}

#[test]
fn public_origin_exceptions_end_at_the_host() {
    let e = engine();
    let root = "https://storage.yandexcloud.net";
    for value in [root.to_string(), format!("{root}/")] {
        assert!(roundtrip(&e, &format!("endpoint: {value}")).is_empty());
    }
    for value in [
        format!("{root}/winter-team"),
        format!("{root}?token=short-but-private"),
        format!("{root}:9443"),
        format!("{root}.otherdomain.ru"),
        "https://team.storage.yandexcloud.net".into(),
    ] {
        let text = format!("endpoint: {value}");
        let m = roundtrip(&e, &text);
        assert!(!m.is_empty(), "{text}");
    }
    let text = "https://kubernetes.default.svc/api?password=Snowy71xyz";
    let m = roundtrip(&e, text);
    assert!(m.iter().all(|(_, v)| !v.contains("svc")));
    assert!(m.iter().any(|(_, v)| v == "Snowy71xyz"));
}

#[test]
fn service_identifiers_and_s3_configuration() {
    let e = engine();
    let api = "https://edge.lakeside.ru/api/v3/s3/ops/bucket";
    let auth = "https://login.lakeside.ru/v3/authorize";
    let m = roundtrip(
        &e,
        &format!("12: AUTH_URL=\"{auth}\"\r\n13: API_URL=\"{api}\"\r\n{api}/iris-archive"),
    );
    exact(&m, "ENDPOINT", api);
    exact(&m, "ENDPOINT", auth);
    exact(&m, "BUCKET", "iris-archive");
    let text = concat!(
        r#"{"id":"cloud7pqlgnp7jyx5722","service_account_id":"realm6lx05gnv5q5zbp4"}"#,
        "\nkv/kubernetes-west/data/ns/iris-uat/secret\n",
        "User   seastar\nServiceAccount  platform-runner\n"
    );
    let m = roundtrip(&e, text);
    for id in ["cloud7pqlgnp7jyx5722", "realm6lx05gnv5q5zbp4"] {
        exact(&m, "ID", id);
    }
    exact(&m, "PATH", "kubernetes-west");
    exact(&m, "PATH", "iris-uat");
    exact(&m, "USER", "seastar");
    for input in [
        format!("AUTH_URL={auth}\nAPI_URL=https://edge.hillside.org/v1/service"),
        format!("AUTH_URL={auth}\nAPI_URL={api}?group=internal"),
        format!("AUTH_URL={auth}\n[another-service]\nAPI_URL={api}"),
        format!("AUTH_URL={auth}\nAPI_URL=https://edge.lakeside.ru:99999/v2/bucket"),
        "AUTH_URL=https://login.example.org/v1/auth\nAPI_URL=https://a.example.org/v1/view".into(),
        "id: cloud7pqlgnp7jyx5722\nUser   discussed results".into(),
    ] {
        absent(&e, &input, &["paired-service-urls", "service-account-key"]);
    }
}

#[test]
fn storage_routes_need_a_table_or_a_bucket_context() {
    let e = engine();
    let first = "/data-path/s3/iris-settings";
    let second = "/data-path/s3/iris/edge/config";
    let api = "https://edge.lakeside.ru/api/v3/s3/ops/bucket";
    let doc = format!("\"{first}\"\r\n\"{second}\"\n{api}/iris-logs?password=NEve_B8ert");
    let m = roundtrip(&e, &doc);
    exact(&m, "PATH", first);
    exact(&m, "PATH", second);
    exact(&m, "ENDPOINT", api);
    exact(&m, "BUCKET", "iris-logs");
    exact(&m, "SECRET", "NEve_B8ert");
    for input in [
        format!("\"{first}\""),
        format!("\"{first}\"\n\n\"{second}\""),
        format!("\"{first}\"\n\"{first}\""),
        format!("{api}/example-name"),
        "https://edge.example.org/api/v3/s3/ops/bucket/iris-data".into(),
    ] {
        absent(&e, &input, &["storage-route-table", "storage-api-base"]);
    }
}

#[test]
fn software_inventory_requires_siblings_and_respects_vendor_boundaries() {
    let e = engine();
    let m = roundtrip(
        &e,
        concat!(
            "Проект\r\ncrates/sleetling-web/Cargo.toml\r\ncrates/sleetling-bridge/Cargo.toml\r\n",
            "modules/sleetling-api/ files=4 lines=378\nmodules/sleetling-lang-fr/ files=8 lines=649\n"
        ),
    );
    for name in [
        "sleetling-web",
        "sleetling-bridge",
        "sleetling-api",
        "sleetling-lang",
    ] {
        exact(&m, "PATH", name);
    }
    for input in [
        "crates/frostblue-web/Cargo.toml",
        "a/frostblue-web/Cargo.toml\nb/frostblue-api/Cargo.toml",
        "vendor/frostblue-web/Cargo.toml\nvendor/frostblue-api/Cargo.toml",
        "node_modules/org/frostblue-web/Cargo.toml\nnode_modules/org/frostblue-api/Cargo.toml",
        "https://x.test/package/sleetling-web/Cargo.toml\nhttps://x.test/package/sleetling-db/Cargo.toml",
        "modules/frostblue-web/ files=5 lines=2\nmodules/frostblue-api/ files=1 lines=?",
    ] {
        absent(&e, input, &["workspace-manifests", "workspace-file-counts"]);
    }
}

#[test]
fn deployment_catalog_requires_contiguous_environment_rows() {
    let e = engine();
    let rows =
        "1: coastlab-qa-raw   Export\n2: coastlab-dev-logs  Archive\n3: coastlab-uat-daily  Jobs";
    let m = roundtrip(&e, rows);
    for word in ["coastlab-qa-raw", "coastlab-dev-logs", "coastlab-uat-daily"] {
        exact(&m, "SVC", word);
    }
    for text in [
        rows.replace("qa", "dev").replace("uat", "dev"),
        rows.replace("2:", "2:\nDetails:"),
    ] {
        absent(&e, &text, &["environment-catalog"]);
    }
}

#[test]
fn exports_preserve_the_final_period_and_require_a_storage_role() {
    let e = engine();
    let path = "/var/lib/notices/export.tsv";
    for text in [
        format!("An internal client list is stored at {path}."),
        format!("Выгрузка на внутреннем сервере: {path}."),
    ] {
        exact(&roundtrip(&e, &text), "PATH", path);
    }
    for s in [
        format!("Usage: {path}"),
        format!("A public example of an internal list is stored at {path}."),
        format!("Examples are stored at {path}."),
        format!("An internal list is stored at {path}?version=3"),
        "Internal cache is stored at /var/lib/notices/export.ts".into(),
        "Выгрузка на внутреннем сервере: /srv/test/../export.csv".into(),
    ] {
        absent(&e, &s, &["private-table-location"]);
    }
}

#[test]
fn project_mentions_require_a_corresponding_checkout() {
    let e = engine();
    let reference = "Внутренний проект: frostpine; project frostpine deployed on north.";
    let path = "/home/north/frostpine/deploy/kube/prod.yml";
    let m = roundtrip(&e, &format!("{reference} unrelated frostpine\n{path}"));
    assert_eq!(
        m.iter()
            .filter(|(k, v)| k == "PROJ" && v == "frostpine")
            .count(),
        2
    );
    for input in [
        reference.to_owned(),
        path.to_owned(),
        format!("{reference} /srv/frostpine-api/src/bin/test.rs"),
        format!("{reference} /srv/frostpine/src/../other.rs"),
        format!("{reference} /opt/frostpine/docs/news.txt"),
        format!("Проект: frostpine; project frostpine\n{path}"),
        format!("Public project: frostpine\n{path}"),
        format!("Public project frostpine deployed to north.\n{path}"),
        format!("Открытый проект frostpine и сервер api.example.org\n{path}"),
        format!("проект frostpine и сервер документации\n{path}"),
        format!("project frostpine-photo {path}"),
    ] {
        absent(&e, &input, &["project-checkout"]);
    }
}

#[test]
fn working_directory_events_stop_at_the_project_boundary() {
    let e = engine();
    let m = roundtrip(
        &e,
        concat!(
            "{\"directory\":\"/home/[USER]/n.whitefox/projects/GlacierTrade\"}\n",
            "{\"cwd\":\"/home/icehouse/repos/EastviewTools/\"}\n",
            "Workspace root folder: /home/winter/i.snowlight/BlueGarden   Is directory a git repo: yes"
        ),
    );
    for v in ["n.whitefox", "i.snowlight"] {
        exact(&m, "USER", v);
    }
    for v in ["GlacierTrade", "EastviewTools", "BlueGarden"] {
        exact(&m, "PROJ", v);
    }
    for path in [
        "/home/icehouse/projects/Documents",
        "/home/icehouse/../EastviewTools",
        "/home/icehouse/node_modules/BlueGarden",
        "/home/icehouse/projects/BlueGarden?arg=1",
        "/home/icehouse/projects/.config/BlueGarden",
        "/home/icehouse/projects/[PROJ]",
        "/home/icehouse/projects/MyFile.txt",
    ] {
        absent(
            &e,
            &format!("{{\"directory\":\"{path}\"}}"),
            &["workspace-root", "workspace-account"],
        );
    }
    absent(
        &e,
        r#"{"file":"/home/icehouse/projects/EastviewTools"}"#,
        &["workspace-root"],
    );
}

#[test]
fn account_hints_preserve_realms_and_repeated_uid() {
    let e = engine();
    let text = concat!(
        "Каталог /home/network.eu/j.foxberg/.local/bin\n",
        "-rw-rw----. 1 a.foxberg developers 721 Oct 3 settings.tsv\n",
        "9: LOGIN=\"foxberg31\"\n",
        "0::/user.slice/user-723915.slice/user@723915.service/app.slice\n",
        "Рабочая учётная запись: support.relay39.\n",
        "The release account is build.operator45."
    );
    let m = roundtrip(&e, text);
    for name in [
        "j.foxberg",
        "a.foxberg",
        "foxberg31",
        "support.relay39",
        "build.operator45",
    ] {
        exact(&m, "USER", name);
    }
    for v in ["user-723915.slice", "723915"] {
        exact(&m, "ID", v);
    }
    absent(
        &e,
        "/user.slice/user-723915.slice/user@723916.service/app.slice",
        &["systemd-user"],
    );
}

#[test]
fn runtime_components_do_not_exempt_parent_accounts_or_other_paths() {
    let e = engine();
    let m = roundtrip(
        &e,
        concat!(
            "/home/sleetling/.cache/ms-playwright/chromium_headless_shell-1502/chrome-linux/headless_shell\n",
            "/opt/sleetling/resources/app.asar\n/opt/sleetling/chrome_crashpad_handler"
        ),
    );
    exact(&m, "USER", "sleetling");
    exact(&m, "PATH", "sleetling");
    assert!(m.iter().all(|(_, v)| v == "sleetling"), "{m:?}");
    let m = roundtrip(&e, "/opt/sleetling/subdir/chrome_crashpad_handler");
    exact(&m, "PATH", "chrome_crashpad_handler");
}

#[test]
fn contract_roles_do_not_leave_the_input() {
    let e = engine();
    let party = "ООО «Ледяной Парус»";
    let text = format!(
        "Запись для {party}.\nЗаказчик: {party}\nОрганизация: АО «Ледяной Берег»\nКод проекта: Волна-Заря"
    );
    let m = roundtrip(&e, &text);
    assert_eq!(
        m.iter()
            .filter(|(k, v)| k == "CLIENT" && v == party)
            .count(),
        2
    );
    exact(&m, "ORG", "АО «Ледяной Берег»");
    exact(&m, "PROJ", "Волна-Заря");
    absent(
        &e,
        &format!("Упоминается {party} и АО «Ледяной Берег»"),
        &["contract-party"],
    );
    absent(
        &e,
        "Клиент: ООО «\u{7b}\u{7b} organization \u{7d}\u{7d}»",
        &["contract-party"],
    );
}

#[test]
fn short_credentials_and_private_dns_need_independent_evidence() {
    let e = engine();
    let key = "east_B9tr8wYp";
    let text = format!("The access secret is {key}.\nЧастная DNS-зона: edge-1.snowfield.internal.");
    let m = roundtrip(&e, &text);
    exact(&m, "SECRET", key);
    exact(&m, "HOST", "edge-1.snowfield.internal");
    let raw = e.analyze(&Input::text(&text));
    assert!(raw.iter().any(|c| c.surface(&text) == key && c.hard));
    for text in [
        "access secret is a collection of permissions",
        "access secret is files/BUILD7abc.txt",
        "access secret is \x24{TEST_Secret123}",
        "client secret: SeeDocumentation",
        "edge-1.snowfield.internal",
        "private hostname smtp.example.org",
    ] {
        absent(&e, text, &["credential-role", "private-dns-name"]);
    }
}

#[test]
fn private_business_terms_need_a_role_and_a_confidentiality_signal() {
    let e = engine();
    for (text, kind, expected) in [
        (
            "Закрытая смета. Стоимость услуги: 2 705,95 ₽.",
            "AMOUNT",
            "2 705,95 ₽",
        ),
        (
            "Персональная цена после торга: 102\u{a0}990 ₽.",
            "AMOUNT",
            "102\u{a0}990 ₽",
        ),
        (
            "Confidential license fee: USD 681.15.",
            "AMOUNT",
            "USD 681.15",
        ),
        (
            "Клиент: ООО «Северный Склон»\r\nСогласованный бюджет: 286450.90 RUB",
            "AMOUNT",
            "286450.90 RUB",
        ),
        (
            "Внутреннее кодовое имя проекта: Северный Иней.",
            "PROJ",
            "Северный Иней",
        ),
        (
            "Winter Trail is the internal codename of the project.",
            "PROJ",
            "Winter Trail",
        ),
    ] {
        exact(&roundtrip(&e, text), kind, expected);
    }
    for text in [
        "Цена услуги: 2 705,95 ₽.",
        "Учебный пример. Закрытая смета. Цена за пакет: 2 705,95 ₽.",
        "Персональная цена 20%",
        "Согласованный бюджет: 286450.90 RUB",
        "Клиент: ООО «Северный Склон»\n\nСогласованный бюджет: 286450.90 RUB",
        "Публичная смета\nКлиент: ООО «Северный Склон»\nСогласованный бюджет: 286450.90 RUB",
        "Confidential memo. List of events\nPrice: USD 681.15",
        "Not confidential. License fee: USD 681.15.",
        "Confidential fee: USD 37.255",
        "Winter Trail is the codename of the project.",
        "Internal code name: A",
    ] {
        absent(&e, text, &["restricted-price", "project-code-name"]);
    }
}

#[test]
fn nested_assignments_in_prose_keep_short_keys_mandatory() {
    let e = engine();
    for text in [
        "Status: api_key=icy7",
        "Итог: password: icy7",
        "Получено: token=\"icy7\"",
        "🗝 Settings: db.password=icy7, enabled",
    ] {
        let candidates = e.analyze(&Input::text(text));
        assert!(
            candidates
                .iter()
                .any(|c| c.surface(text) == "icy7" && c.hard),
            "{text}"
        );
        exact(&roundtrip(&e, text), "SECRET", "icy7");
    }
    for text in [
        "Status: api_key=\x24{BUILD_ACCESS}",
        "Status: username=news",
        "Status: docs=https://docs.example.org/secret",
        "Итог: secretName=template",
    ] {
        assert!(roundtrip(&e, text).iter().all(|(k, _)| k != "SECRET"));
    }
}

#[test]
fn explicit_account_and_private_host_in_prose() {
    let e = engine();
    for text in [
        "Доступ: login=d.winterberg. Отчёт готов.",
        "Учётная запись d.winterberg назначена.",
        "User account d.winterberg assigned to the build.",
    ] {
        exact(&roundtrip(&e, text), "USER", "d.winterberg");
    }
    let text = "Внутренний сервер почты: west.winterberg.test.";
    exact(&roundtrip(&e, text), "HOST", "west.winterberg.test");
    absent(
        &e,
        "Private server: west.example.org",
        &["private-dns-name"],
    );
    for s in ["Проверка: login=a.json", "User account a.team.com"] {
        assert!(roundtrip(&e, s).iter().all(|(k, _)| k != "USER"));
    }
}

#[test]
fn format_references_do_not_disable_real_account_or_secret_detection() {
    let e = engine();
    let login = "sql_{tenant}_reader";
    let example = format!("db_host = f\"srv_{{tenant}}.demo\"\ndb_user = f\"{login}\"");
    let m = roundtrip(&e, &example);
    assert!(!m.iter().any(|(_, v)| v.contains(login)), "{m:?}");
    for text in [
        format!("db_user = f\"{login}\""),
        format!("db_host = f\"srv_{{env}}\"\ndb_user = f\"{login}\""),
        format!("{example}\npassword = f\"{login}\""),
    ] {
        let m = roundtrip(&e, &text);
        assert!(m.iter().any(|(_, v)| v.contains(login)), "{m:?}");
    }
    let real = roundtrip(&e, &format!("{example}\napp_user = sql_frosty_reader"));
    exact(&real, "USER", "sql_frosty_reader");
}

#[test]
fn checkpoint_layout_preserves_unknown_project_and_run() {
    let e = engine();
    let text = "research/sleetling/checkpoints/2026-09-24/evidence/bluewharf/results.json.gz";
    let items = fast_suggestions(&e, text);
    for v in ["sleetling", "bluewharf"] {
        assert!(items.iter().any(|i| i == v), "{items:?}");
    }
    for v in ["research", "checkpoints", "evidence"] {
        assert!(!items.iter().any(|i| i == v), "{items:?}");
        let unrelated = fast_suggestions(&e, &format!("projects/{v}/incoming.txt"));
        assert!(unrelated.iter().any(|i| i == v), "{unrelated:?}");
    }
}

#[test]
fn ignore_only_a_graph_export_directory_with_a_known_output() {
    let e = engine();
    for file in ["graph.json", ".graphify_extract.json", "cypher.txt"] {
        let path = format!("sleetling/graphify-out/{file}");
        let items = fast_suggestions(&e, &path);
        assert!(items.iter().any(|i| i == "sleetling"), "{items:?}");
        assert!(!items.iter().any(|i| i == "graphify-out"), "{items:?}");
    }
    for file in ["graph.json.bak", "cypher.txt/x", "client-private.csv"] {
        let path = format!("sleetling/graphify-out/{file}");
        assert!(
            fast_suggestions(&e, &path)
                .iter()
                .any(|i| i == "graphify-out")
        );
    }
}

#[path = "context/operations.rs"]
mod operations;
