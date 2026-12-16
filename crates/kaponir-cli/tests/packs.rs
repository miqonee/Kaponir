//! Языковые пакеты в сборе: размеченные корпуса `packs/*/tests/corpus.jsonl` и круговой путь
//! «маскирование → ответ модели с окончаниями → восстановление».

use kaponir_cli::{Config, build_engine, load_packs};
use kaponir_core::{Engine, Escape, Input, MaskOptions, MemoryVault, Principal};
use std::path::Path;

#[path = "packs/context.rs"]
mod context;

fn engine() -> Engine {
    let cfg = Config::default();
    build_engine(&cfg, load_packs(&cfg).unwrap(), &[], [3; 32], None).unwrap()
}

// The catalog includes disabled builtins. Independently installed
// directories carry their own versions and are outside this release.
#[test]
fn builtin_dictionaries_share_the_fast_detector_release() {
    let expected = "5.1.0";
    for id in kaponir_packs::builtin_ids()
        .into_iter()
        .chain(["region-ru"])
    {
        let pack = kaponir_cli::builtin_pack(id).unwrap();
        let info = pack.info();
        assert_eq!(info.id, id);
        assert_eq!(info.version, expected, "outdated builtin {id}");
        assert_eq!(info.api_version, kaponir_core::PACK_API_VERSION);
    }
}

fn corpus(pack: &str) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packs")
        .join(pack)
        .join("tests/corpus.jsonl");
    let cases =
        kaponir_packs::corpus::parse_jsonl(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert!(!cases.is_empty());
    let r = kaponir_packs::corpus::run(&engine(), &cases);
    assert!(r.passed(), "{pack}: {:#?}", r.failures);
}

#[test]
fn lang_ru_corpus() {
    corpus("lang-ru");
}

#[test]
fn lang_en_corpus() {
    corpus("lang-en");
}

fn opts() -> MaskOptions {
    MaskOptions {
        owner: "me".into(),
        ..MaskOptions::default()
    }
}

#[test]
fn names_keep_case_endings_and_restore_inflected_forms() {
    let e = engine();
    let mut v = MemoryVault::new();
    let me = Principal::local("me");
    let m = e
        .mask(
            &Input::text("Иван Петров согласовал. Передай Анне Смирновой отчёт."),
            &opts(),
            &mut v,
        )
        .unwrap();
    assert_eq!(
        m.text,
        "ANON_FNAME_1 ANON_LNAME_1 согласовал. Передай ANON_FNAME_2е ANON_LNAME_2ой отчёт."
    );

    // Модель склоняет плейсхолдеры сама: окончание после токена восстанавливается по парадигме.
    let answer = "Напомню ANON_FNAME_1у ANON_LNAME_1у, а с ANON_FNAME_2ой ANON_LNAME_2ой я уже говорил. ANON_LNAME_1 в курсе.";
    let r = e.restore(answer, &me, &v, Escape::None).unwrap();
    assert_eq!(
        r.text,
        "Напомню Ивану Петрову, а с Анной Смирновой я уже говорил. Петров в курсе."
    );

    // Другая форма той же фамилии получает тот же токен: в vault — начальная форма.
    let again = e
        .mask(&Input::text("Звонил Петрову Ивану"), &opts(), &mut v)
        .unwrap();
    assert_eq!(again.text, "Звонил ANON_LNAME_1у ANON_FNAME_1у");
}

