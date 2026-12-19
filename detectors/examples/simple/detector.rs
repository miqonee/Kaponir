use kaponir_core::{AnalyzeCtx, Candidate, Input, Recognizer, kinds};
use regex::Regex;
use std::sync::LazyLock;

static LOT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bLOT-[0-9]{5}\b").expect("valid lot pattern"));

pub struct Detector;

impl Recognizer for Detector {
    fn id(&self) -> &str {
        "example-lot"
    }

    fn analyze(&self, input: &Input<'_>, _: &AnalyzeCtx<'_>, out: &mut Vec<Candidate>) {
        for hit in LOT.find_iter(input.text) {
            out.push(Candidate::new(
                hit.start(),
                hit.end(),
                "CUSTOM",
                kinds::category("CUSTOM"),
                self.id(),
                0.95,
            ));
        }
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
