//! Neighbouring PDFs with one common reference number and distinct titles.
//! Only consider whole filenames in a list. Never infer a person's identity
//! or a specific tax document type from the number of digits alone.
use super::ID;
use kaponir_core::{Candidate, Category};
use regex::Regex;
use std::sync::LazyLock;

pub(super) fn analyze(text: &str, out: &mut Vec<Candidate>) {
    static ROW: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?m)^[ \t]*(([А-ЯЁ]{2,6}) ([а-яё]{3,30}(?: [а-яё]{2,30}){0,3}) ",
            r"([0-9]{11})\.pdf)[ \t]*\r?$"
        ))
        .expect("reference in a PDF list")
    });
    if !text.contains(".pdf") || !text.contains('\n') {
        return;
    }
    let mut previous = None;
    let mut last = None;
    for row in ROW.captures_iter(text) {
        let full = row.get(0).unwrap();
        let name = row.get(1).unwrap();
        let prefix = row.get(2).unwrap().as_str();
        let title = row.get(3).unwrap().as_str();
        let number = row.get(4).unwrap().as_str();
        if let Some((end, first, p, t, n)) = previous
            && full.start() == end + 1
            && n == number
            && p == prefix
            && title != t
            && number.bytes().any(|b| b != number.as_bytes()[0])
        {
            for mark in [first, name] {
                if last != Some(mark.start()) {
                    out.push(
                        Candidate::new(mark.start(), mark.end(), "PATH", Category::Infra, ID, 0.96)
                            .with_evidence("paired-reference-documents", 0.0),
                    );
                    last = Some(mark.start());
                }
            }
        }
        previous = Some((full.end(), name, prefix, title, number));
    }
}