#[test]
fn session_memory_finds_inflected_forms_of_known_names() {
    let e = engine();
    let mut v = MemoryVault::new();
    let first = e
        .mask(
            &Input::text("Ответственный: Голошанов Сергей"),
            &opts(),
            &mut v,
        )
        .unwrap();
    assert_eq!(first.text, "Ответственный: ANON_LNAME_1 ANON_FNAME_1");
    // Контекст человека позволяет разобрать и строчную словоформу. Регистр входит в ключ
    // соответствия: у одинаковых «токен + окончание» должны быть разные исходные формы.
    let o = MaskOptions {
        known: first.known,
        ..opts()
    };
    let next = e
        .mask(
            &Input::text("отправь голошанову и Голошанову ссылку"),
            &o,
            &mut v,
        )
        .unwrap();
    assert_eq!(next.text, "отправь ANON_LNAME_2у и ANON_LNAME_1у ссылку");
    let restored = e
        .restore(&next.text, &Principal::local("me"), &v, Escape::None)
        .unwrap();
    assert_eq!(restored.text, "отправь голошанову и Голошанову ссылку");
}

#[test]
fn lowercase_name_needs_morphology_and_person_context() {
    let e = engine();
    let mut v = MemoryVault::new();
    let m = e
        .mask(
            &Input::text("передайте голошанову письмо и передайте документы"),
            &opts(),
            &mut v,
        )
        .unwrap();
    assert_eq!(
        m.text,
        "передайте ANON_LNAME_1у письмо и передайте документы"
    );
}

#[test]
fn technical_adjectives_are_not_surnames_in_ordinary_text() {
    let e = engine();
    for text in [
        "Технический директор проверил межсетевой экран.",
        "Оптический кабель и оптическое волокно готовы.",
        "Заказчик проверяет физическую комплектацию.",
        "Управление межсетевым экраном и проверка оптического кабеля.",
        "Проверка техническому директору: физическая комплектация готова.",
    ] {
        let mut vault = MemoryVault::new();
        let masked = e.mask(&Input::text(text), &opts(), &mut vault).unwrap();
        assert_eq!(masked.text, text, "{:#?}", masked.replacements);
    }
}

#[test]
fn technical_word_collisions_keep_full_names_and_explicit_private_rules() {
    use kaponir_core::rules::{Rule, RuleFile, ScopedRules};
    use kaponir_core::{Scope, UncertainAction};

    let mut cfg = Config::default();
    cfg.policy.uncertain = Some(UncertainAction::Keep);
    let e = build_engine(&cfg, load_packs(&cfg).unwrap(), &[], [3; 32], None).unwrap();
    let mut vault = MemoryVault::new();
    let text = concat!(
        "Иван Иванович Технический согласовал. Анна Сергеевна Физическая подписала. ",
        "Павел Олегович Оптический проверил. Андрей Сергеевич Межсетевой ответил."
    );
    let masked = e.mask(&Input::text(text), &opts(), &mut vault).unwrap();
    assert_eq!(masked.replacements.len(), 12);
    for surname in ["Технический", "Физическая", "Оптический", "Межсетевой"]
    {
        assert!(!masked.text.contains(surname), "{surname}: {}", masked.text);
    }
    assert_eq!(
        e.restore(&masked.text, &Principal::local("me"), &vault, Escape::None)
            .unwrap()
            .text,
        text
    );

    let rules = [ScopedRules {
        scope: Scope::Personal,
        file: RuleFile {
            rules: vec![Rule {
                kind: "PROJ".into(),
                value: Some("Оптический".into()),
                ..Rule::default()
            }],
            ..RuleFile::default()
        },
    }];
    let explicit = build_engine(&cfg, load_packs(&cfg).unwrap(), &rules, [3; 32], None).unwrap();
    let source = "Оптический кабель";
    let mut vault = MemoryVault::new();
    let masked = explicit
        .mask(&Input::text(source), &opts(), &mut vault)
        .unwrap();
    assert!(!masked.text.contains("Оптический"));
    assert_eq!(
        explicit
            .restore(&masked.text, &Principal::local("me"), &vault, Escape::None)
            .unwrap()
            .text,
        source
    );
}

