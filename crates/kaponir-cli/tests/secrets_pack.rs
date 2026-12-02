use kaponir_cli::{Config, build_engine, load_packs};
use kaponir_core::rules::{Rule, RuleFile, ScopedRules};
use kaponir_core::{Engine, Escape, Input, MaskOptions, MemoryVault, Principal, Scope};

const BEGIN: &str = "-----BEGIN RSA PRIVATE KEY-----";
const END: &str = "-----END RSA PRIVATE KEY-----";
const LINE: &str = "Aa0Bb1Cc2Dd3Ee4Ff5Gg6Hh7Ii8Jj9Kk";
const CERT: &str = "-----BEGIN CERTIFICATE-----\nYWJj\n-----END CERTIFICATE-----";

fn engine(enabled: bool, rules: &[ScopedRules]) -> Engine {
    let mut cfg = Config::default();
    assert!(!cfg.packs.iter().any(|id| id == "secrets"));
    if enabled {
        cfg.packs.push("secrets".into());
    }
    build_engine(&cfg, load_packs(&cfg).unwrap(), rules, [3; 32], None).unwrap()
}

fn roundtrip(engine: &Engine, text: &str) -> kaponir_core::Masked {
    let opts = MaskOptions::default();
    let mut vault = MemoryVault::new();
    let masked = engine.mask(&Input::text(text), &opts, &mut vault).unwrap();
    let restored = engine
        .restore(
            &masked.text,
            &Principal::local(opts.owner),
            &vault,
            Escape::None,
        )
        .unwrap();
    assert_eq!(restored.text.as_bytes(), text.as_bytes());
    masked
}

#[test]
fn secrets_pack_replaces_each_complete_envelope_once() {
    let e = engine(true, &[]);
    for newline in ["\n", "\r\n", r"\n", r"\r\n"] {
        let first = [BEGIN, LINE, LINE, END].join(newline);
        let second = [BEGIN, LINE, "U0VDT05E", END].join(newline);
        let text = format!("край «{first}{second}»\n{CERT}\n{first} конец");
        let masked = roundtrip(&e, &text);
        assert_eq!(
            masked.text,
            format!("край «ANON_RSA_1ANON_RSA_2»\n{CERT}\nANON_RSA_1 конец")
        );
        assert!(
            masked
                .replacements
                .iter()
                .all(|r| r.protected && r.category == kaponir_core::Category::Credential)
        );
        assert_eq!(masked.replacements.len(), 3);
    }
}

#[test]
fn secrets_pack_preserves_format_and_inner_rule_priority() {
    let rules = [ScopedRules {
        scope: Scope::Personal,
        file: RuleFile {
            rules: vec![Rule {
                kind: "CUSTOM".into(),
                value: Some(LINE.into()),
                ..Rule::default()
            }],
            ..RuleFile::default()
        },
    }];
    let e = engine(true, &rules);
    let key = format!("{BEGIN}\n{LINE}\n{END}");
    let json = serde_json::json!({"private_key": key}).to_string();
    assert_eq!(roundtrip(&e, &json).text, r#"{"private_key":"ANON_RSA_1"}"#);
    assert_eq!(roundtrip(&e, &format!("${key}42")).text, "$${ANON_RSA_1}42");
    assert_eq!(
        roundtrip(&e, &format!("${{ {key} }}")).text,
        "${ ${ANON_RSA_1} }"
    );
    let literal = format!("{BEGIN}\nANON_SVC_7\n{END}");
    let masked = roundtrip(&e, &literal);
    assert_eq!(masked.text, "ANON_RSA_1");
    assert_eq!(masked.literals, 0);
}

#[test]
fn secrets_pack_falls_back_on_incomplete_or_foreign_blocks() {
    let on = engine(true, &[]);
    let off = engine(false, &[]);
    let complete = format!("{BEGIN}\n{LINE}\n{LINE}\n{END}");
    assert_eq!(
        roundtrip(&off, &complete).text,
        format!("{BEGIN}\nANON_SECRET_1\n{END}")
    );
    for text in [
        format!("{BEGIN}\n{LINE}\n{LINE}"),
        format!("{BEGIN}\n{LINE}\n-----END PRIVATE KEY-----"),
        format!("-----BEGIN PRIVATE KEY-----\n{LINE}\n-----END PRIVATE KEY-----"),
        format!("{BEGIN}\n{LINE}\n{CERT}\n{END}"),
        format!(r#"{{"a":"{BEGIN}\n{LINE}","b":"{END}"}}"#),
    ] {
        let masked = roundtrip(&on, &text);
        assert_eq!(masked.text, roundtrip(&off, &text).text);
        assert!(!masked.text.contains(LINE));
        assert!(!masked.text.contains("ANON_RSA_"));
    }
    let nested = format!("{BEGIN}\n{LINE}\n{complete}");
    assert_eq!(
        roundtrip(&on, &nested).text,
        format!("{BEGIN}\nANON_SECRET_1\nANON_RSA_1")
    );
}

#[test]
fn overlapping_rule_retains_protection_outside_the_envelope() {
    let outer = format!("outside {BEGIN}");
    let rules = [ScopedRules {
        scope: Scope::Personal,
        file: RuleFile {
            rules: vec![Rule {
                kind: "CUSTOM".into(),
                value: Some(outer),
                ..Rule::default()
            }],
            ..RuleFile::default()
        },
    }];
    let source = format!("outside {BEGIN}\n{LINE}\n{END}!");
    let masked = roundtrip(&engine(true, &rules), &source);
    assert_eq!(masked.text, "ANON_CUSTOM_1ANON_RSA_1!");
}
