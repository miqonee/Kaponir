use kaponir_core::{AnalyzeCtx, Candidate, Input, Recognizer, kinds};
use regex::Regex;
use std::sync::LazyLock;

// A field starts at the beginning of a line or after a space or tab.
// The key and delimiter are evidence. Only the value is private.
static TICKET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)(?:^|[ \t])ticket[ \t]{0,4}=[ \t]{0,4}(REQ-[0-9]{4})\b")
        .expect("valid ticket pattern")
});

pub struct Detector;

impl Recognizer for Detector {
    fn id(&self) -> &str {
        "example-ticket"
    }

    fn analyze(&self, input: &Input<'_>, _: &AnalyzeCtx<'_>, out: &mut Vec<Candidate>) {
        for capture in TICKET.captures_iter(input.text) {
            let value = capture.get(1).expect("required ticket value");
            out.push(Candidate::new(
                value.start(),
                value.end(),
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