#[test]
fn name_before_json_escape_is_not_a_windows_path() {
    let e = engine();
    let mut v = MemoryVault::new();
    let m = e
        .mask(
            &Input::text(r"reviewer: Alice Brown\nКонтакты"),
            &opts(),
            &mut v,
        )
        .unwrap();
    assert_eq!(m.text, r"reviewer: ANON_FNAME_1 ANON_LNAME_1\nКонтакты");
}

#[test]
fn lowercase_name_in_json_roundtrips_exactly() {
    let e = engine();
    let mut v = MemoryVault::new();
    let text = concat!(
        "{\n  \"instructions\": \"Ответственный: Михаил Голошанов\\n",
        "передайте голошанову письмо о проверке доступа.\\n\\nРаздел 01.\\n\"\n}"
    );
    let m = e.mask(&Input::text(text), &opts(), &mut v).unwrap();
    let candidates = e.analyze(&Input::text(text));
    assert!(
        !m.text.contains("голошанову"),
        "{}\n{candidates:#?}",
        m.text
    );
    assert!(!m.text.contains("Голошанов"), "{}", m.text);
    let restored = e
        .restore(&m.text, &Principal::local("me"), &v, Escape::None)
        .unwrap();
    assert_eq!(restored.text, text);
}

#[test]
fn english_possessive_stays_after_token() {
    let e = engine();
    let mut v = MemoryVault::new();
    let m = e
        .mask(
            &Input::text("Mr. Smith's laptop and John Doe’s phone"),
            &opts(),
            &mut v,
        )
        .unwrap();
    assert_eq!(
        m.text,
        "Mr. ANON_LNAME_1's laptop and ANON_FNAME_1 ANON_LNAME_2’s phone"
    );
    let r = e
        .restore(&m.text, &Principal::local("me"), &v, Escape::None)
        .unwrap();
    assert_eq!(r.text, "Mr. Smith's laptop and John Doe’s phone");
}

#[test]
fn resource_columns_and_environment_manifests_mask_and_restore() {
    let e = engine();
    let text = concat!(
        "Пример\nzone-frost-42 Ready worker 2d v1.32.3\n",
        "pod/jobs 1/1 Running 0 2h 10.8.0.12 zone-frost-42 <none> <none>\n",
        "pods \"mount-frost\" is forbidden: policy\n",
        "./argocd-apps/prod-west/zyxwidget.yaml\n",
        "argocd/applications/uat/zyxwidget.yml\n",
        "C:\\argocd-apps\\prod\\zyxwidget.yaml\n"
    );
    let mut v = MemoryVault::new();
    let m = e.mask(&Input::text(text), &opts(), &mut v).unwrap();
    for (kind, value, count) in [
        ("HOST", "zone-frost-42", 2),
        ("SVC", "mount-frost", 1),
        ("PATH", "zyxwidget", 3),
        ("IP", "10.8.0.12", 1),
    ] {
        assert_eq!(
            m.replacements
                .iter()
                .filter(|r| { r.kind == kind && &text[r.start..r.end] == value })
                .count(),
            count,
            "{}",
            m.text
        );
    }
    assert!(m.text.contains(" Ready worker 2d v1.32.3"));
    assert!(m.text.contains(".yaml"));
    assert_eq!(
        e.restore(&m.text, &Principal::local("me"), &v, Escape::None)
            .unwrap()
            .text,
        text
    );
}

#[test]
fn ordinary_yaml_and_known_basenames_do_not_gain_manifest_evidence() {
    let e = engine();
    for text in [
        "docs/prod-west/zyxwidget.yaml",
        "my-argocd-apps/prod/zyxwidget.yaml",
        "./argocd-apps/tutorial/zyxwidget.yaml",
        "argocd-apps/prod/values.yaml",
        "argocd-apps/prod/zyxwidget-ab.yaml",
        "argocd-apps/prod/zyxwidget.yaml?ref",
        "argocd-apps/prod/zyxwidget.json",
        "argocd-apps/prod/zyxwidget.yaml/values.yaml",
        "\"argocd-apps/prod/zyxwidget.yaml incomplete\"",
    ] {
        let m = e
            .mask(&Input::text(text), &opts(), &mut MemoryVault::new())
            .unwrap();
        assert_eq!(m.text, text);
    }
}

