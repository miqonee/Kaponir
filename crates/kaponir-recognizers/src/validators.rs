//! Универсальные валидаторы контрольных сумм: банковские карты (алгоритм Луна) и IBAN (mod 97).

use kaponir_core::{AnalyzeCtx, Candidate, Category, Input, Recognizer};
use regex::Regex;

use crate::word_bounded;

const ID: &str = "validators";

pub fn luhn(digits: &[u8]) -> bool {
    let mut sum = 0u32;
    for (i, &d) in digits.iter().rev().enumerate() {
        let mut v = u32::from(d);
        if i % 2 == 1 {
            v *= 2;
            if v > 9 {
                v -= 9;
            }
        }
        sum += v;
    }
    sum.is_multiple_of(10)
}

pub fn iban_valid(s: &str) -> bool {
    let compact: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    if !compact.is_ascii() || compact.len() < 15 || compact.len() > 34 {
        return false;
    }
    let rearranged = format!("{}{}", &compact[4..], &compact[..4]);
    let mut rem = 0u32;
    for c in rearranged.chars() {
        let v = match c {
            '0'..='9' => c as u32 - '0' as u32,
            'A'..='Z' => c as u32 - 'A' as u32 + 10,
            _ => return false,
        };
        rem = if v >= 10 {
            (rem * 100 + v) % 97
        } else {
            (rem * 10 + v) % 97
        };
    }
    rem == 1
}

/// Известные префиксы платёжных систем (Visa, Mastercard, МИР, Amex, UnionPay, JCB, Discover).
fn card_prefix(d: &[u8]) -> bool {
    let n = |k: usize| d[..k].iter().fold(0u32, |a, &x| a * 10 + u32::from(x));
    d[0] == 4
        || (51..=55).contains(&n(2))
        || (2221..=2720).contains(&n(4))
        || (2200..=2204).contains(&n(4))
        || n(2) == 34
        || n(2) == 37
        || n(2) == 62
        || n(2) == 35
        || n(4) == 6011
        || n(2) == 65
}

// Only discount weak checksum matches. A known issuer still takes priority,
// even when a real card happens to be embedded in an artifact filename.
fn numeric_metadata(text: &str, m: regex::Match<'_>) -> bool {
    let prefix = &text[..m.start()];
    let tail = &text[m.end()..];
    if kaponir_core::recognizer::timestamped_listing(text, m.start(), m.end()) {
        return true;
    }
    if prefix.ends_with("/session-")
        && m.len() == 19
        && m.as_str()
            .parse::<u64>()
            .is_ok_and(|n| (1_000_000_000_000_000_000..4_000_000_000_000_000_000).contains(&n))
        && tail
            .strip_prefix(".json.gz")
            .or_else(|| tail.strip_prefix(".json"))
            .is_some_and(|s| {
                s.chars()
                    .next()
                    .is_none_or(|c| c.is_whitespace() || "'\x22\x60".contains(c))
            })
    {
        return true;
    }
    if let Some((_, stamp)) = m.as_str().split_once('-')
        && stamp.len() == 12
        && stamp.starts_with("20")
        && stamp.bytes().all(|b| b.is_ascii_digit())
        && tail.starts_with('.')
        && prefix.ends_with('.')
    {
        let line = prefix.rsplit('\n').next().unwrap().trim();
        return line.split_once("Version:").is_some_and(|(_, v)| {
            let mut parts = v.trim().trim_start_matches('v').split('.');
            matches!((parts.next(),parts.next(),parts.next(),parts.next()),
                (Some(major),Some(minor),Some(""),None) if major.parse::<u32>().is_ok() && minor.parse::<u32>().is_ok())
        });
    }
    false
}

pub struct Validators {
    card: Regex,
    iban: Regex,
    iban_prefix: Regex,
}

impl Default for Validators {
    fn default() -> Self {
        Self::new()
    }
}

impl Validators {
    pub fn new() -> Self {
        Self {
            card: Regex::new(r"\d(?:[ \-]?\d){12,18}").expect("valid regex"),
            iban_prefix: Regex::new(r"(?-u)[A-Z]{2}[0-9]{2}").expect("IBAN prefix"),
            iban: Regex::new(r"\b[A-Z]{2}[0-9]{2}(?: ?[A-Z0-9]{4}){2,7}(?: ?[A-Z0-9]{1,4})?\b")
                .expect("valid regex"),
        }
    }
}

impl Recognizer for Validators {
    fn id(&self) -> &str {
        ID
    }

    fn analyze(&self, input: &Input<'_>, _ctx: &AnalyzeCtx<'_>, out: &mut Vec<Candidate>) {
        let text = input.text;
        for m in self.card.find_iter(text) {
            if !word_bounded(text, m.start(), m.end()) {
                continue;
            }
            let digits: Vec<u8> = m
                .as_str()
                .bytes()
                .filter(u8::is_ascii_digit)
                .map(|b| b - b'0')
                .collect();
            if !(13..=19).contains(&digits.len()) || !luhn(&digits) {
                continue;
            }
            if !card_prefix(&digits) && numeric_metadata(text, m) {
                continue;
            }
            let c = Candidate::new(m.start(), m.end(), "CARD", Category::Financial, ID, 0.6)
                .with_evidence("luhn", 0.5);
            out.push(if card_prefix(&digits) {
                c.hard().with_evidence("card-prefix", 1.5)
            } else {
                c
            });
        }
        if !self.iban_prefix.is_match(text) {
            return;
        }
        for m in self.iban.find_iter(text) {
            if iban_valid(m.as_str()) {
                out.push(
                    Candidate::new(m.start(), m.end(), "IBAN", Category::Financial, ID, 0.95)
                        .hard()
                        .with_evidence("mod97", 1.0),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iban_only_rotates_ascii_identifiers() {
        assert!(!iban_valid("DE１２ 3704 0044 0532 0130 00"));
        assert!(!iban_valid("АБВГ 1234 1234 1234"));
        assert!(iban_valid("DE89 3704 0044 0532 0130 00"));
    }

    #[test]
    fn checksums() {
        assert!(luhn(&[4, 5, 3, 9, 1, 4, 8, 8, 0, 3, 4, 3, 6, 4, 6, 7]));
        assert!(!luhn(&[4, 5, 3, 9, 1, 4, 8, 8, 0, 3, 4, 3, 6, 4, 6, 8]));
        assert!(iban_valid("GB82 WEST 1234 5698 7654 32"));
        assert!(!iban_valid("GB82 WEST 1234 5698 7654 33"));
    }

    #[test]
    fn finds_cards() {
        let l = kaponir_core::Lexicon::default();
        let text = "card 4539 1488 0343 6467, order 4539148803436468";
        let mut out = Vec::new();
        Validators::new().analyze(&Input::text(text), &AnalyzeCtx::new(&l), &mut out);
        assert_eq!(out.len(), 1);
        assert!(out[0].hard);
    }
}
