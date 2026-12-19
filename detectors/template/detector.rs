use kaponir_core::{AnalyzeCtx, Candidate, Input, Recognizer, kinds};
use regex::Regex;
use std::sync::LazyLock;

// Replace this synthetic format and update the corresponding cases in tests.rs.
static PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bDEMO-[A-Z]{2}[0-9]{2}\b").expect("valid demo pattern"));

pub struct Detector;

impl Recognizer for Detector {
    fn id(&self) -> &str {
        "community-example"
    }

    fn analyze(&self, input: &Input<'_>, _: &AnalyzeCtx<'_>, out: &mut Vec<Candidate>) {
        const KIND: &str = "CUSTOM";
        for value in PATTERN.find_iter(input.text) {
            out.push(Candidate::new(
                value.start(),
                value.end(),
                KIND,
                kinds::category(KIND),
                self.id(),
                0.95,
            ));
        }
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
