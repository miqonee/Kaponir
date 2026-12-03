//! Evidence for excluding a *model suggestion* from the queue. Never used by the masker.
//! Positions refer to complete, original input fields, not a model's quote or chunk.
use regex::Regex;
use std::sync::LazyLock;

const NUM: &str = r"(?:[0-9]{1,3}(?:[\x20\x{00a0}\x{202f}][0-9]{3})+|[0-9]+)(?:[.,][0-9]+)?";
static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(NUM).unwrap());
static RATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?ix)^\s*(?:(?:result|throughput|bandwidth|скорость|пропускная\s+способность)(?:[\x20\t]+<[^<>\r\n:=]{{1,80}}>)?[\x20\t:=]+)?(?P<rate>(?P<series>{NUM}(?:\s*/\s*{NUM})*)\s*(?:[kmgt]i?b/s|[кмгт]и?б/с))(?:\s*$|\s+[a-z_][\w.-]*[=:])"
    )).unwrap()
});
static FIELDS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?ix)^\s*(?:",
        r"(?:sha[-‐‑]?256\s+checksum|checksum\s+sha[-‐‑]?256|artifact\s+sha[-‐‑]?256|контрольная\s+сумма\s+sha[-‐‑]?256)\s*[:=：]\s*(?P<checksum>[a-f0-9]{64})",
        r"|(?:container\s+)?image\s+digest\s*[:=：]?\s*(?P<image>sha256:(?P<digest>[a-f0-9]{64}))",
        r"|(?:git\s+(?:commit|revision|sha)|commit)(?:\s*[:=：]\s*|\s+)(?P<git>[a-f0-9]{40}|[a-f0-9]{64}|[a-f0-9]{7,12})",
        r"|(?:pid|process\s+id|pid\s+процесса)\s*[:=：]\s*(?P<pid>[1-9][0-9]{0,6})",
        r"|pod-template-hash\s*[:=：]\s*(?P<template>(?-i:[0-9bcdfghjklmnpqrstvwxz]{8,10}))",
        r"|pod[\s._-]+uid\s*[:=：]\s*(?P<uid>[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12})",
        r"|(?P<podref>pod/(?P<name>(?-i:[a-z0-9](?:[a-z0-9-]*[a-z0-9])?-(?P<replica>[0-9bcdfghjklmnpqrstvwxz]{8,10})-(?P<suffix>[bcdfghjklmnpqrstvwxz2456789]{5}))))\s+condition\s+met",
        r")(?:\s*$|\s+[a-z_][\w.-]*[=:])"
    )).unwrap()
});

