//! Assertions shared by the examples, template and community integration tests.
use kaponir_core::{
    AnalyzeCtx, Candidate, Engine, Escape, Format, Input, Lexicon, MaskOptions, MemoryVault,
    Principal, Recognizer, kinds,
};

/// Mark every expected private span with [[...]]. All other bytes must survive.
pub fn check(detector: impl Recognizer + 'static, format: Format, kind: &str, case: &str) {
    let mut text = String::new();
    let mut expected = Vec::new();
    let mut rest = case;
    while let Some((prefix, tail)) = rest.split_once("[[") {
        let (value, suffix) = tail.split_once("]]").expect("missing closing ]]");
        assert!(!prefix.contains("]]") && !value.is_empty() && !value.contains("[["));
        text.push_str(prefix);
        let start = text.len();
        text.push_str(value);
        expected.push(start..text.len());
        rest = suffix;
    }
    assert!(!rest.contains("]]"));
    text.push_str(rest);
    let input = Input {
        text: &text,
        format,
    };

    // Inspect the raw output before the engine filters invalid UTF-8 offsets.
    let id = detector.id().to_owned();
    let mut hits = Vec::new();
    let lexicon = Lexicon::default();
    let ctx = AnalyzeCtx::new(&lexicon);
    detector.analyze(&input, &ctx, &mut hits);
    hits.sort_by_key(|hit| hit.start);
    assert_eq!(hits.len(), expected.len(), "{id}: {case}");
    for (hit, span) in hits.iter().zip(&expected) {
        assert_eq!(&(hit.start..hit.end), span, "{id}: {case}");
        assert_eq!(hit.recognizer, id);
        assert_eq!(hit.kind, kind);
        assert_eq!(hit.category, kinds::category(kind));
    }

    // The real pipeline shares out. Seed it with one complete character in
    // the first unmarked gap, without changing the input (e.g. a TSV header).
    let mut start = 0;
    for span in &expected {
        if span.start > start {
            break;
        }
        start = span.end;
    }
    if let Some(ch) = text[start..].chars().next() {
        let prior = Candidate::new(
            start,
            start + ch.len_utf8(),
            "SECRET",
            kinds::category("SECRET"),
            "previous",
            0.99,
        )
        .hard();
        let mut shared = vec![prior.clone()];
        detector.analyze(&input, &ctx, &mut shared);
        assert_eq!(shared.len(), hits.len() + 1, "{id}: {case}");
        // directory_domain is the only field skipped by serde.
        assert_eq!(shared[0].directory_domain, prior.directory_domain);
        assert_eq!(
            serde_json::to_value(&shared[0]).unwrap(),
            serde_json::to_value(&prior).unwrap(),
            "{id} changed an earlier candidate: {case}"
        );
    }

    // No built-in recognizer can accidentally make this example pass.
    let engine = Engine::builder([7; 32])
        .recognizer(Box::new(detector))
        .build()
        .unwrap();
    let mut vault = MemoryVault::new();
    let opts = MaskOptions {
        owner: "demo".into(),
        journal: false,
        ..Default::default()
    };
    let masked = engine.mask(&input, &opts, &mut vault).unwrap();
    assert_eq!(masked.replacements.len(), expected.len(), "{id}: {case}");
    let mut wanted = String::new();
    let mut pos = 0;
    for (r, span) in masked.replacements.iter().zip(expected) {
        assert_eq!(r.recognizer, id);
        assert_eq!(r.start..r.end, span);
        assert_eq!(r.original, text[span.clone()]);
        assert!(!r.token.is_empty() && r.token != r.original);
        wanted.push_str(&text[pos..span.start]);
        wanted.push_str(&r.token);
        pos = span.end;
    }
    wanted.push_str(&text[pos..]);
    assert_eq!(masked.text, wanted);
    let restored = engine
        .restore(
            &masked.text,
            &Principal::local("demo"),
            &vault,
            Escape::None,
        )
        .unwrap();
    assert_eq!(restored.text, text);
}