#[test]
fn russian_headings_and_counts_are_not_people_but_real_initials_still_work() {
    let e = engine();
    for text in [
        "- **A. Выбор модели**\n- **B. Разбор данных**",
        "Вызовов API за час. Документов в очереди. Символов всего.",
        "Русский язык. Английский язык. Ручной ввод.",
    ] {
        let m = e
            .mask(&Input::text(text), &opts(), &mut MemoryVault::new())
            .unwrap();
        assert_eq!(m.text, text);
    }
    for text in [
        "**A. Петров**",
        "**A. Доу**",
        "A. Smith",
        "**А. Б. Петров**",
        "Иван Русский",
    ] {
        let mut v = MemoryVault::new();
        let m = e.mask(&Input::text(text), &opts(), &mut v).unwrap();
        assert!(
            m.replacements.iter().any(|r| r.kind == "LNAME"),
            "{}",
            m.text
        );
        assert_eq!(
            e.restore(&m.text, &Principal::local("me"), &v, Escape::None)
                .unwrap()
                .text,
            text
        );
    }
}

#[test]
fn weak_russian_labels_do_not_move_from_masking_to_discovery() {
    use kaponir_core::discover::{Document, ModelCandidate, analyze};
    let e = engine();
    let mut doc = Document {
        name: "status.txt".into(),
        text: "Вызовов API за час. Русский язык. Основной список.".into(),
        format: kaponir_core::Format::Text,
        model_candidates: vec![],
    };
    let report = analyze(&e, std::slice::from_ref(&doc));
    assert!(
        !report
            .suggestions
            .iter()
            .any(|s| matches!(s.kind.as_str(), "LNAME" | "MNAME"))
    );
    doc.model_candidates.push(ModelCandidate {
        value: "Основной".into(),
        kind: "PROJ".into(),
        quote: "Основной список".into(),
    });
    let report = analyze(&e, &[doc]);
    assert!(
        report
            .suggestions
            .iter()
            .any(|s| s.value == "Основной" && s.kind == "PROJ")
    );
}

#[test]
fn units_and_technical_acronyms_do_not_start_a_person_or_a_journal_entry() {
    let e = engine();
    for text in [
        "Latency 125ms. Then retry. Timeout 500 ms. Since yesterday. DONE_MS. Fine.",
        "Время 200\u{202f}ms. Or try once more.",
        "Open a new MR. But this is pending. Merge the MR. The build continues.",
        "Merge the MR. If [SVC] is ready, restart.",
        "Сервис Сертификатов. Поле Country. 10: Тестовым подам нужен лимит.",
    ] {
        let m = e
            .mask(&Input::text(text), &opts(), &mut MemoryVault::new())
            .unwrap();
        assert_eq!(m.text, text);
        assert!(m.review_items.is_empty());
    }
    for (text, surname) in [
        ("Ms. Carter said hello.", "Carter"),
        ("MR. Smith called.", "Smith"),
        ("MR. Will Smith arrived.", "Smith"),
        ("42Mr. Smith called.", "Smith"),
        ("Dr. Brown left.", "Brown"),
        ("50 ms. Ivan Petrov arrived.", "Petrov"),
        ("Иван Тестовый", "Тестовый"),
        ("Имя: Сергей Плагин", "Плагин"),
    ] {
        let mut v = MemoryVault::new();
        let m = e.mask(&Input::text(text), &opts(), &mut v).unwrap();
        let start = text.find(surname).unwrap();
        assert!(
            m.replacements
                .iter()
                .any(|r| r.start <= start && r.end >= start + surname.len()),
            "{text}"
        );
        assert_eq!(
            e.restore(&m.text, &Principal::local("me"), &v, Escape::None)
                .unwrap()
                .text,
            text
        );
    }
}

