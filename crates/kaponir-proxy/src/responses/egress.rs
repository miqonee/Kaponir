//! Verify that already recognized values do not survive in another wire field.
//! A trusted range describes the edit actually applied to one field, not token spelling.
use super::Unsupported;
use crate::state::Cx;
use aho_corasick::AhoCorasick;
use kaponir_core::Masked;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    sync::Arc,
};

const MAX_VALUES: usize = 8192;
const MAX_BYTES: usize = 512 * 1024;
const MAX_EDITS: usize = 4096;
type Edit = (Range<usize>, Range<usize>);

#[derive(Default)]
pub(crate) struct Evidence {
    values: HashSet<String>,
    bytes: usize,
    pub(super) trust: Trust,
}

impl Evidence {
    fn add(&mut self, text: &str) -> anyhow::Result<()> {
        if text.is_empty() || self.values.contains(text) {
            return Ok(());
        }
        if self.values.len() >= MAX_VALUES || self.bytes.saturating_add(text.len()) > MAX_BYTES {
            return Err(Unsupported("Too many protected values in one Responses request").into());
        }
        self.values.insert(text.into());
        self.bytes += text.len();
        Ok(())
    }
    pub(crate) fn observe(&mut self, input: &str, mask: &Masked) -> anyhow::Result<()> {
        for r in &mask.replacements {
            self.add(&input[r.start..r.end])?;
        }
        Ok(())
    }
    pub(crate) fn observe_cached(&mut self, input: &str, edits: &Edits) -> anyhow::Result<()> {
        for (source, _) in edits.0.iter() {
            self.add(&input[source.clone()])?;
        }
        Ok(())
    }
    pub(super) fn checker(&self) -> anyhow::Result<Option<Checker<'_>>> {
        if self.values.is_empty() {
            return Ok(None);
        }
        Ok(Some(Checker {
            trust: &self.trust,
            values: AhoCorasick::new(&self.values)?,
        }))
    }
}

/// Keep offsets only in the existing exact-input cache. Validate the computed
/// placement against the actual output of the engine's replacement operation.
#[derive(Clone, Default)]
pub(crate) struct Edits(Arc<[Edit]>);
impl Edits {
    pub(crate) fn capture(masked: &Masked) -> anyhow::Result<Option<Self>> {
        if masked.replacements.len() > MAX_EDITS {
            return Ok(None);
        }
        let (mut input, mut output) = (0, 0);
        let mut edits = Vec::with_capacity(masked.replacements.len());
        for r in &masked.replacements {
            output += r
                .start
                .checked_sub(input)
                .ok_or_else(|| anyhow::anyhow!("invalid replacement order"))?;
            let span = output..output + r.token.len();
            anyhow::ensure!(
                masked.text.get(span.clone()) == Some(r.token.as_str()),
                "unexpected mask output"
            );
            input = r.end;
            output = span.end;
            edits.push((r.start..r.end, span));
        }
        Ok(Some(Self(edits.into())))
    }
    fn rebase(&self, previous: &[Range<usize>], before: &str, after: &str) -> Vec<Range<usize>> {
        let mut result: Vec<_> = self.0.iter().map(|(_, r)| r.clone()).collect();
        let mut edits = self.0.iter().peekable();
        let (mut in_end, mut out_end) = (0, 0);
        for r in previous {
            while edits.peek().is_some_and(|(a, _)| a.end <= r.start) {
                let (a, b) = edits.next().expect("peeked");
                (in_end, out_end) = (a.end, b.end);
            }
            if edits.peek().is_some_and(|(a, _)| a.start < r.end) {
                continue;
            }
            let offset = out_end + (r.start - in_end);
            let rebased = offset..offset + r.len();
            if let Some(old) = before.get(r.clone())
                && after.get(rebased.clone()) == Some(old)
            {
                result.push(rebased);
            }
        }
        result.sort_unstable_by_key(|r| r.start);
        result
    }
}

/// Use escaped paths so untrusted object keys cannot alias any other field.
#[derive(Default, Clone, Hash, PartialEq, Eq)]
pub(super) struct Path(String);
impl Path {
    pub(super) fn root(key: &str) -> Self {
        Self::default().child(key)
    }
    pub(super) fn child(&self, key: &str) -> Self {
        Self(format!(
            "{}/{}",
            self.0,
            key.replace('~', "~0").replace('/', "~1")
        ))
    }
    pub(super) fn index(&self, i: usize) -> Self {
        Self(format!("{}/{i}", self.0))
    }
}

