//! Standalone, opt-in, data-only recognizers. No paths, code loading, KEEP or custom executables.
use super::PackError;
use kaponir_core::{
    AnalyzeCtx, Candidate, Input, Lexicon, PACK_API_VERSION, Pack, PackInfo, PackKind, Polarity,
    Recognizer, kinds,
};
use regex::{Regex, RegexBuilder};
use serde::Deserialize;
use std::{collections::BTreeSet, io::Read, path::Path};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    id: String,
    version: String,
    api_version: u32,
    license: String,
    description: String,
    detector: Vec<Definition>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Definition {
    id: String,
    kind: String,
    pattern: String,
}
#[derive(Clone)]
struct Pattern {
    id: String,
    regex: Regex,
    kind: String,
}

pub struct DetectorPack {
    info: PackInfo,
    lexicon: Lexicon,
    patterns: Vec<Pattern>,
}

fn slug(value: &str) -> bool {
    (1..=48).contains(&value.len())
        && value.starts_with(|c: char| c.is_ascii_lowercase())
        && value
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

impl DetectorPack {
    pub fn from_dir(dir: &Path) -> Result<Self, PackError> {
        let path = dir.join("detector.toml");
        let error = |msg: String| PackError::Load {
            path: path.display().to_string(),
            msg,
        };
        if dir
            .join("pack.toml")
            .try_exists()
            .map_err(|e| error(e.to_string()))?
        {
            return Err(error("use exactly one manifest per directory".into()));
        }
        let meta = path.symlink_metadata().map_err(|e| error(e.to_string()))?;
        if !meta.is_file() || meta.len() > 32768 {
            return Err(error(
                "expected a regular detector.toml up to 32 KiB".into(),
            ));
        }
        let mut text = String::new();
        std::fs::File::open(&path)
            .and_then(|f| f.take(32769).read_to_string(&mut text))
            .map_err(|e| error(e.to_string()))?;
        Self::parse(&text).map_err(error)
    }

    fn parse(text: &str) -> Result<Self, String> {
        if text.len() > 32768 {
            return Err("detector.toml exceeds 32 KiB".into());
        }
        let m: Manifest = toml::from_str(text).map_err(|e| e.to_string())?;
        if m.api_version != PACK_API_VERSION
            || !m.id.strip_prefix("community-").is_some_and(slug)
            || m.version.split('.').count() != 3
            || !m
                .version
                .split('.')
                .all(|n| n.parse::<u16>().is_ok_and(|v| v.to_string() == n))
            || m.license != "Apache-2.0"
            || !(1..=256).contains(&m.description.trim().len())
            || m.description.chars().any(char::is_control)
            || !(1..=8).contains(&m.detector.len())
        {
            return Err("invalid community detector metadata, API or count".into());
        }
        let mut ids = BTreeSet::new();
        let mut patterns = Vec::new();
        for d in m.detector {
            if !slug(&d.id)
                || !ids.insert(d.id.clone())
                || !kinds::STANDARD.contains(&d.kind.as_str())
                || d.pattern.len() > 1024
            {
                return Err(
                    "invalid or duplicate detector id, unsupported kind or pattern too long".into(),
                );
            }
            let hir = regex_syntax::Parser::new()
                .parse(&d.pattern)
                .map_err(|e| e.to_string())?;
            if hir.properties().minimum_len().is_none_or(|n| n == 0)
                || hir.properties().maximum_len().is_none_or(|n| n > 4096)
            {
                return Err("use a nonempty bounded expression up to 4096 bytes".into());
            }
            let regex = RegexBuilder::new(&d.pattern)
                .size_limit(512 * 1024)
                .dfa_size_limit(512 * 1024)
                .build()
                .map_err(|e| e.to_string())?;
            if regex.captures_len() != 2
                || regex.capture_names().nth(1) != Some(Some("mask"))
                || regex.static_captures_len() != Some(2)
            {
                return Err("expected exactly one required capture named mask".into());
            }
            patterns.push(Pattern {
                id: format!("{}/{}", m.id, d.id),
                regex,
                kind: d.kind,
            });
        }
        Ok(Self {
            info: PackInfo {
                id: m.id,
                version: m.version,
                kind: PackKind::Domain,
                api_version: m.api_version,
                scripts: vec![],
                license: m.license,
                description: m.description,
            },
            lexicon: Lexicon::default(),
            patterns,
        })
    }
}

impl Pack for DetectorPack {
    fn info(&self) -> &PackInfo {
        &self.info
    }
    fn lexicon(&self) -> &Lexicon {
        &self.lexicon
    }
    fn recognizers(&self) -> Vec<Box<dyn Recognizer>> {
        self.patterns
            .iter()
            .cloned()
            .map(|p| Box::new(p) as Box<dyn Recognizer>)
            .collect()
    }
}

impl Recognizer for Pattern {
    fn id(&self) -> &str {
        &self.id
    }
    fn analyze(&self, input: &Input<'_>, _: &AnalyzeCtx<'_>, out: &mut Vec<Candidate>) {
        let mut matches = self.regex.captures_iter(input.text).peekable();
        if matches.peek().is_none() {
            return;
        }
        // Never let a shorter / shifted match trim an existing candidate. The
        // access guard operates before confidence, conflict and S1 selection.
        let mut spans: Vec<_> = out
            .iter()
            .filter(|c| c.polarity == Polarity::Mask)
            .map(|c| (c.start, c.end))
            .collect();
        spans.sort_unstable();
        let mut index = 0;
        let mut prior_end = 0;
        for capture in matches {
            let Some(m) = capture.name("mask") else {
                continue;
            };
            if m.is_empty() {
                continue;
            }
            while index < spans.len() && spans[index].0 < m.start() {
                prior_end = prior_end.max(spans[index].1);
                index += 1;
            }
            if prior_end > m.start()
                || spans[index..]
                    .iter()
                    .take_while(|x| x.0 < m.end())
                    .any(|x| x.1 > m.end())
            {
                continue;
            }
            let candidate = Candidate::new(
                m.start(),
                m.end(),
                &self.kind,
                kinds::category(&self.kind),
                &self.id,
                0.999,
            );
            out.push(if self.kind == "SECRET" {
                candidate.hard()
            } else {
                candidate
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const SAMPLE: &str = r#"id="community-lab"
version="1.0.0"
license="Apache-2.0"
api_version=1
description="Synthetic"
[[detector]]
id="build"
kind="SECRET"
pattern='seal=(?P<mask>[A-Z]{6})'
"#;
    #[test]
    fn restrict_the_catalog_to_bounded_mask_only_definitions() {
        assert!(DetectorPack::parse(SAMPLE).is_ok());
        for (a, b) in [
            ("api_version=1", "api_version=7"),
            ("community-lab", "lang-ru"),
            ("{6}", "*"),
            ("{6}", "{5000}"),
            ("SECRET", "KEEP"),
            ("mask", "optional"),
            ("(?P<mask>[A-Z]{6})", "(?P<mask>[A-Z]{6})?"),
            ("id=\"build\"", "keep=true"),
        ] {
            assert!(DetectorPack::parse(&SAMPLE.replace(a, b)).is_err(), "{b}");
        }
        assert!(DetectorPack::parse(&format!("{SAMPLE}keep=true\n")).is_err());
        let (_, repeat) = SAMPLE.split_once("[[detector]]").unwrap();
        assert!(DetectorPack::parse(&format!("{SAMPLE}[[detector]]{repeat}")).is_err());
    }
    #[test]
    fn detector_corpus_checks_positions_author_and_unmodified_controls() {
        use crate::corpus::{parse_jsonl, run_detector};
        use std::sync::Arc;

        let pack = DetectorPack::parse(SAMPLE).unwrap();
        let engine = kaponir_core::Engine::builder([7; 32])
            .pack(Arc::new(pack))
            .build()
            .unwrap();
        let mixed = parse_jsonl(r#"{"text":"📦 seal=ABCDEF public=ABCDEF seal=ABCDEF","mask":["ABCDEF"],"keep":["public=ABCDEF"]}"#).unwrap();
        let report = run_detector(&engine, "community-lab", &mixed);
        assert!(report.passed(), "{:?}", report.failures);
        assert_eq!(report.recall(), 1.0);
        assert!(!run_detector(&engine, "community-other", &mixed).passed());

        // A preserved prefix alone cannot prove that the whole control survived.
        let control = parse_jsonl(r#"{"text":"seal=ABCDEF","keep":["seal="]}"#).unwrap();
        let report = run_detector(&engine, "community-lab", &control);
        assert!(!report.passed());
        assert_eq!(report.keep_rate(), 0.0);

        for row in [
            r#"{"text":"seal=ABCDEF other=ABCDEF","mask":["ABCDEF"]}"#,
            r#"{"text":"seal=ABCDEF seal=GHIJKL","mask":["ABCDEF"]}"#,
            r#"{"text":"seal=ABCDEF","mask":["ABC"]}"#,
            r#"{"text":"seal=ABCDEF","mask":["ABCDEF"],"keep":["ABCDEF"]}"#,
            r#"{"text":"public=ABCDEF","mask":["missing"]}"#,
        ] {
            let cases = parse_jsonl(row).unwrap();
            assert!(
                !run_detector(&engine, "community-lab", &cases).passed(),
                "{row}"
            );
        }
    }

    #[test]
    fn never_clip_an_existing_credential() {
        let pack = DetectorPack::parse(SAMPLE).unwrap();
        let mut out = vec![
            Candidate::new(
                5,
                14,
                "SECRET",
                kaponir_core::Category::Credential,
                "builtin",
                0.99,
            )
            .hard(),
        ];
        pack.patterns[0].analyze(
            &Input::text("seal=ABCDEFGHI"),
            &AnalyzeCtx::new(&pack.lexicon),
            &mut out,
        );
        assert_eq!(out.len(), 1);
    }
}