fn fast_suggestions(e: &Engine, text: &str) -> Vec<String> {
    use kaponir_core::discover::{Document, analyze};
    let doc = Document {
        name: "check.txt".into(),
        text: text.into(),
        format: kaponir_core::Format::Text,
        model_candidates: vec![],
    };
    analyze(e, &[doc])
        .suggestions
        .into_iter()
        .map(|s| s.value)
        .collect()
}

#[test]
fn discovery_skips_token_fragments_with_the_configured_prefix() {
    let cfg = Config {
        token_prefix: "REPL".into(),
        ..Default::default()
    };
    let e = build_engine(&cfg, load_packs(&cfg).unwrap(), &[], [3; 32], None).unwrap();
    let text = concat!(
        "project=\"[PROJ]\"\nproject: REPL_PROJ_12\n",
        "project: REPL_PROJ_h012abc\n",
        "/home/REPL_ORG_1/REPL_USER_22/otherfiles\n",
        "pod=repl-svc-23-webhook-123ab\n",
        "project Arcticfjord\nproject: ANON_PROJ_12"
    );
    let suggestions = fast_suggestions(&e, text);
    for value in ["Arcticfjord", "ANON_PROJ_12"] {
        assert!(suggestions.iter().any(|s| s == value), "{suggestions:?}");
    }
    assert!(
        !suggestions
            .iter()
            .any(|s| s.to_ascii_lowercase().starts_with("repl") || s == "[PROJ]"),
        "{suggestions:?}"
    );
}

#[test]
fn discovery_keeps_independent_evidence_for_a_secret_and_a_path() {
    use kaponir_core::discover::{Document, ModelCandidate, analyze};
    let e = engine();
    let doc = Document {
        name: "check.txt".into(),
        text: "project: ANON_PROJ_12\ncrates/zyxfrost/src/main.rs".into(),
        format: kaponir_core::Format::Text,
        model_candidates: vec![
            ModelCandidate {
                value: "ANON_PROJ_12".into(),
                kind: "SECRET".into(),
                quote: "project: ANON_PROJ_12".into(),
            },
            ModelCandidate {
                value: "crates".into(),
                kind: "PATH".into(),
                quote: "crates/zyxfrost/src/main.rs".into(),
            },
        ],
    };
    let report = analyze(&e, &[doc]);
    for (value, kind) in [("ANON_PROJ_12", "SECRET"), ("crates", "PATH")] {
        assert!(
            report
                .suggestions
                .iter()
                .any(|s| s.value == value && s.kind == kind),
            "{:?}",
            report.suggestions
        );
    }
}

#[test]
fn discovery_distinguishes_prose_from_explicit_assignments() {
    let e = engine();
    let prose = "The client would fail. A client has changed. The project seems stalled. Клиент получает ответ. Проект проверен.";
    assert!(fast_suggestions(&e, prose).is_empty());
    let values = fast_suggestions(
        &e,
        "client: would\nclient \"rather\"\nproject: seems\nproject AuroraX\nclient Keplertown",
    );
    for name in ["would", "rather", "seems", "AuroraX", "Keplertown"] {
        assert!(values.iter().any(|v| v == name), "{values:?}");
    }
}

