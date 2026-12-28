//! Byte ranges shared by the online matcher and the two post-analysis workers.
//! A mask verdict belongs only to its original coordinates.
use crate::{Category, TokenCodec, kinds};
use regex::Regex;
use std::{
    collections::{BTreeMap, HashMap},
    ops::Range,
    sync::LazyLock,
};

static MAIL: LazyLock<Regex> = LazyLock::new(|| {
    let label = r"[\p{L}\p{N}](?:[\p{L}\p{N}\-]{0,61}[\p{L}\p{N}])?";
    Regex::new(&format!(
        r"[\p{{L}}\p{{M}}\p{{N}}._%+\-]+@({label}(?:\.{label})+)"
    ))
    .unwrap()
});
static MESSAGE_ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\b(?:message[-_]id|in-reply-to|references)\b["']?\s*[:=]?\s*["'<\x60]*$"#)
        .unwrap()
});

#[derive(Clone, Debug)]
pub struct Address {
    pub start: usize,
    pub domain: usize,
    pub end: usize,
}

impl Address {
    pub fn keys(&self, text: &str) -> (String, String) {
        let domain = format!("@{}", text[self.domain..self.end].to_lowercase());
        (
            format!("{}{domain}", &text[self.start..self.domain - 1]),
            domain,
        )
    }

    /// Split only where an input token must be preserved. DNS tokens keep
    /// the partially protected result usable in address-shaped text.
    pub fn targets(&self, text: &str, codec: &TokenCodec) -> Vec<(Range<usize>, &'static str)> {
        let mut parts = Vec::new();
        let mut start = self.start;
        for token in codec.find_iter(&text[self.start..self.end]) {
            let at = self.start + token.start;
            if start < at {
                parts.push(start..at);
            }
            start = self.start + token.end;
        }
        if start == self.start {
            return vec![(start..self.end, "EMAIL")];
        }
        if start < self.end {
            parts.push(start..self.end);
        }
        let mut result = Vec::new();
        for part in parts {
            let end = part.end.min(self.domain - 1);
            if part.start < end {
                result.push((part.start..end, "EMAIL"));
            }
            let start = part.start.max(self.domain);
            if start < part.end {
                result.push((start..part.end, "DOM"));
            }
        }
        result
    }
}

pub fn addresses(text: &str) -> impl Iterator<Item = Address> + '_ {
    let input = if text.contains('@') && text.contains('.') {
        text
    } else {
        ""
    };
    MAIL.captures_iter(input).filter_map(move |m| {
        let (start, domain, end) = (m.get(0)?.start(), m.get(1)?.start(), m.get(0)?.end());
        let local = &text[start..domain - 1];
        let before = &text[..start];
        let after = &text[end..];
        let prefix = &before[before.ceil_char_boundary(before.len().saturating_sub(96))..];
        if local.starts_with('.')
            || local.ends_with('.')
            || local.contains("..")
            || local.eq_ignore_ascii_case("git") && after.starts_with([':', '/'])
            || before.ends_with(['/', '@', '\\'])
            || before.ends_with(':') && !prefix.to_ascii_lowercase().ends_with("mailto:")
            || prefix.split_whitespace().next_back().is_some_and(|s| {
                s.split_once("://")
                    .is_some_and(|(_, rest)| !rest.contains(['/', '?', '#']))
            })
            || after.starts_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '@'))
            || after.strip_prefix('.').is_some_and(|s| {
                s.starts_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
            })
            || MESSAGE_ID.is_match(prefix)
        {
            return None;
        }
        Some(Address { start, domain, end })
    })
}

