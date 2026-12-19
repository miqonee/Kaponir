//! Every contributed pack must earn its own hits, keep its controls and round-trip.
use kaponir_cli::{Config, build_engine, load_packs, pack_from_dir};
use kaponir_core::{Engine, Escape, Input, MaskOptions, Masked, MemoryVault, Principal};
use kaponir_packs::corpus;
use std::{collections::BTreeSet, fs, path::Path};

fn round_trip(engine: &Engine, text: &str) -> Masked {
    let mut vault = MemoryVault::new();
    let opts = MaskOptions {
        owner: "me".into(),
        journal: false,
        ..Default::default()
    };
    let masked = engine.mask(&Input::text(text), &opts, &mut vault).unwrap();
    let restored = engine
        .restore(&masked.text, &Principal::local("me"), &vault, Escape::None)
        .unwrap();
    assert_eq!(restored.text, text);
    masked
}

#[test]
fn contributed_detectors_are_isolated_and_reversible() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../detectors");
    let mut ids = BTreeSet::new();
    for item in fs::read_dir(root).unwrap() {
        let item = item.unwrap();
        let path = item.path();
        if item.file_type().unwrap().is_file() {
            continue;
        }
        assert!(item.file_type().unwrap().is_dir());
        if matches!(
            item.file_name().to_str(),
            Some("community" | "docs" | "examples" | "template")
        ) {
            continue;
        }
        let mut files = BTreeSet::new();
        for member in fs::read_dir(&path).unwrap() {
            let member = member.unwrap();
            assert!(!member.file_type().unwrap().is_symlink());
            files.insert(member.file_name().into_string().unwrap());
        }
        assert_eq!(
            files,
            BTreeSet::from(["detector.toml".into(), "tests".into()])
        );
        let pack = pack_from_dir(&path).unwrap();
        let id = &pack.info().id;
        assert_eq!(item.file_name().to_str().unwrap(), id);
        assert!(id.starts_with("community-") && ids.insert(id.clone()));
        let mut need: BTreeSet<_> = pack
            .recognizers()
            .iter()
            .map(|r| r.id().to_owned())
            .collect();
        let examples = path.join("tests/corpus.jsonl");
        assert!(examples.symlink_metadata().unwrap().is_file());
        assert_eq!(fs::read_dir(path.join("tests")).unwrap().count(), 1);
        let cases = corpus::parse_jsonl(&fs::read_to_string(examples).unwrap()).unwrap();
        assert!(cases.iter().any(|(_, c)| !c.mask.is_empty()));
        assert!(
            cases
                .iter()
                .any(|(_, c)| c.mask.is_empty() && !c.keep.is_empty())
        );
        let mut config = Config {
            pack_dirs: vec![path.clone()],
            ..Default::default()
        };
        let engine =
            build_engine(&config, load_packs(&config).unwrap(), &[], [3; 32], None).unwrap();
        let report = corpus::run_detector(&engine, id, &cases);
        assert!(report.passed(), "{id} {:#?}", report.failures);
        for (line, c) in cases {
            let masked = round_trip(&engine, &c.text);
            if c.mask.is_empty() {
                assert!(masked.replacements.is_empty(), "{id}:{line}");
                assert_eq!(masked.text, c.text, "{id}:{line}");
            }
            for r in &masked.replacements {
                if c.mask.contains(&r.original) {
                    need.remove(&r.recognizer);
                }
            }
        }
        assert!(need.is_empty(), "{id} lacks positive coverage for {need:?}");
        config.pack_dirs.push(path.clone());
        assert!(load_packs(&config).is_err());
        config.disabled_pack_dirs.push(path);
        assert!(
            load_packs(&config)
                .unwrap()
                .iter()
                .all(|p| p.info().id != *id)
        );
    }
    assert!(!ids.is_empty());
}

#[test]
fn build_seals_are_private_only_in_the_enabled_field() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../detectors/community-build");
    let mut cfg = Config::default();
    let text = "📦 сборка build_seal=BLD-7tY27h84 public=BLD-7tY27h84 build_seal=BLD-7tY27h84";
    let value = "BLD-7tY27h84";
    let mask = |cfg: &Config| {
        let engine = build_engine(cfg, load_packs(cfg).unwrap(), &[], [3; 32], None).unwrap();
        round_trip(&engine, text)
    };

    let default = mask(&cfg);
    assert_eq!(default.text, text);
    assert!(default.replacements.is_empty());

    cfg.pack_dirs.push(path.clone());
    let enabled = mask(&cfg);
    assert_eq!(enabled.replacements.len(), 2);
    let starts = [text.find(value).unwrap(), text.rfind(value).unwrap()];
    for (replacement, start) in enabled.replacements.iter().zip(starts) {
        assert_eq!(
            replacement.start..replacement.end,
            start..start + value.len()
        );
        assert_eq!(replacement.original, value);
        assert_eq!(replacement.recognizer, "community-build/build-seal");
    }
    let token = &enabled.replacements[0].token;
    assert_eq!(
        enabled.text,
        format!("📦 сборка build_seal={token} public={value} build_seal={token}")
    );

    cfg.disabled_pack_dirs.push(path);
    let disabled = mask(&cfg);
    assert_eq!(disabled.text, text);
    assert!(disabled.replacements.is_empty());
}

#[test]
fn catalog_matches_every_builtin_pass_in_order() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../detectors");
    let readme = fs::read_to_string(root.join("docs/builtins.md")).unwrap();
    let catalog = readme
        .lines()
        .filter_map(|line| line.strip_prefix("| [`"))
        .filter_map(|row| row.split_once("`](../../crates/kaponir-recognizers/src/"))
        .map(|(id, tail)| {
            let file = tail.split_once(')').unwrap().0;
            let src = root.join("../crates/kaponir-recognizers/src");
            assert!(src.join(file).is_file());
            id
        })
        .collect::<Vec<_>>();
    let builtins = kaponir_recognizers::builtin();
    let runtime = builtins.iter().map(|r| r.id()).collect::<Vec<_>>();
    assert_eq!(catalog, runtime, "refresh detectors/docs/builtins.md");
}