#[test]
fn discovery_limits_path_exclusions_to_the_structural_component() {
    let e = engine();
    for (text, excluded, kept) in [
        (
            "./vendor/phpseclib/phpseclib/phpseclib/Math/Frostwidget.php",
            "phpseclib",
            "Frostwidget",
        ),
        ("crates/zyxfrost/src/main.rs", "crates", "zyxfrost"),
        (
            "https://api.github.com/repos/zyxfrost/polarwidget/commits{/sha}",
            "repos",
            "zyxfrost",
        ),
        (
            "https://api.github.com/repos/zyxfrost/polarwidget/commits{/sha}",
            "sha",
            "polarwidget",
        ),
        ("~/.codex/skills/frostskill/SKILL.md", "SKILL", "frostskill"),
    ] {
        let values = fast_suggestions(&e, text);
        assert!(!values.iter().any(|v| v == excluded), "{values:?}");
        assert!(values.iter().any(|v| v == kept), "{values:?}");
    }
    let unrelated = fast_suggestions(
        &e,
        concat!(
            "refs/tags/zerofrost\n./myvendor/phpseclib/phpseclib/Frostwidget.php\n",
            "https://code.internal.example/repos/zyxfrost/polarwidget/sha\n",
            "https://api.github.com/users/zyxfrost/repos{/repo}\n",
            "./docs/zyxfrost/SKILL.md\n./docs/crates/zyxfrost/src/main.rs"
        ),
    );
    for name in [
        "refs",
        "phpseclib",
        "repos",
        "repo",
        "sha",
        "SKILL",
        "crates",
    ] {
        assert!(unrelated.iter().any(|v| v == name), "{unrelated:?}");
    }
}

#[test]
fn kubernetes_task_ids_are_atomic_in_status_and_rollout_messages() {
    let e = engine();
    let text = concat!(
        "Наблюдение\r\n",
        "frostlab-check-67589bf8b4-z45qp 0/1 ContainerCreating 0 41s <none> edge-worker-3\n",
        "pod/frostlab-backup-28694321-gd2pn 1/1 Completed 0 2m\n",
        "pod/frostlab-icicle-a 0/1 Pending 0 17s\n",
        "deployment.apps/frostlab-probe   1/1 1 1 4d\n",
        "replicaset.apps/frostlab-restore-677df7889b 1 1 1 3m\n",
        "Waiting for deployment \"frostlab-migration\" rollout to finish: 0 of 1\n",
        "frostlab-icicle-b\tnimbus-worker-9\tPending\t42s\n"
    );
    let mut vault = MemoryVault::new();
    let m = e.mask(&Input::text(text), &opts(), &mut vault).unwrap();
    for value in [
        "frostlab-check-67589bf8b4-z45qp",
        "edge-worker-3",
        "frostlab-backup-28694321-gd2pn",
        "frostlab-icicle-a",
        "frostlab-probe",
        "frostlab-restore-677df7889b",
        "frostlab-migration",
        "frostlab-icicle-b",
        "nimbus-worker-9",
    ] {
        assert!(
            m.replacements
                .iter()
                .any(|r| r.recognizer == "kubernetes" && &text[r.start..r.end] == value),
            "{value}: {}",
            m.text
        );
    }
    assert!(m.text.contains("0/1 ContainerCreating 0 41s <none>"));
    assert_eq!(
        e.restore(&m.text, &Principal::local("me"), &vault, Escape::None)
            .unwrap()
            .text,
        text
    );
}

#[test]
fn generic_replicas_and_incomplete_tables_do_not_acquire_full_task_masks() {
    let text = concat!(
        "db-1 1/1 Running 0 1d\n",
        "pod/redwood-db-2 1/1 Running 0 3h\n",
        "frostlab-check-67589bf8b4-z45qp\n",
        "frostlab-check-67589bf8b4-z45qp 1/1 Running\n",
        "frostlab-check-67589bf8b4-aeiou 0/1 Running 0 4s\n",
        "pod/nimbus-tree-4-67589bf8b4-z45qp 1/1 Running 0 5d\n",
        "deployment.apps/frostlab-check created\n",
        "frostlab-icicle-a worker Pending 42s\n",
        "test-worker-12 Pending 10s\n"
    );
    let m = engine()
        .mask(&Input::text(text), &opts(), &mut MemoryVault::new())
        .unwrap();
    assert!(
        !m.replacements.iter().any(|r| r.recognizer == "kubernetes"),
        "{}",
        m.text
    );
}

