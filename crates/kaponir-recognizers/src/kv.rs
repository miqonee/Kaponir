//! Проход по ключам конфигов без пересериализации: YAML, `.env`, INI, TOML, JSON, XML, флаги CLI.
//! Значение под чувствительным ключом маскируется целиком, даже если похоже на обычное слово.
//! Возвращаются только позиции — форматирование, кавычки и комментарии не трогаются.

use kaponir_core::{AnalyzeCtx, Candidate, Category, Format, Input, Lexicon, Recognizer};
use regex::Regex;
use std::iter::Peekable;
use std::ops::Range;

use crate::{is_placeholder, key_kind_class, kind_for_key};

const ID: &str = "config-keys";

pub struct KeyValue {
    line: Regex,
    json: Regex,
    xml: Regex,
    flag: Regex,
    /// Пары `name: KEY` + `value: V` (env в Kubernetes, ECS, docker-compose): ключ — в значении `name`.
    yaml_pair: Regex,
    json_pair: Regex,
    /// Чувствительные пары внутри прозы: `...; password: value; ...`.
    inline: Regex,
}

impl Default for KeyValue {
    fn default() -> Self {
        Self::new()
    }
}

impl KeyValue {
    pub fn new() -> Self {
        Self {
            line: Regex::new(
                r#"(?m)^([ \t]*(?:-[ \t]+)?(?:export[ \t]+)?)(["']?)([\p{L}_][\p{L}\p{N}_.\-]*)["']?[ \t]*(?::[ \t]+|:$|[ \t]*=[ \t]*)([^\r\n]*)"#,
            )
            .expect("valid regex"),
            json: Regex::new(r#""([^"\\\r\n]{1,80})"[ \t\r\n]*:[ \t\r\n]*"((?:[^"\\\r\n]|\\.)*)""#).expect("valid regex"),
            xml: Regex::new(r"<([A-Za-z_][\w.\-]*)>([^<\r\n]{1,512})</([A-Za-z_][\w.\-]*)>").expect("valid regex"),
            flag: Regex::new(r#"(?:^|[\s])--([A-Za-z][A-Za-z0-9\-]*)(?:=|[ \t]+)("[^"\r\n]*"|'[^'\r\n]*'|[^\s"'\-][^\s"']*)"#)
                .expect("valid regex"),
            yaml_pair: Regex::new(
                r#"(?m)^[ \t]*(?:-[ \t]+)?name:[ \t]*["']?([\p{L}_][\p{L}\p{N}_.\-]*)["']?[ \t]*\r?\n[ \t]*value:([^\r\n]*)"#,
            )
            .expect("valid regex"),
            json_pair: Regex::new(
                r#""name"[ \t\r\n]*:[ \t\r\n]*"([^"\\\r\n]{1,80})"[ \t\r\n]*,[ \t\r\n]*"value"[ \t\r\n]*:[ \t\r\n]*"((?:[^"\\\r\n]|\\.)*)""#,
            )
            .expect("valid regex"),
            inline: Regex::new(
                r#"(?:^|[^\p{L}\p{N}_.\-])["']?([\p{L}_][\p{L}\p{N}_.\-]*)["']?[ \t]*[:=][ \t]*("(?:[^"\\\r\n]|\\.)*"|'(?:[^'\r\n]|'')*'|[^\s,;"'{\[][^\s,;"']*)"#,
            ).expect("valid regex"),
        }
    }

    fn emit(
        &self,
        lex: &Lexicon,
        key: &str,
        start: usize,
        end: usize,
        text: &str,
        out: &mut Vec<Candidate>,
    ) {
        let Some(kind) = kind_for_key(lex, key) else {
            return;
        };
        if start >= end {
            return;
        }
        let hard = key_kind_class(kind).1;
        let quoted = start > 0 && matches!(text.as_bytes()[start - 1], b'\'' | b'"');
        let value = &text[start..end];
        if kind == "ENDPOINT" && (provider_root(lex, value) || example_endpoint(lex, value)) {
            return;
        }
        if kind == "USER" && !quoted && !hard && generated_account(text, key, start, end) {
            return;
        }
        // These predicates apply only to the weak contextual assignment,
        // never to hard formats, quoted credentials or literal arguments.
        if !quoted && hard && getter_reference(value) && text[..start].trim_end().ends_with('=') {
            return;
        }
        if !hard && matches!(kind, "BUCKET" | "USER") && example_binding(text, kind, start, end) {
            return;
        }
        // Shell bucket paths may consist entirely of references. Only the
        // unquoted flag is eligible. Mixed paths, defaults and credentials stay
        // under their normal detectors, even on the same command line.
        if kind == "BUCKET" && !hard && !quoted && bucket_variables(text, start, end) {
            return;
        }
        let placeholder = if hard && (quoted || value.len() < 3) {
            credential_placeholder(value)
        } else {
            is_placeholder(value)
        };
        if placeholder {
            return;
        }
        out.push(key_candidate(key, kind, start, end));
    }
}

fn bucket_variables(text: &str, start: usize, end: usize) -> bool {
    let value = &text[start..end];
    if !value.starts_with('$') || !text[end..].chars().next().is_none_or(char::is_whitespace) {
        return false;
    }
    let prefix = text[..start].trim_end_matches([' ', '\t']);
    let Some(before) = prefix.strip_suffix("--bucket") else {
        return false;
    };
    if !before.chars().next_back().is_none_or(char::is_whitespace) || prefix.len() == start {
        return false;
    }
    value
        .strip_suffix('/')
        .unwrap_or(value)
        .split('/')
        .all(|component| {
            let Some(name) = component.strip_prefix('$') else {
                return false;
            };
            let name = name
                .strip_prefix('{')
                .and_then(|x| x.strip_suffix('}'))
                .unwrap_or(name);
            name.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
                && name
                    .bytes()
                    .all(|ch| ch.is_ascii_uppercase() || ch == b'_' || ch.is_ascii_digit())
        })
}

fn getter_reference(value: &str) -> bool {
    let Some((call, args)) = value.split_once('(') else {
        return false;
    };
    matches!(
        call,
        "get_token" | "get_iam_token" | "read_token" | "load_token" | "load_credentials"
    ) && args.strip_suffix(')').is_some_and(|var| {
        var.len() <= 64
            && var.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')
            && (var.ends_with("_FILE") || var.ends_with("_PATH"))
    })
}

fn example_binding(text: &str, kind: &str, start: usize, end: usize) -> bool {
    let value = &text[start..end];
    let from = kaponir_core::engine::ceil_boundary(text, start.saturating_sub(384));
    let to = kaponir_core::engine::floor_boundary(text, (end + 100).min(text.len()));
    let prefix = &text[from..start];
    let tail = &text[end..to];
    match kind {
        "BUCKET" => {
            value.ends_with("-demo-bucket")
                && prefix.trim_end().ends_with("--bucket")
                && prefix.contains("Request Example")
                && tail.contains("Response Example")
        }
        "USER" => {
            value == "admin"
                && prefix.trim_end().ends_with("username:")
                && prefix.contains("namespace: default")
                && prefix.contains("name: test-secret")
                && tail.trim_start().starts_with("password:")
        }
        _ => false,
    }
}

fn example_endpoint(lex: &Lexicon, value: &str) -> bool {
    let Some((host, path)) = value
        .strip_prefix("https://")
        .and_then(|s| s.split_once('/'))
    else {
        return false;
    };
    matches!(host, "api.example" | "api.example.org" | "api.example.com")
        && matches!(
            path,
            "v1/chat/completions" | "v1/models" | "v1/responses" | "v1/messages" | "endpoint"
        )
        && !lex
            .corp_domains
            .iter()
            .any(|d| host == d || host.strip_suffix(d).is_some_and(|p| p.ends_with('.')))
}

// A concrete login is sensitive. An unevaluated Python format string can be
// just a naming convention. Require a second assignment using the same
// variable, and restrict the exception to the USER detector.
fn generated_account(text: &str, key: &str, start: usize, end: usize) -> bool {
    let raw = &text[start..end];
    if !key.ends_with("_user") || !raw.starts_with("f\"") || !raw.ends_with('"') || raw.len() < 4 {
        return false;
    }
    let Some((prefix, rest)) = raw[2..raw.len() - 1].split_once("_{") else {
        return false;
    };
    let Some((field, role)) = rest.split_once("}_") else {
        return false;
    };
    if !(2..=4).contains(&prefix.len())
        || !prefix.bytes().all(|b| b.is_ascii_lowercase())
        || !matches!(field, "project" | "tenant" | "env")
        || !matches!(role, "admin" | "owner" | "reader" | "writer")
    {
        return false;
    }
    let left = kaponir_core::engine::ceil_boundary(text, start.saturating_sub(384));
    let right = kaponir_core::engine::floor_boundary(text, (end + 384).min(text.len()));
    let before = &text[left..start];
    if !before
        .rsplit('\n')
        .next()
        .unwrap_or_default()
        .trim_end()
        .strip_suffix('=')
        .is_some_and(|s| s.trim() == key)
    {
        return false;
    }
    let placeholder = format!("{{{field}}}");
    before
        .lines()
        .chain(text[end..right].lines().skip(1))
        .any(|line| {
            line.split_once('=').is_some_and(|(var, rhs)| {
                let var = var.trim();
                let rhs = rhs.trim();
                !var.is_empty()
                    && var != key
                    && var.bytes().all(|c| c.is_ascii_lowercase() || c == b'_')
                    && rhs.starts_with("f\"")
                    && rhs.ends_with('"')
                    && rhs.contains(&placeholder)
            })
        })
}

/// A shared provider origin without a tenant or any user-controlled URL
/// component. Only a declared multi-tenant suffix on a public domain qualifies.
fn provider_root(lex: &Lexicon, value: &str) -> bool {
    let Some(rest) = value.strip_prefix("https://") else {
        return false;
    };
    let host = rest.strip_suffix('/').unwrap_or(rest);
    if !host
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
        || !lex.suffixes.contains(host)
    {
        return false;
    }
    let mut labels = host.split('.');
    let parent = labels.next().and_then(|label| host.get(label.len() + 1..));
    parent.is_some_and(|d| lex.public_domains.contains(d))
        && !lex.corp_domains.iter().any(|d| {
            host == d
                || host
                    .strip_suffix(d)
                    .is_some_and(|prefix| prefix.ends_with('.'))
        })
}

fn key_candidate(key: &str, kind: &str, start: usize, end: usize) -> Candidate {
    let (category, hard, prior) = key_kind_class(kind);
    let candidate = Candidate::new(start, end, kind, category, ID, prior)
        .with_evidence(format!("key:{key}"), 1.0);
    if hard { candidate.hard() } else { candidate }
}

/// Tool arguments have already been parsed as JSON. Keep the field context
/// while reporting byte offsets into its decoded string, so restoration is exact.
pub fn credential_field(lex: &Lexicon, key: &str, value: &str) -> Option<Candidate> {
    let kind = kind_for_key(lex, key)?;
    (key_kind_class(kind).1 && !credential_placeholder(value))
        .then(|| key_candidate(key, kind, 0, value.len()))
}

fn credential_placeholder(raw: &str) -> bool {
    let value = raw.trim();
    if ["${", "{{", "$(", "%(", "#{"]
        .iter()
        .any(|prefix| value.starts_with(prefix))
    {
        return credential_reference(value);
    }
    if value.len() < 3 {
        return value.is_empty()
            || value
                .chars()
                .all(|c| matches!(c, '*' | '•' | '.' | '…' | 'x' | 'X'));
    }
    is_placeholder(value)
}

/// Strict reference syntax. The raster caller additionally checks whether
/// the recognition boxes account for the complete visible scalar.
pub fn credential_reference(value: &str) -> bool {
    if let Some(rest) = value.strip_prefix("${") {
        // A shell default or a suffix can itself contain a literal password.
        return rest.strip_suffix('}').is_some_and(|name| {
            !name.is_empty() && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        });
    }
    for (open, close) in [("{{", "}}"), ("$(", ")"), ("%(", ")s"), ("#{", "}")] {
        if let Some(rest) = value.strip_prefix(open) {
            return rest.split_once(close).is_some_and(|(expression, tail)| {
                tail.is_empty() && !expression.contains(['\'', '"'])
            });
        }
    }
    false
}

/// An assignment visible in OCR text. Even an empty transcription may have
/// visible glyphs after the separator, so the caller must inspect the raster.
pub struct FieldAssignment<'a> {
    pub key: &'a str,
    pub separator: usize,
    pub value: Range<usize>,
    pub kind: &'a str,
    pub category: Category,
    pub mandatory: bool,
}

impl KeyValue {
    pub fn field_assignments<'a>(
        &self,
        lex: &'a Lexicon,
        text: &'a str,
    ) -> Vec<FieldAssignment<'a>> {
        let mut assignments = Vec::new();
        let mut push = |key: regex::Match<'a>, value: regex::Match<'a>| {
            let Some(kind) = kind_for_key(lex, key.as_str()) else {
                return;
            };
            let Some(separator) = text[key.end()..value.start()].find([':', '=']) else {
                return;
            };
            let separator = key.end() + separator;
            if assignments
                .iter()
                .any(|item: &FieldAssignment<'_>| item.separator == separator)
            {
                return;
            }
            let (category, mandatory, _) = key_kind_class(kind);
            assignments.push(FieldAssignment {
                key: key.as_str(),
                separator,
                value: value.range(),
                kind,
                category,
                mandatory,
            });
        };
        for capture in self.line.captures_iter(text) {
            if let (Some(key), Some(value)) = (capture.get(3), capture.get(4)) {
                push(key, value);
            }
        }
        for capture in self.inline.captures_iter(text) {
            if let (Some(key), Some(value)) = (capture.get(1), capture.get(2)) {
                push(key, value);
            }
        }
        assignments.sort_by_key(|item| item.separator);
        assignments
    }
}

