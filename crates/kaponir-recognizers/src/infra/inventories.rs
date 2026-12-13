//! Validate resource names in storage inventories. A copied log can
//! contain already hidden tenant prefixes. Do not infer their values.
use super::{ID, emit};
use kaponir_core::{Candidate, Category};
use regex::Regex;
use std::sync::LazyLock;

pub(super) fn analyze(text: &str, out: &mut Vec<Candidate>) {
    static ENTRY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
        r"(?m)^[ \t]*(?:(20[0-9]{2}-[01][0-9]-[0-3][0-9]T[0-2][0-9]:[0-5][0-9]:[0-5][0-9](?:\.[0-9]+)?Z)[ \t]+)?",
        r"(?:(?:\[(?:KNOWN|ORG|PROJ|BUCKET|SVC|TENANT|REDACTED)\]|ANON_(?:ORG|PROJ|BUCKET|SVC|TENANT)_[0-9]+)[ \t]*-)?",
        r"([a-z][a-z0-9]*(?:-[a-z0-9]+)+)(?:[ \t]+([0-9]{1,19}))?[ \t]*\r?$"
    )).expect("storage listings")
    });
    let dated = text.contains("Z ") || text.contains("Z\t");
    let environment_list = text.contains('\n')
        && [
            "-prod", "-stage", "-staging", "-uat", "-dev", "-qa", "-preprod",
        ]
        .iter()
        .any(|suffix| text.contains(suffix));
    if !(dated || environment_list) || !text.contains('-') {
        return;
    }
    let mut batch = Vec::<(usize, usize)>::new();
    let flush = |batch: &mut Vec<(usize, usize)>, out: &mut Vec<Candidate>| {
        if batch.len() >= 3
            && batch
                .iter()
                .any(|&(a, b)| text[a..b] != text[batch[0].0..batch[0].1])
        {
            for &(a, b) in batch.iter() {
                out.push(
                    Candidate::new(a, b, "SVC", Category::Infra, ID, 0.93)
                        .with_evidence("environment-list", 0.0),
                );
            }
        }
        batch.clear();
    };
    let mut previous = 0;
    for row in ENTRY.captures_iter(text) {
        let line = row.get(0).unwrap();
        let name = row.get(2).unwrap();
        let value = name.as_str();
        let example = value
            .split('-')
            .any(|p| matches!(p, "public" | "example" | "sample" | "demo"));
        if value.len() > 63 || example {
            continue;
        }
        if line.start() != previous || batch.len() >= 128 {
            flush(&mut batch, out);
        }
        if row.get(1).is_some() && row.get(3).is_some() {
            emit(out, name, "BUCKET", "dated-storage-inventory");
        } else if row.get(1).is_none()
            && row.get(3).is_none()
            && value.rsplit_once('-').is_some_and(|(p, e)| {
                p.len() >= 4
                    && matches!(
                        e,
                        "prod"
                            | "production"
                            | "stage"
                            | "staging"
                            | "uat"
                            | "qa"
                            | "dev"
                            | "preprod"
                    )
            })
        {
            batch.push((name.start(), name.end()));
            previous = line.end() + 1;
        }
    }
    flush(&mut batch, out);
}