/// The domain is case-insensitive. No suffix matching or local-part folding.
pub fn selector(value: &str) -> Option<String> {
    let (user, domain) = value.split_once('@')?;
    if domain.len() > 253
        || user.len() > 64
        || domain
            .rsplit('.')
            .next()?
            .chars()
            .all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let check = if user.is_empty() {
        format!("x{value}")
    } else {
        value.to_owned()
    };
    let m = addresses(&check).next()?;
    (m.start == 0 && m.end == check.len()).then(|| format!("{user}@{}", domain.to_lowercase()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Original,
    Tokenized,
    Email(Range<usize>),
}

/// Construct once per complete field. Never search for the first copy of a
/// value when the caller supplied a specific occurrence.
pub struct Field<'a> {
    text: &'a str,
    tokens: Vec<Range<usize>>,
    mail: Vec<Address>,
}
impl<'a> Field<'a> {
    pub fn new(text: &'a str, codec: &TokenCodec) -> Self {
        Self {
            text,
            tokens: codec.find_iter(text).map(|t| t.start..t.end).collect(),
            mail: addresses(text).collect(),
        }
    }
    fn overlaps(&self, start: usize, end: usize) -> bool {
        self.tokens
            .get(self.tokens.partition_point(|t| t.end <= start))
            .is_some_and(|t| t.start < end)
    }
    pub fn target(&self, start: usize, end: usize, kind: &str) -> Target {
        if start >= end
            || self.text.get(start..end).is_none()
            || kinds::category(kind) == Category::Credential
        {
            return Target::Original;
        }
        let value = &self.text[start..end];
        if self.overlaps(start, end)
            && (kind == "PATH"
                || kind == "EMAIL"
                || value.contains(['/', '\\', '@'])
                || self
                    .tokens
                    .get(self.tokens.partition_point(|t| t.end <= start))
                    .is_some_and(|t| t.start <= start && end <= t.end))
        {
            return Target::Tokenized;
        }
        if let Some(m) = self.mail.get(self.mail.partition_point(|m| m.end <= start)) {
            let inner = m.start <= start && end <= m.end;
            let wrapped = start + 1 == m.start
                && m.end + 1 == end
                && value.starts_with('<')
                && value.ends_with('>');
            if inner || wrapped {
                if self.overlaps(m.start, m.end) {
                    // Independent evidence for an unmasked component still matters.
                    return Target::Original;
                }
                return Target::Email(m.start..m.end);
            }
        }
        Target::Original
    }
}

#[derive(Debug, Clone)]
pub struct Observation {
    pub event: usize,
    pub start: usize,
    pub end: usize,
    pub kind: String,
    pub confirmed: bool,
}

/// Input was already validated by the host. Event numbers start at one.
/// A component can nominate an address for review but cannot authorize a mask.
pub fn normalize(
    events: &[(String, String)],
    hits: impl IntoIterator<Item = Observation>,
    codec: &TokenCodec,
) -> Vec<Observation> {
    let mut fields = HashMap::new();
    let mut result = BTreeMap::new();
    for mut hit in hits {
        let Some((_, text)) = events.get(hit.event.wrapping_sub(1)) else {
            continue;
        };
        let index = fields
            .entry(hit.event)
            .or_insert_with(|| Field::new(text, codec));
        match index.target(hit.start, hit.end, &hit.kind) {
            Target::Tokenized => continue,
            Target::Email(span) => {
                hit.confirmed &=
                    span.start == hit.start && span.end == hit.end && hit.kind == "EMAIL";
                hit.start = span.start;
                hit.end = span.end;
                hit.kind = "EMAIL".into();
            }
            Target::Original => {}
        }
        let priority = |h: &Observation| {
            (
                kinds::category(&h.kind) == Category::Credential,
                h.confirmed,
            )
        };
        let entry = result
            .entry((hit.event, hit.start, hit.end))
            .or_insert_with(|| hit.clone());
        if priority(&hit) > priority(entry) {
            *entry = hit;
        }
    }
    result.into_values().collect()
}

/// Only a literal parent folder, never a traversal or the filesystem root.
pub fn parent(path: &str) -> Option<&str> {
    let (dir, name) = path.rsplit_once(['/', '\\'])?;
    if dir.is_empty()
        || name.is_empty()
        || dir.ends_with(':')
        || path.contains("://")
        || path.contains('/') && path.contains('\\')
        || path.chars().any(char::is_control)
        || !crate::rules::unambiguous_path(path, if path.contains('/') { '/' } else { '\\' })
    {
        return None;
    }
    Some(&path[..dir.len() + 1])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn address_boundaries() {
        let s = "To: <юзер+tag@почта.рф>,alerts@Example.net. git@repo.org:p ssh://user:pass@remote.io\nMessage-ID: <xyz@mail.example.org>\nmailto:aa@example.com";
        let names = addresses(s).map(|m| &s[m.start..m.end]).collect::<Vec<_>>();
        assert_eq!(
            names,
            ["юзер+tag@почта.рф", "alerts@Example.net", "aa@example.com"]
        );
        assert_eq!(selector("@Example.NET").as_deref(), Some("@example.net"));
        for v in [
            "example.net",
            "@x",
            "a@b.c@d.org",
            "@x.org/",
            " @x.org",
            "*@example.net",
            "@foo..net",
        ] {
            assert!(selector(v).is_none(), "{v}");
        }
    }
    #[test]
    fn distinct_occurrences_and_proofs() {
        let s =
            "monitor@example.net monitor ANON_EMAIL_2 /home/ANON_USER_38/IdeaProjects/untitled4";
        let events = vec![("user".into(), s.into())];
        let codec = TokenCodec::default();
        let hit = |a, b, k: &str| Observation {
            event: 1,
            start: a,
            end: b,
            kind: k.into(),
            confirmed: true,
        };
        let parts = [
            hit(0, 7, "USER"),
            hit(8, 19, "ORG"),
            hit(20, 27, "USER"),
            hit(28, 40, "EMAIL"),
            hit(41, s.len(), "PATH"),
        ];
        let out = normalize(&events, parts.clone(), &codec);
        assert_eq!(out.len(), 2);
        assert_eq!(
            (
                out[0].kind.as_str(),
                out[0].start,
                out[0].end,
                out[0].confirmed
            ),
            ("EMAIL", 0, 19, false)
        );
        assert_eq!(out[1].kind, "USER");
        let out = normalize(
            &events,
            parts.into_iter().chain([hit(0, 19, "EMAIL")]),
            &codec,
        );
        assert!(out[0].confirmed);
        let text = "ANON_PROJ_242@example.net";
        let m = addresses(text).next().unwrap();
        assert_eq!(m.targets(text, &codec), [(14..25, "DOM")]);
        assert_eq!(
            Field::new(text, &codec).target(0, text.len(), "EMAIL"),
            Target::Tokenized
        );
        assert_eq!(
            Field::new(text, &codec).target(0, text.len(), "SECRET"),
            Target::Original
        );
    }
}