/// Значение строки `key: value`: кавычки снимаются, комментарий в конце отрезается.
fn value_span(raw: &str, base: usize) -> Option<(usize, usize)> {
    let lead = raw.len() - raw.trim_start().len();
    let v = raw.trim_start();
    let b = base + lead;
    let first = v.chars().next()?;
    if first == '"' || first == '\'' {
        let bytes = v.as_bytes();
        let mut i = 1;
        while i < bytes.len() {
            if bytes[i] == b'\\' && first == '"' {
                i += 2;
                continue;
            }
            if bytes[i] == b'\'' && first == '\'' && bytes.get(i + 1) == Some(&b'\'') {
                i += 2;
                continue;
            }
            if bytes[i] == first as u8 {
                return Some((b + 1, b + i));
            }
            i += 1;
        }
        return None;
    }
    let mut end = v.len();
    for pat in [" #", "\t#", " ;", " //"] {
        if let Some(p) = v.find(pat) {
            end = end.min(p);
        }
    }
    let trimmed = v[..end].trim_end();
    let trimmed = trimmed.strip_suffix(',').unwrap_or(trimmed);
    (!trimmed.is_empty()).then_some((b, b + trimmed.len()))
}

/// Locate brace-delimited mappings even in pasted snippets. Braces inside a
/// quoted YAML scalar or comment do not close the surrounding mapping.
fn flow_mappings(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut pos = 0;
    std::iter::from_fn(move || {
        let open = pos + text[pos..].find('{')?;
        pos = open + 1;
        let mut depth = 1;
        while depth > 0 {
            let Some(offset) = text[pos..].find(['{', '}', '\'', '"', '#']) else {
                pos = text.len();
                break;
            };
            let at = pos + offset;
            pos = at + 1;
            match text.as_bytes()[at] {
                b'{' => depth += 1,
                b'}' => depth -= 1,
                b'\'' | b'"' if text[..at].trim_end().ends_with(['{', '[', ',', ':']) => {
                    pos = value_span(&text[at..], at).map_or(text.len(), |(_, end)| end + 1);
                }
                b'#' if text.as_bytes()[at - 1].is_ascii_whitespace() => {
                    pos = text[pos..].find('\n').map_or(text.len(), |n| pos + n);
                }
                _ => {}
            }
        }
        Some(open..pos)
    })
}