#[test]
fn session_url_keeps_id_whole_and_preserves_request_structure() {
    let e = engine();
    let id = "ses_a1b2c3d4e5f6g7h8i9j0k1l2m3";
    let s = format!("Запрос https://example.org/api/session/{id}/message?limit=9");
    let mut vault = MemoryVault::new();
    let m = e.mask(&Input::text(&s), &opts(), &mut vault).unwrap();
    assert!(
        m.replacements
            .iter()
            .any(|r| &s[r.start..r.end] == id && r.kind == "ID"),
        "{}",
        m.text
    );
    assert!(m.text.ends_with("/message?limit=9"));
    assert_eq!(
        e.restore(&m.text, &Principal::local("me"), &vault, Escape::None)
            .unwrap()
            .text,
        s
    );
    for bad in [
        format!("/other/{id}"),
        format!("/session/{id}extra"),
        "/session/ses_example".into(),
    ] {
        let url = format!("https://example.org{bad}");
        assert!(
            !e.analyze(&Input::text(&url))
                .iter()
                .any(|c| c.evidence.iter().any(|ev| ev.source == "session-url"))
        );
    }
}

#[test]
fn technical_headings_and_unicode_properties_keep_personal_counterexamples() {
    let e = engine();
    for text in [
        "Анализ на узле A. На сервере создан файл.",
        "Параметр — D. Ручной выбор сохраняется.",
        "Ll Lm Lo Lowercase_Letter Lt Lu M Mark Math_Symbol Mc Me Mn",
        "Проверяем резервирование и DR. Потребует миграции данных.",
        "| **B. Зигзаг** | `demo` |\n**A. Шеврон, зависит от скорости** — описание",
        "Чекбокс // Галочка появляется сразу.",
        "const x=run([Ab,Xz,Dc,Vb,A8,Xh,Ann,Te,Xe,Ay,My]),Qz=[Aa];",
    ] {
        let m = e
            .mask(&Input::text(text), &opts(), &mut MemoryVault::new())
            .unwrap();
        assert!(
            !m.replacements.iter().any(|r| r.recognizer == "names"),
            "{text} -> {}",
            m.text
        );
    }
    for (text, value) in [
        ("**A. Доу**, участник комитета", "Доу"),
        ("**A. Б. Петров**", "Петров"),
        ("DR. Brown arrived.", "Brown"),
        ("Will Smith presents.", "Will"),
        ("Aria Johnson presents.", "Aria"),
        ("Галочка Иванова", "Иванова"),
    ] {
        let m = e
            .mask(&Input::text(text), &opts(), &mut MemoryVault::new())
            .unwrap();
        assert!(!m.text.contains(value), "{text} -> {}", m.text);
    }
}

#[test]
fn composer_suggestions_match_published_paths_and_only_those_paths() {
    let e = engine();
    let root = "vendor/phpseclib/phpseclib/phpseclib/Crypt";
    let path = format!("frostwidget/{root}/AES.php");
    let public = fast_suggestions(&e, &path);
    assert!(!public.iter().any(|v| v == "Crypt"), "{public:?}");
    assert!(public.iter().any(|v| v == "frostwidget"), "{public:?}");
    for path in [
        format!("./{root}/Frostwidget.php"),
        format!("./{root}/AES.php.backup"),
        format!("./{root}/AES.php?internal=true"),
        format!("./{root}/../Crypt/AES.php"),
        format!("my{root}/AES.php"),
        format!("subdir/../{root}/AES.php"),
    ] {
        let values = fast_suggestions(&e, &path);
        assert!(values.iter().any(|v| v == "Crypt"), "{path} -> {values:?}");
    }
    let mixed = fast_suggestions(&e, &format!("{path}\n./hidden/Crypt/Nebulawidget.php"));
    assert!(mixed.iter().any(|v| v == "Crypt"));
    assert!(mixed.iter().any(|v| v == "Nebulawidget"));
}