struct Confirmed {
    fingerprint: blake3::Hash,
    ranges: Vec<Range<usize>>,
}
#[derive(Default)]
pub(super) struct Trust(HashMap<Path, Confirmed>);
impl Trust {
    fn ranges(&self, path: &Path, text: &str) -> &[Range<usize>] {
        self.0
            .get(path)
            .filter(|r| r.fingerprint == blake3::hash(text.as_bytes()))
            .map_or(&[], |r| r.ranges.as_slice())
    }
    pub(super) fn mask(
        &mut self,
        path: &Path,
        text: &mut String,
        field: Option<&str>,
        cx: &mut Cx<'_>,
    ) -> anyhow::Result<()> {
        let (output, edits) = cx.mask_responses_edits(text, field)?;
        let ranges = edits.map_or_else(Vec::new, |edits| {
            edits.rebase(self.ranges(path, text), text, &output)
        });
        if ranges.is_empty() {
            self.0.remove(path);
        } else {
            self.0.insert(
                path.clone(),
                Confirmed {
                    fingerprint: blake3::hash(output.as_bytes()),
                    ranges,
                },
            );
        }
        *text = output;
        Ok(())
    }
    pub(super) fn field(
        &mut self,
        path: &Path,
        value: &mut Value,
        cx: &mut Cx<'_>,
    ) -> anyhow::Result<()> {
        if let Value::String(s) = value {
            self.mask(path, s, None, cx)?;
        }
        Ok(())
    }
}
pub(super) struct Checker<'a> {
    trust: &'a Trust,
    values: AhoCorasick,
}
fn residual() -> anyhow::Error {
    Unsupported("A masked value is still present elsewhere in the Responses request; remove the duplicate or use a different identifier").into()
}
impl Checker<'_> {
    pub(super) fn literal(&self, s: &str) -> anyhow::Result<()> {
        if self.values.is_match(s) {
            Err(residual())
        } else {
            Ok(())
        }
    }
    pub(super) fn structural(&self, v: &Value) -> anyhow::Result<()> {
        match v {
            Value::String(s) => self.literal(s),
            Value::Number(n) => self.literal(&n.to_string()),
            _ => Ok(()),
        }
    }
    pub(super) fn text(&self, path: &Path, s: &str) -> anyhow::Result<()> {
        let mut hits = self.values.find_overlapping_iter(s).peekable();
        if hits.peek().is_none() {
            return Ok(());
        }
        let spans = self.trust.ranges(path, s);
        for hit in hits {
            let i = spans.partition_point(|r| r.start <= hit.start());
            if i == 0 {
                return Err(residual());
            }
            let r = &spans[i - 1];
            // A whole sensitive value equal to the token itself is ambiguous.
            if hit.end() > r.end || (hit.start() == r.start && hit.end() == r.end) {
                return Err(residual());
            }
        }
        Ok(())
    }
    pub(super) fn data(&self, path: &Path, v: &Value) -> anyhow::Result<()> {
        match v {
            Value::String(s) => self.text(path, s)?,
            Value::Array(a) => {
                for (i, x) in a.iter().enumerate() {
                    self.data(&path.index(i), x)?;
                }
            }
            Value::Object(o) => {
                for (key, x) in o {
                    self.literal(key)?;
                    self.data(&path.child(key), x)?;
                }
            }
            Value::Number(n) => self.literal(&n.to_string())?,
            Value::Bool(b) => self.literal(if *b { "true" } else { "false" })?,
            Value::Null => self.literal("null")?,
        }
        Ok(())
    }
    pub(super) fn content(&self, path: &Path, v: &Value, result: bool) -> anyhow::Result<()> {
        if let Some(s) = v.as_str() {
            if result
                && let Ok(data @ (Value::Object(_) | Value::Array(_))) = serde_json::from_str(s)
            {
                self.data(path, &data)?;
            } else {
                self.text(path, s)?;
            }
        } else if let Some(parts) = v.as_array() {
            for (i, x) in parts.iter().enumerate() {
                self.content(&path.index(i).child("text"), &x["text"], result)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_confirmed_edit_covers_only_matches_wholly_inside_its_own_field() {
        let path = Path::root("fixture");
        let text = "aBCDEf";
        for value in ["CD", "aBCD", "CDEf", "BCDE"] {
            let mut e = Evidence::default();
            e.add("CD").unwrap();
            e.add(value).unwrap();
            e.trust.0.insert(
                path.clone(),
                Confirmed {
                    fingerprint: blake3::hash(text.as_bytes()),
                    ranges: std::iter::once(1..5).collect(),
                },
            );
            let check = e.checker().unwrap().unwrap();
            assert_eq!(check.text(&path, text).is_ok(), value == "CD");
            assert!(check.text(&Path::root("different"), text).is_err());
            assert!(check.text(&path, "bBCDEf").is_err());
        }
    }

    #[test]
    fn rebasing_keeps_only_unchanged_ranges() {
        let root = Path::root("fixture");
        assert!(root.child("a/b") != root.child("a").child("b"));
        assert!(root.child("a~1b") != root.child("a/b"));
        let edits = Edits(vec![(0..1, 0..3), (10..12, 12..17)].into());
        let previous = [4..9, 10..13, 13..14];
        assert_eq!(
            edits.rebase(&previous, "abcdefghijklmn", "XYZbcdefghijloremmn"),
            vec![0..3, 6..11, 12..17, 18..19]
        );
        assert_eq!(
            edits.rebase(&previous, "abcdefghijklmn", "XYZbcdefghijloremmz"),
            vec![0..3, 6..11, 12..17]
        );
    }
}