/// A plain flow scalar may contain spaces. Stop before the collection delimiter.
fn flow_value_span(
    text: &str,
    mappings: &mut Peekable<impl Iterator<Item = Range<usize>>>,
    key: regex::Match<'_>,
    val: regex::Match<'_>,
) -> Option<(usize, usize)> {
    if !text[key.end()..val.start()].contains(':')
        || !text[..key.start()]
            .trim_end_matches(['"', '\''])
            .trim_end()
            .ends_with(['{', ','])
    {
        return None;
    }
    while mappings.next_if(|r| r.end <= key.start()).is_some() {}
    if !mappings.peek()?.contains(&key.start()) {
        return None;
    }
    let raw = text[val.start()..].trim_start_matches([' ', '\t']);
    let start = text.len() - raw.len();
    if raw.starts_with(['"', '\'']) {
        return value_span(raw, start);
    }
    let end = raw.find([',', '}', ']', '\r', '\n']).unwrap_or(raw.len());
    value_span(&raw[..end], start)
}

pub fn yaml_block_indicator(t: &str) -> bool {
    let (marker, rest) = t.split_once(char::is_whitespace).unwrap_or((t, ""));
    (rest.is_empty() || rest.trim_start().starts_with('#'))
        && marker.len() <= 3
        && marker.starts_with(['|', '>'])
        && marker.as_bytes()[1..]
            .iter()
            .all(|c| matches!(c, b'+' | b'-' | b'1'..=b'9'))
}

