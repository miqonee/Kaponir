//! A checksum can hold by chance in logs. Only reject a complete measurement
//! with its own syntax. Never use this to exempt a whole line or nearby fields.
use kaponir_core::engine::{ceil_boundary, floor_boundary};
use regex::Regex;

pub(super) struct Measurements {
    timestamp: Regex,
    metric: Regex,
    epoch: Regex,
    capacity: Regex,
}

impl Default for Measurements {
    fn default() -> Self {
        Self {
            timestamp: Regex::new(concat!(
                r"\b[12][0-9]{3}-(?:0[1-9]|1[0-2])-(?:0[1-9]|[12][0-9]|3[01])",
                r"[T ](?:[01][0-9]|2[0-3]):[0-5][0-9]:[0-5][0-9]\.\z"
            )).expect("date and time"),
            metric: Regex::new(concat!(
                r#"(?i-u)(?:"[a-z0-9_]+_(?:mibps|mbps|iops|seconds|bytes_per_second)"[ \t]*:|"#,
                r"\bmin/max[ \t]+)[ \t]*-?[0-9]+\.\z"
            )).expect("metric value"),
            epoch: Regex::new(
                r#"(?:^|[,{])[ \t]*"(?:created|updated|started|finished|timestamp|created_at|updated_at)"[ \t]*:[ \t]*\z"#
            ).expect("Unix time field"),
            capacity: Regex::new(r"(?i)\bnode[ \t]+\S+[ \t]+has[ \t]+\z")
                .expect("storage scheduler message"),
        }
    }
}

// Keep the work per checksum hit bounded even on long, minified inputs.
fn window(text: &str, start: usize, end: usize) -> (&str, &str) {
    let left = ceil_boundary(text, start.saturating_sub(128));
    let right = floor_boundary(text, (end + 64).min(text.len()));
    (&text[left..start], &text[end..right])
}

impl Measurements {
    pub(super) fn fractional_time(&self, text: &str, start: usize, end: usize) -> bool {
        let (before, after) = window(text, start, end);
        before.ends_with('.')
            && self.timestamp.is_match(before)
            && after
                .chars()
                .next()
                .is_none_or(|c| c.is_whitespace() || "+-Z".contains(c))
    }

    pub(super) fn capacity(&self, text: &str, start: usize, end: usize) -> bool {
        let (before, after) = window(text, start, end);
        self.capacity.is_match(before)
            && after
                .trim_start_matches([' ', '\t'])
                .starts_with("available,")
    }

    /// An unquoted whole number of seconds in an explicitly named JSON
    /// time field. Quoted identifiers, unrelated keys and 12-digit INNs
    /// remain eligible for the regional checks.
    pub(super) fn epoch_seconds(&self, text: &str, start: usize, end: usize) -> bool {
        let (before, after) = window(text, start, end);
        end - start == 10
            && self.epoch.is_match(before)
            && after.trim_start().starts_with([',', '}'])
            && text[start..end]
                .parse::<u64>()
                .is_ok_and(|s| (1_000_000_000..4_102_444_800).contains(&s))
    }

    pub(super) fn metric_or_time(&self, text: &str, start: usize, end: usize) -> bool {
        let (before, after) = window(text, start, end);
        if before.ends_with('.') {
            return self.metric.is_match(before)
                && after
                    .chars()
                    .next()
                    .is_none_or(|c| c.is_whitespace() || ",}".contains(c));
        }
        // Plain, unquoted Unix milliseconds in a JSON time field, 2000..2100.
        end - start == 13
            && self.epoch.is_match(before)
            && after.trim_start().starts_with([',', '}'])
            && text[start..end]
                .parse::<u64>()
                .is_ok_and(|ms| (946_684_800_000..4_102_444_800_000).contains(&ms))
    }
}

#[cfg(test)]
mod tests {
    use crate::{AnalyzeCtx, Input, Lexicon, Recognizer, RuRecognizer};

    #[test]
    fn distinguish_measurements_from_neighboring_identifiers() {
        let text = concat!(
            "🧭 2026-02-03 14:05:12.044525225 +0300 БИК 044525225\n",
            r#"{"created":1027700132195,"write_mibps":1.1027700132195,"ogrn":1027700132195}"#,
            "\nmin/max 10.1027700132195 22.5\n",
            "node test-zone-3 has 7707083893 available, ИНН 7707083893\n",
            r#"{"created":"1027700132195","id":1027700132195,"INN":7707083893}"#,
            "\nОГРН: 1.1027700132195\nБИК: 12:00:00.044525225\n"
        );
        let mut out = Vec::new();
        RuRecognizer::new().analyze(
            &Input::text(text),
            &AnalyzeCtx::new(&Lexicon::default()),
            &mut out,
        );
        assert_eq!(
            out.iter().map(|c| c.kind.as_str()).collect::<Vec<_>>(),
            ["BIK", "OGRN", "INN", "OGRN", "OGRN", "INN", "OGRN", "BIK"]
        );
    }
}