/// A candidate can be an entire rate, a number in the list, or an exact generated
/// identifier. Never suppress a substring (in particular, an internal Deployment name).
fn evidenced_at(field: &str, start: usize, value: &str) -> bool {
    let selected = |m: regex::Match<'_>| m.start() == start && m.as_str() == value;
    if let Some(c) = FIELDS.captures(field) {
        return c.iter().skip(1).flatten().any(selected);
    }
    let Some(c) = RATE.captures(field) else {
        return false;
    };
    let series = c.name("series").unwrap();
    selected(c.name("rate").unwrap())
        || selected(series)
        || NUMBER
            .find_iter(series.as_str())
            .any(|m| series.start() + m.start() == start && m.as_str() == value)
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct QuoteState {
    quote: Option<char>,
    escaped: bool,
}

impl QuoteState {
    fn advance(&mut self, ch: char) {
        if self.escaped {
            self.escaped = false;
        } else if ch == '\\' {
            self.escaped = true;
        } else if let Some(delimiter) = self.quote {
            if ch == delimiter {
                self.quote = None;
            }
        } else if matches!(ch, '\'' | '"' | '`') {
            self.quote = Some(ch);
        }
    }
}

/// Index changes in quote state at physical line boundaries once per capture.
/// A delimiter inside a multiline value does not establish a diagnostic field.
pub(super) struct LineQuotes(Vec<(usize, QuoteState)>);

impl LineQuotes {
    pub(super) fn new(source: &str) -> Self {
        let mut changes = Vec::new();
        let mut state = QuoteState::default();
        let mut previous = state;
        let mut chars = source.char_indices().peekable();
        while let Some((at, ch)) = chars.next() {
            if ch == '\n' || ch == '\r' && chars.peek().is_some_and(|(_, c)| *c == '\n') {
                let after = if ch == '\r' {
                    chars.next().unwrap().0 + 1
                } else {
                    at + 1
                };
                if state != previous {
                    changes.push((after, state));
                    previous = state;
                }
                state.escaped = false;
            } else {
                state.advance(ch);
            }
        }
        Self(changes)
    }

    fn at(&self, offset: usize) -> QuoteState {
        self.0[..self.0.partition_point(|(start, _)| *start <= offset)]
            .last()
            .map_or_else(QuoteState::default, |(_, state)| *state)
    }

    pub(super) fn clear_for_legacy_git(&self, source: &str, value: &str) -> bool {
        source
            .match_indices(value)
            .all(|(at, _)| self.at(at) == QuoteState::default())
    }
}

/// Pipe/semicolon delimiters only separate real fields, never characters inside
/// a quoted assignment or an escaped delimiter. The caller provides one bounded line.
fn field_at(line: &str, at: usize, mut state: QuoteState) -> Option<(&str, usize)> {
    if state.escaped {
        // A backslash-newline may continue an unquoted field onto this line.
        return None;
    }
    let mut start = 0;
    for (i, ch) in line.char_indices() {
        if i == at && state != QuoteState::default() {
            return None;
        }
        if state == QuoteState::default() && matches!(ch, '|' | ';') {
            if i >= at {
                return Some((&line[start..i], at - start));
            }
            start = i + 1;
        } else {
            state.advance(ch);
        }
    }
    if state != QuoteState::default() {
        return None;
    }
    Some((&line[start..], at - start))
}

pub(super) fn only_diagnostic(source: &str, value: &str, quotes: &LineQuotes) -> bool {
    // Cheap rejection for ordinary names and long unstructured strings.
    if value.is_empty()
        || value.len() > 512
        || !value.bytes().any(|b| b.is_ascii_digit())
            && !value.bytes().all(|b| b.is_ascii_hexdigit())
            && !((5..=10).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_lowercase()))
    {
        return false;
    }
    let mut seen = false;
    for (at, _) in source.match_indices(value) {
        // Include even embedded copies: uncertain boundaries may only add review,
        // never hide one. Limit work on long unstructured lines, without inferring a
        // field boundary at the clipped edge.
        let lo = source.ceil_char_boundary(at.saturating_sub(512));
        let hi = source.floor_char_boundary((at + value.len() + 512).min(source.len()));
        let left = &source[lo..at];
        let right = &source[at + value.len()..hi];
        let start = match left.rfind('\n') {
            Some(i) => lo + i + 1,
            None if lo == 0 => 0,
            None => return false,
        };
        let end = match right.find('\n') {
            Some(i) => at + value.len() + i,
            None if hi == source.len() => hi,
            None => return false,
        };
        let Some((field, position)) = field_at(&source[start..end], at - start, quotes.at(start))
        else {
            return false;
        };
        if !evidenced_at(field, position, value) {
            return false;
        }
        seen = true;
    }
    seen
}

#[cfg(test)]
mod tests {
    use super::LineQuotes;

    fn only_diagnostic(source: &str, value: &str) -> bool {
        super::only_diagnostic(source, value, &LineQuotes::new(source))
    }

    #[test]
    fn multiline_quotes_and_continuations_retain_candidates() {
        let bare = "PID=4242";
        assert!(only_diagnostic(bare, "4242"));
        for input in [
            "password=\"first\nPID=4242\nlast\"",
            "password='first\nPID=4242\nlast'",
            "password=\"first\\\" escaped\nPID=4242\nlast\"",
            "password=\"first\nPID=4242",
            "password=first\\\nPID=4242",
            "password=first\\\r\nPID=4242",
            "password=\"first\r\nPID=4242\r\nlast\"",
        ] {
            assert!(!only_diagnostic(input, "4242"), "{input:?}");
            assert!(
                !only_diagnostic(&format!("{bare}\n{input}"), "4242"),
                "{input:?}"
            );
        }
        assert!(only_diagnostic(
            "password=\"first\nlast\"\nPID=4242",
            "4242"
        ));
        assert!(only_diagnostic(
            "password=\"first\nlast\"; PID=4242",
            "4242"
        ));
        let distant = format!("password=\"{}\nPID=4242\nlast\"", "a".repeat(2048));
        assert!(!only_diagnostic(&distant, "4242"));
    }