#[test]
fn scoped_infra_identifiers_are_reversible_without_blanket_uuid_rules() {
    let e = engine();
    let uid = "f95b8d8e-0cff-47b5-8392-7d5a5494b780";
    let positive = [
        (format!("Тест controller-uid={uid}"), uid),
        (
            format!("batch.kubernetes.io/controller-uid={uid},job-name=frost"),
            uid,
        ),
        (format!(r#"{{"diskUUID": "{uid}"}}"#), uid),
        (
            format!(r#"{{"uid":"{uid}", "labels": {{"app.kubernetes.io/instance":"demo"}}}}"#),
            uid,
        ),
        (
            "Restic created repository `af2e253191`.".to_string(),
            "af2e253191",
        ),
        ("restic returned snapshot 00feed24.".to_string(), "00feed24"),
        (
            "restic ls /tmp/snapshot_2026-08-22_190521.db.gz".to_string(),
            "snapshot_2026-08-22_190521.db.gz",
        ),
        (
            "RESTIC: static_manifests_2026-08-22_190521.tar.gz".to_string(),
            "static_manifests_2026-08-22_190521.tar.gz",
        ),
    ];
    for (text, value) in positive {
        let mut vault = MemoryVault::new();
        let result = e.mask(&Input::text(&text), &opts(), &mut vault).unwrap();
        assert!(
            result
                .replacements
                .iter()
                .any(|r| r.recognizer == "infra" && &text[r.start..r.end] == value),
            "{}",
            result.text
        );
        assert_eq!(
            e.restore(&result.text, &Principal::local("me"), &vault, Escape::None)
                .unwrap()
                .text,
            text
        );
    }
    let negative = [
        format!("request-id={uid}"),
        format!("my-controller-uid={uid}"),
        format!("controller-uid={uid}-tail"),
        format!(r#"{{"uid":"{uid}", "labels":{{"account":"red"}}}}"#),
        format!("pvc-{uid}"),
        "controller-uid=00000000-0000-0000-0000-000000000000".to_string(),
        "snapshot 00feed24; snapshot_2026-08-22_190521.db.gz".to_string(),
        "restic: snapshot_2026-08-22_190521.db.gz.example".to_string(),
        "restic: snapshot_2026-08-22_259921.db.gz".to_string(),
        format!("restic {} snapshot 00feed24", "я".repeat(120)),
    ];
    for text in negative {
        assert!(
            !e.analyze(&Input::text(&text))
                .iter()
                .any(|c| c.recognizer == "infra"),
            "{text}"
        );
    }
}

#[test]
fn backup_job_and_pod_share_a_role_but_keep_distinct_boundaries() {
    let e = engine();
    for (text, value) in [
        (
            "job.batch/cluster-etcd-backup-28549132 1/1 26s 7h",
            "cluster-etcd-backup-28549132",
        ),
        (
            "pod/cluster-etcd-backup-28549132-wslbz 1/1 Completed 0 7h",
            "cluster-etcd-backup-28549132-wslbz",
        ),
    ] {
        let m = e
            .mask(&Input::text(text), &opts(), &mut MemoryVault::new())
            .unwrap();
        assert!(
            m.replacements
                .iter()
                .any(|r| r.recognizer == "kubernetes" && &text[r.start..r.end] == value),
            "{}",
            m.text
        );
    }
}

#[test]
fn all_published_composer_entries_are_sorted_bounded_and_relative() {
    let paths = include_str!("../../kaponir-core/src/discover/phpseclib-3.0.59.txt")
        .lines()
        .collect::<Vec<_>>();
    assert_eq!(paths.len(), 338);
    assert!(paths.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(paths.iter().all(|p| p.starts_with("phpseclib/")
        && p.len() < 128
        && kaponir_core::rules::unambiguous_path(p, '/')));
}
