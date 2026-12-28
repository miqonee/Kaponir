use std::sync::Arc;

use crate::lexicon::Lexicon;
use crate::pack::Pack;
use crate::types::{Candidate, Input};

/// Общий контекст анализа: объединённый словарь пакетов и правил, сами пакеты (морфология).
pub struct AnalyzeCtx<'a> {
    pub lexicon: &'a Lexicon,
    pub codec: &'a crate::TokenCodec,
    pub packs: &'a [Arc<dyn Pack>],
}

impl<'a> AnalyzeCtx<'a> {
    pub fn new(lexicon: &'a Lexicon) -> Self {
        static CODEC: std::sync::LazyLock<crate::TokenCodec> =
            std::sync::LazyLock::new(Default::default);
        Self {
            codec: &CODEC,
            lexicon,
            packs: &[],
        }
    }
}

/// Распознаватель находит кандидатов и ничего не решает: решение принимает конвейер.
pub trait Recognizer: Send + Sync {
    fn id(&self) -> &str;
    fn analyze(&self, input: &Input<'_>, ctx: &AnalyzeCtx<'_>, out: &mut Vec<Candidate>);
}

/// A directory listing containing two distinct timestamped versions and
/// their unversioned sibling. Check a bounded neighbourhood, no generic
/// exemption for 13-digit Luhn matches or other files on the same line.
pub fn timestamped_listing(text: &str, start: usize, end: usize) -> bool {
    let Some(digits) = text.get(start..end) else {
        return false;
    };
    if digits.len() != 13
        || !text[..start].ends_with('-')
        || !digits.bytes().all(|b| b.is_ascii_digit())
        || !digits
            .parse::<u64>()
            .is_ok_and(|ms| (1_000_000_000_000..4_102_444_800_000).contains(&ms))
    {
        return false;
    }
    use crate::engine::{ceil_boundary, floor_boundary};
    let left = ceil_boundary(text, start.saturating_sub(384));
    let right = floor_boundary(text, (end + 384).min(text.len()));
    let prefix = &text[left..start];
    let suffix = &text[end..right];
    let mut before = prefix.rsplit('\n');
    let mut after = suffix.split('\n');
    let Some(base) = before.next().and_then(|s| s.strip_suffix('-')) else {
        return false;
    };
    let Some(ext) = after.next().map(|v| v.trim_end_matches('\r')) else {
        return false;
    };
    if !(4..=80).contains(&base.len())
        || !base
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
        || !ext.starts_with('.')
        || !(2..=9).contains(&ext.len())
        || !ext[1..].bytes().all(|c| c.is_ascii_alphanumeric())
    {
        return false;
    }
    // Inspect at most two siblings on either side, stopping at the first
    // unrelated file or line. A repeated identical entry is insufficient.
    let mut plain = false;
    let mut version = false;
    let mut visit = |line: &str| {
        let Some(core) = line
            .trim_end_matches('\r')
            .strip_prefix(base)
            .and_then(|s| s.strip_suffix(ext))
        else {
            return false;
        };
        if core.is_empty() {
            plain = true;
            return true;
        }
        let Some(other) = core.strip_prefix('-') else {
            return false;
        };
        if other.len() != 13
            || !other.bytes().all(|b| b.is_ascii_digit())
            || !other
                .parse::<u64>()
                .is_ok_and(|x| (1_000_000_000_000..4_102_444_800_000).contains(&x))
        {
            return false;
        }
        version |= other != digits;
        true
    };
    for l in before.take(2) {
        if !visit(l) {
            break;
        }
    }
    for l in after.take(2) {
        if !visit(l) {
            break;
        }
    }
    plain && version
}