/// YAML permits a quoted scalar to continue on more-indented lines. A clipped
/// file still contains sensitive bytes up to the end of the available scalar.
fn line_value_span(text: &str, value: regex::Match<'_>) -> Option<(usize, usize)> {
    let raw = value.as_str();
    if let Some(span) = value_span(raw, value.start()) {
        return Some(span);
    }
    let trimmed = raw.trim_start();
    if !trimmed.starts_with(['\'', '"']) {
        return None;
    }
    let line_start = text[..value.start()].rfind('\n').map_or(0, |p| p + 1);
    let prefix = &text[line_start..value.start()];
    let indent = prefix.len() - prefix.trim_start().len();
    let next_line = text[value.end()..].find('\n').map(|p| value.end() + p + 1);
    let end = next_line
        .and_then(|pos| block_span(text, pos, indent))
        .map_or(value.end(), |(_, end)| end);
    let start = value.start() + raw.len() - trimmed.len();
    value_span(&text[start..end], start).or(Some((start + 1, end)))
}

/// Блочный скаляр YAML (`key: |`): строки с отступом больше, чем у ключа.
fn block_span(text: &str, after_line: usize, key_indent: usize) -> Option<(usize, usize)> {
    let mut pos = after_line;
    let (mut start, mut end) = (None, None);
    while pos < text.len() {
        let line_end = text[pos..].find('\n').map_or(text.len(), |i| pos + i);
        let line = text[pos..line_end].trim_end_matches('\r');
        if line.trim().is_empty() {
            pos = line_end + 1;
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if indent <= key_indent {
            break;
        }
        start.get_or_insert(pos + indent);
        end = Some(pos + line.len());
        pos = line_end + 1;
    }
    Some((start?, end?))
}

impl Recognizer for KeyValue {
    fn id(&self) -> &str {
        ID
    }

    fn analyze(&self, input: &Input<'_>, ctx: &AnalyzeCtx<'_>, out: &mut Vec<Candidate>) {
        self.scan(input, ctx, out, true);
    }
}

// Map decoded UTF-8 boundaries back to the exact spelling in the enclosing JSON
// string. A supplementary code point written as a surrogate pair spans 12 bytes.
fn encoded_offsets(raw: &str, decoded: &str, start: usize) -> Vec<usize> {
    let mut offsets = vec![start; decoded.len() + 1];
    let mut pos = 0;
    for (index, ch) in decoded.char_indices() {
        offsets[index] = start + pos;
        pos += if raw[pos..].starts_with(r"\u") {
            if ch.len_utf16() == 2 { 12 } else { 6 }
        } else if raw[pos..].starts_with('\\') {
            2
        } else {
            ch.len_utf8()
        };
    }
    offsets[decoded.len()] = start + pos;
    offsets
}

impl KeyValue {
    fn scan(
        &self,
        input: &Input<'_>,
        ctx: &AnalyzeCtx<'_>,
        out: &mut Vec<Candidate>,
        nested: bool,
    ) {
        let text = input.text;
        let lex = ctx.lexicon;
        let json_document = input.format == Format::Json
            || (matches!(input.format, Format::Auto | Format::Text)
                && text.trim_start().starts_with(['{', '[']));
        let mut mappings = flow_mappings(text).peekable();
        for cap in self.line.captures_iter(text) {
            let key = cap.get(3).expect("key");
            let val = cap.get(4).expect("value");
            let raw = val.as_str();
            let t = raw.trim();
            if t.starts_with('{') || t.starts_with('[') {
                continue; // вложенная структура: значения найдут JSON-проход и детекторы
            }
            let span = if yaml_block_indicator(t) {
                let indent = cap.get(1).map_or(0, |m| m.as_str().len());
                let line_end = text[val.end()..]
                    .find('\n')
                    .map_or(text.len(), |i| val.end() + i + 1);
                block_span(text, line_end.min(text.len()), indent)
            } else {
                flow_value_span(text, &mut mappings, key, val)
                    .or_else(|| line_value_span(text, val))
            };
            if let Some((s, e)) = span {
                self.emit(lex, key.as_str(), s, e, text, out);
            }
        }
        for cap in self.json.captures_iter(text) {
            let key = cap.get(1).expect("key");
            let val = cap.get(2).expect("value");
            self.emit(lex, key.as_str(), val.start(), val.end(), text, out);
            // Agent title/summarization requests may contain a JSON transcript
            // inside a text field. An escaped newline is a word character to the
            // outer regex. Examine one decoded layer without reserializing it.
            let raw = val.as_str();
            if nested
                && raw.contains('\\')
                && (raw.contains([':', '=']) || raw.contains(r"\u"))
                && !kind_for_key(lex, key.as_str()).is_some_and(|kind| key_kind_class(kind).1)
                && let Ok(inner) =
                    serde_json::from_str::<String>(&text[val.start() - 1..=val.end()])
            {
                let mut found = Vec::new();
                self.scan(&Input::text(&inner), ctx, &mut found, false);
                if found.iter().any(|c| c.hard) {
                    let offsets = encoded_offsets(raw, &inner, val.start());
                    for mut c in found.into_iter().filter(|c| c.hard) {
                        c.start = offsets[c.start];
                        c.end = offsets[c.end];
                        out.push(c);
                    }
                }
            }
        }
        for cap in self.xml.captures_iter(text) {
            let (open, close) = (cap.get(1).expect("open"), cap.get(3).expect("close"));
            if open.as_str() != close.as_str() {
                continue;
            }
            let val = cap.get(2).expect("value");
            let lead = val.as_str().len() - val.as_str().trim_start().len();
            let s = val.start() + lead;
            let e = s + val.as_str().trim().len();
            self.emit(lex, open.as_str(), s, e, text, out);
        }
        for cap in self.flag.captures_iter(text) {
            let key = cap.get(1).expect("flag");
            let val = cap.get(2).expect("value");
            let (mut s, mut e) = (val.start(), val.end());
            if val.as_str().starts_with(['"', '\'']) && e - s >= 2 {
                s += 1;
                e -= 1;
            }
            self.emit(lex, key.as_str(), s, e, text, out);
        }
        for cap in self.yaml_pair.captures_iter(text) {
            let key = cap.get(1).expect("name");
            let val = cap.get(2).expect("value");
            if let Some((s, e)) = line_value_span(text, val) {
                self.emit(lex, key.as_str(), s, e, text, out);
            }
        }
        for cap in self.json_pair.captures_iter(text) {
            let key = cap.get(1).expect("name");
            let val = cap.get(2).expect("value");
            self.emit(lex, key.as_str(), val.start(), val.end(), text, out);
        }
        let mut mappings = flow_mappings(text).peekable();
        let mut from = 0;
        while let Some(cap) = self.inline.captures_at(text, from) {
            let key = cap.get(1).expect("key");
            let val = cap.get(2).expect("value");
            from = val.end();
            // В прозе этот проход касается только учётных данных, а не произвольных меток.
            if !kind_for_key(lex, key.as_str()).is_some_and(|kind| key_kind_class(kind).1) {
                // Do not consume an embedded credential as the value of an
                // ordinary prose label ("Status: password=..."). Rewind only
                // for a recognized inner key, never for arbitrary URL syntax.
                let nested = text[key.end()..val.start()].contains(':')
                    && val
                        .as_str()
                        .split_once(['=', ':'])
                        .is_some_and(|(inner, _)| {
                            inner.len() <= 128
                                && inner
                                    .chars()
                                    .all(|c| c.is_alphanumeric() || "_.-".contains(c))
                                && kind_for_key(lex, inner)
                                    .is_some_and(|kind| key_kind_class(kind).1)
                        });
                if nested || matches!(text.as_bytes().get(key.end()), Some(b'"' | b'\'')) {
                    from = key.end();
                }
                continue;
            }
            if yaml_block_indicator(val.as_str()) && text[key.end()..val.start()].contains(':') {
                continue;
            }
            let span = flow_value_span(text, &mut mappings, key, val)
                .or_else(|| value_span(val.as_str(), val.start()));
            if let Some((s, e)) = span {
                // The JSON path handles string fields. A bare number cannot be
                // replaced with an unquoted string token in a JSON document.
                if json_document
                    && text.as_bytes().get(key.end()) == Some(&b'"')
                    && !val.as_str().starts_with(['"', '\''])
                    && text[s..e].parse::<f64>().is_ok()
                {
                    continue;
                }
                // Полный проход конфигов уже мог скрыть значение вместе с пробелами.
                if !out.iter().any(|c| c.hard && c.start <= s && c.end >= e) {
                    self.emit(lex, key.as_str(), s, e, text, out);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lex() -> Lexicon {
        let mut l = Lexicon::default();
        for (k, v) in [
            ("password", "SECRET"),
            ("token", "SECRET"),
            ("secretkey", "SECRET"),
            ("accesskey", "SECRET"),
            ("secretaccesskey", "SECRET"),
            ("dsn", "DSN"),
            ("bucket", "BUCKET"),
        ] {
            l.keys.insert(k.into(), v.into());
        }
        l
    }

    fn found(text: &str) -> Vec<(String, String)> {
        let l = lex();
        let mut out = Vec::new();
        KeyValue::new().analyze(&Input::text(text), &AnalyzeCtx::new(&l), &mut out);
        out.into_iter()
            .map(|c| (c.kind.clone(), text[c.start..c.end].to_string()))
            .collect()
    }

    #[test]
    fn credentials_in_serialized_agent_messages_keep_encoded_offsets() {
        let text = r#"Title for [{"seq":8,"text":"Почта \ud83d\udc4b\npassword: Synthetic-Private-42!\ntoken=\"two words\""}]"#;
        let f = found(text);
        assert!(
            f.contains(&("SECRET".into(), "Synthetic-Private-42!".into())),
            "{f:?}"
        );
        assert!(f.contains(&("SECRET".into(), "two words".into())), "{f:?}");
        let text = r#"{"text":"message\r\npass\u0077ord: ab\u0021cd"}"#;
        assert!(found(text).contains(&("SECRET".into(), r"ab\u0021cd".into())));
        assert!(found(r#"{"text":"\nnotpassword: visible"}"#).is_empty());
    }

    #[test]
    fn yaml_env_json_flags() {
        let text = "db:\n  password: \"s3cr3t pass\" # comment\n  name: billing\nAWS_SECRET_ACCESS_KEY=abcd1234\n{\"token\": \"t0k\\\"en\"}\nrun --password=hunter22 --user bob\nbucket = 'corp-backups'\n<password>xml-secret</password>\n";
        let f = found(text);
        assert!(
            f.contains(&("SECRET".into(), "s3cr3t pass".into())),
            "{f:?}"
        );
        assert!(f.contains(&("SECRET".into(), "abcd1234".into())), "{f:?}");
        assert!(f.contains(&("SECRET".into(), "t0k\\\"en".into())), "{f:?}");
        assert!(f.contains(&("SECRET".into(), "hunter22".into())), "{f:?}");
        assert!(
            f.contains(&("BUCKET".into(), "corp-backups".into())),
            "{f:?}"
        );
        assert!(f.contains(&("SECRET".into(), "xml-secret".into())), "{f:?}");
        assert!(!f.iter().any(|(_, v)| v == "billing"));
    }

    #[test]
    fn skips_references_and_names() {
        let text = "password: ${DB_PASSWORD}\nsecretName: my-secret\ntoken_url: https://x\npassword: \"{{ .Values.pw }}\"\n";
        assert!(found(text).is_empty(), "{:?}", found(text));
    }

    #[test]
    fn ellipses_are_not_passwords_but_actual_values_remain_protected() {
        assert!(found("password: ...\ntoken: …\nsecret: ******").is_empty());
        assert_eq!(
            found("password: genuine-short-value"),
            [("SECRET".into(), "genuine-short-value".into())]
        );
    }

    #[test]
    fn name_value_pairs() {
        let text = "env:\n  - name: DB_PASSWORD\n    value: \"hunter2\"\n  - name: LOG_LEVEL\n    value: debug\n\
                    [{\"name\": \"API_TOKEN\", \"value\": \"t0ps3cret\"}]\n";
        let f = found(text);
        assert_eq!(
            f,
            vec![
                ("SECRET".to_string(), "hunter2".to_string()),
                ("SECRET".to_string(), "t0ps3cret".to_string())
            ]
        );
    }

    #[test]
    fn yaml_block_scalar() {
        let text = "tls:\n  password: |\n    line-one\n    line-two\n  other: 1\n";
        let f = found(text);
        assert_eq!(
            f,
            vec![("SECRET".to_string(), "line-one\n    line-two".to_string())]
        );
    }

    #[test]
    fn credentials_inside_prose_are_hard_masks() {
        let text = "Сервер готов; password: SynTest_47!Private; token='two words'; db.password=second42, done";
        let l = lex();
        let mut out = Vec::new();
        KeyValue::new().analyze(&Input::text(text), &AnalyzeCtx::new(&l), &mut out);
        let values: Vec<_> = out.iter().map(|c| &text[c.start..c.end]).collect();
        assert_eq!(values, ["SynTest_47!Private", "two words", "second42"]);
        assert!(
            out.iter()
                .all(|c| c.hard && c.category == kaponir_core::Category::Credential)
        );
    }

    #[test]
    fn inline_pairs_preserve_references_and_nonsecret_labels() {
        assert!(found("note password: ${DB_PASSWORD}; token='{{ .Values.token }}'; bucket: public; secretName: resource").is_empty());
        // Значение строки конфига с пробелами по-прежнему скрывается целиком и без дублей.
        assert_eq!(
            found("password: two words\n"),
            [("SECRET".into(), "two words".into())]
        );
    }

    #[test]
    fn helm_storage_keys_mask_only_the_literal_scalars() {
        for (source, values) in [
            (
                "storage: {secretKey: 'one, }''two', accessKey: some value}",
                vec!["one, }''two", "some value"],
            ),
            (
                "{storage: {accessKey: alpha, secretKey: beta}, region: west}",
                vec!["alpha", "beta"],
            ),
            (
                "storage: {\n  secretKey: alpha, accessKey: beta}",
                vec!["alpha", "beta"],
            ),
            ("secretKey: q\naccessKey: 7x", vec!["q", "7x"]),
            (
                "secretKey: |- # note\n  first\n  second\naccessKey: winter",
                vec!["first\n  second", "winter"],
            ),
            (
                r#"{"accessKey":"1234","secretKey":"spring"}"#,
                vec!["1234", "spring"],
            ),
            (
                r#"{"message":"config accessKey=winter; done"}"#,
                vec!["winter"],
            ),
            (
                "storage: {\"secretKey\": 'spring', \"accessKey\": summer breeze}",
                vec!["spring", "summer breeze"],
            ),
            (
                "storage: {'secretKey': 'spring', \"accessKey\": \"winter\"}",
                vec!["spring", "winter"],
            ),
            (
                "map: {}\nstatus, secretKey: leading}tail; done",
                vec!["leading}tail"],
            ),
            (
                "S3_ACCESS_KEY=autumn\nsecret_key=summer",
                vec!["autumn", "summer"],
            ),
            (
                "storage: {secretKey: \"${SECRET_KEY}\", accessKey: '{{ .Values.existing }}'}\nsecretKeyRef:\n  key: accessKey",
                vec![],
            ),
        ] {
            let mut actual: Vec<_> = found(source)
                .into_iter()
                .map(|(kind, value)| {
                    assert_eq!(kind, "SECRET");
                    value
                })
                .collect();
            actual.sort();
            let mut expected = values;
            expected.sort();
            assert_eq!(actual, expected, "{source}");
        }
    }

    #[test]
    fn helm_quoted_passwords_cover_the_entire_yaml_scalar() {
        for (source, value) in [
            (
                "postgresPassword: 'little''synthetic / #; tail' # note",
                "little''synthetic / #; tail",
            ),
            ("42:  db.password: 'left''right' # note", "left''right"),
            (
                "env:\r\n  - name: DB_PASSWORD\r\n    value: \"one\\\"line\r\n      and another\" # note",
                "one\\\"line\r\n      and another",
            ),
            (
                "password: '<starts-with-symbol/and-space !'",
                "<starts-with-symbol/and-space !",
            ),
            ("password: '***suffix-is-private'", "***suffix-is-private"),
        ] {
            let matches = found(source);
            assert!(
                matches.contains(&("SECRET".to_owned(), value.to_owned())),
                "{matches:?}"
            );
        }
        for literal in [
            "${TOKEN}-suffix",
            "${TOKEN:-not-a-placeholder}",
            "{{ .Values.token }}-tail",
            "AA",
        ] {
            assert_eq!(
                found(&format!("password: '{literal}'")),
                [("SECRET".into(), literal.into())]
            );
        }
        assert!(
            found("password: '<PASSWORD>'\npassword: '***'\nimageTag: 'ordinary-public-string'")
                .is_empty()
        );
    }
}
