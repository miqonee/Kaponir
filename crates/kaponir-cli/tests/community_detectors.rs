//! Every contributed pack must earn its own hits, keep its controls and round-trip.
use kaponir_cli::{Config, build_engine, load_packs, pack_from_dir};
use kaponir_core::{Escape, Input, MaskOptions, MemoryVault, Principal};
use std::{collections::BTreeSet, fs, path::Path};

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
        let cases =
            kaponir_packs::corpus::parse_jsonl(&fs::read_to_string(examples).unwrap()).unwrap();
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
        let report = kaponir_packs::corpus::run(&engine, &cases);
        assert!(report.passed(), "{id} {:#?}", report.failures);
        for (line, c) in cases {
            assert!(
                c.mask
                    .iter()
                    .chain(&c.keep)
                    .all(|v| !v.is_empty() && c.text.contains(v)),
                "{id}:{line} missing label"
            );
            let mut vault = MemoryVault::new();
            let opts = MaskOptions {
                owner: "me".into(),
                journal: false,
                ..Default::default()
            };
            let masked = engine
                .mask(&Input::text(&c.text), &opts, &mut vault)
                .unwrap();
            for r in &masked.replacements {
                if c.mask.contains(&r.original) {
                    need.remove(&r.recognizer);
                }
            }
            let restored = engine
                .restore(&masked.text, &Principal::local("me"), &vault, Escape::None)
                .unwrap();
            assert_eq!(restored.text, c.text, "{id}:{line}");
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