    #[test]
    fn same_exact_value_with_mixed_roles_across_chunks_is_kept_in_both_orders() {
        let technical = "PID=4242";
        let private = "account access code=4242";
        let gap = "\nplaceholder without a candidate\n".repeat(256);
        assert!(only_diagnostic(technical, "4242"));
        for (first, last) in [(technical, private), (private, technical)] {
            let complete_source = format!("{first}{gap}{last}");
            assert!(!only_diagnostic(&complete_source, "4242"));
        }
    }

    #[test]
    fn legacy_git_requires_an_unquoted_record_not_a_line_inside_a_password() {
        let sha = "ab12cd34".repeat(5);
        for source in [format!("commit {sha}"), format!("`release`\ncommit {sha}")] {
            assert!(LineQuotes::new(&source).clear_for_legacy_git(&source, &sha));
        }
        let source = format!("password=\"pre\ncommit {sha}\nsuffix\"");
        assert!(!LineQuotes::new(&source).clear_for_legacy_git(&source, &sha));
    }
    #[test]
    fn suppresses_only_complete_diagnostic_spans() {
        let sha = "Aa09".repeat(16);
        let digest = format!("sha256:{sha}");
        let name = "demo-bench-0-7b7cbb5b95-f5gph";
        let rate = "7,73 / 4,55 / 1\u{202f}273,56 МиБ/с";
        let source = format!(
            "SHA‑256 CHECKSUM： {sha}; container image digest {digest}\nPID=4242 password=FixtureKey\npod/{name} condition met\npod-template-hash: 7b7cbb5b95\nRESULT <bench> {rate}"
        );
        for v in [
            &sha[..],
            &digest,
            name,
            "7b7cbb5b95",
            "f5gph",
            "4242",
            rate,
            "7,73",
            "4,55",
            "1\u{202f}273,56",
        ] {
            assert!(only_diagnostic(&source, v), "{v}");
            assert!(
                !only_diagnostic(&format!("{source}\npassword={v}"), v),
                "{v}"
            );
        }
        for v in [
            "275",
            "273,56",
            "demo-bench-0",
            "FixtureKey",
            "demo",
            "7b7cbb",
            "842",
        ] {
            assert!(!only_diagnostic(&source, v), "{v}");
        }
    }

    #[test]
    fn quotes_and_escapes_do_not_forge_a_field_boundary() {
        let diagnostic = "PID=4242";
        for line in [
            r#"password="prefix; PID=4242; suffix""#,
            r#"password='prefix| PID=4242| suffix'"#,
            r#"password="prefix\"; PID=4242; suffix""#,
            r#"password=prefix\; PID=4242; suffix"#,
            r#"password="unclosed; PID=4242; suffix"#,
        ] {
            assert!(!only_diagnostic(line, "4242"), "{line}");
            assert!(
                !only_diagnostic(&format!("{diagnostic}\n{line}"), "4242"),
                "{line}"
            );
        }
        assert!(only_diagnostic(
            r#"password="prefix; suffix"; PID=4242"#,
            "4242"
        ));
        assert!(only_diagnostic(
            r#"PID=4242; password="prefix; suffix""#,
            "4242"
        ));
    }

    #[test]
    fn refuses_unlabelled_or_incomplete_context_and_money() {
        let sha = "af".repeat(32);
        for s in [
            &sha[..],
            &format!("password hash SHA-256: {sha}"),
            &format!("sha256:{sha}"),
            &format!("SHA-256 checksum: {sha}x"),
        ] {
            assert!(!only_diagnostic(s, &sha), "{s}");
        }
        for (s, v) in [
            ("account PID=4242", "4242"),
            ("PID=4242ms", "4242"),
            ("UID=42504", "42504"),
            ("payment: 1 273,56 USD", "1 273,56"),
            ("7,73 / 4,55 / 1 273,56", "7,73"),
            ("7,73 МиБ/сутки", "7,73"),
            ("project: demo-api-7b7cbb5b95-f5gph", "7b7cbb5b95"),
            ("RESULT <bench> 7,73 МиБ/с", "7,7"),
        ] {
            assert!(!only_diagnostic(s, v), "{s}");
        }
        for (s, v) in [
            ("speed unknown; 1 273,56 МиБ/с", "1 273,56"),
            ("1\u{a0}273.56 MiB/s", "1\u{a0}273.56"),
            (
                "Pod UID: deadbeef-0000-4111-aaaa-0123456789ab",
                "deadbeef-0000-4111-aaaa-0123456789ab",
            ),
            ("git commit: abc1234", "abc1234"),
        ] {
            assert!(only_diagnostic(s, v), "{s}");
        }
    }
}
