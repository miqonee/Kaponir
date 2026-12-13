//! Filter incidental discovery proposals only. Actual masking, rules and
//! independent proposals for neighbouring spans use the complete document.

use crate::{Candidate, Engine};
use std::sync::LazyLock;

// Sorted paths under phpseclib/ from Composer phpseclib/phpseclib 3.0.59
// (527959f6f26591d532c07cf1c426585ef7279fa9). No file contents are used.
static PHPSECLIB: LazyLock<Vec<&str>> =
    LazyLock::new(|| include_str!("phpseclib-3.0.59.txt").lines().collect());

/// research/<project>/checkpoints/YYYY-MM-DD/evidence/<run>/...
/// Only fixed structural names are redundant. In particular, do not add
/// any project, model name or run directory to a global stop list.
fn experiment_directory(text: &str, c: &Candidate) -> bool {
    if !matches!(c.surface(text), "research" | "checkpoints" | "evidence") {
        return false;
    }
    let start = crate::engine::ceil_boundary(text, c.start.saturating_sub(512));
    let end = crate::engine::floor_boundary(text, (c.end + 1024).min(text.len()));
    let edge = |ch: char| ch.is_whitespace() || "'\x22\x60()".contains(ch);
    let left = text[start..c.start].rsplit(edge).next().unwrap_or_default();
    let right = text[c.end..end].split(edge).next().unwrap_or_default();
    if start > 0 && left.len() == c.start - start || end < text.len() && right.len() == end - c.end
    {
        return false;
    }
    let full = &text[c.start - left.len()..c.end + right.len()];
    let path = full.strip_prefix("./").unwrap_or(full);
    if !crate::rules::unambiguous_path(path, '/')
        || !path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/_-.".contains(&b))
    {
        return false;
    }
    static LAYOUT: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"(?:^|/)(checkpoints)/20[0-9]{2}-(?:0[1-9]|1[0-2])-(?:0[1-9]|[12][0-9]|3[01])/",
            r"([a-zA-Z0-9_.-]+)/"
        ))
        .expect("dated checkpoint directory")
    });
    let Some(dirs) = LAYOUT.captures(path) else {
        return false;
    };
    let prefix = &path[..dirs.get(1).unwrap().start()];
    let research = prefix.starts_with("research/") && prefix.matches('/').count() == 2;
    // A partial path needs both the dated layout and a recognizable result
    // artifact. Never suppress a similarly named project in another position.
    if !research
        && !(&dirs[2] == "evidence" && (path.ends_with(".json.gz") || path.ends_with(".txt.gz")))
    {
        return false;
    }
    let pos = left.strip_prefix("./").unwrap_or(left).len();
    match c.surface(text) {
        "research" => research && pos == 0,
        "checkpoints" => pos == dirs.get(1).unwrap().start(),
        "evidence" => pos == dirs.get(2).unwrap().start(),
        _ => false,
    }
}

/// Only a weak proposal *inside* an exact installed library path is eligible.
/// Limit scanning on long unbroken input. Ambiguous boundaries fail open for review.
fn published_composer_file(text: &str, c: &Candidate) -> bool {
    const ROOT: &str = "vendor/phpseclib/phpseclib/";
    let delimiter = |ch: char| {
        ch.is_whitespace() || matches!(ch, '"' | '\'' | '`' | '(' | ')' | '[' | ']' | '{' | '}')
    };
    let window = &text[crate::engine::ceil_boundary(text, c.start.saturating_sub(1024))..c.start];
    if !window.contains(ROOT) {
        return false;
    }
    let prefix = window.rsplit(delimiter).next().unwrap_or_default();
    if prefix.len() == window.len() && window.len() < c.start {
        return false;
    }
    let Some(root) = prefix.rfind(ROOT) else {
        return false;
    };
    if !(root == 0 || prefix[..root].ends_with('/')) {
        return false;
    }
    let right = &text[c.end..];
    let tail = &right[..crate::engine::floor_boundary(right, right.len().min(128))];
    let rest = tail.split(delimiter).next().unwrap_or_default();
    if rest.len() == tail.len() && tail.len() < right.len() {
        return false;
    }
    let start = c.start - prefix.len();
    let path = &text[start..c.end + rest.len()];
    let relative = &path[root + ROOT.len()..];
    crate::rules::unambiguous_path(path.strip_prefix("./").unwrap_or(path), '/')
        && PHPSECLIB.binary_search(&relative).is_ok()
}

/// A title followed by a verb is common in prose ("the client would ...").
/// Keep quoted names, capitalized names and explicit assignments.
pub(super) fn prose_after_label(text: &str, kind: &str, start: usize, value: &str) -> bool {
    if !matches!(kind, "CLIENT" | "PROJ" | "ORG")
        || !matches!(
            value,
            "via"
                | "would"
                | "could"
                | "should"
                | "must"
                | "will"
                | "can"
                | "has"
                | "have"
                | "had"
                | "was"
                | "were"
                | "are"
                | "does"
                | "rather"
                | "seems"
                | "appears"
                | "проверен"
                | "проверяет"
                | "получает"
                | "будет"
                | "может"
                | "должен"
        )
    {
        return false;
    }
    text[..start]
        .trim_end_matches([' ', '\t'])
        .ends_with(char::is_alphabetic)
}

/// A common-word collision and a surname ending are insufficient for an extra
/// review item. Preserve independent evidence such as a title or a name pair.
pub(super) fn weak_name_collision(engine: &Engine, text: &str, c: &Candidate) -> bool {
    if c.recognizer != "names"
        || c.hard
        || engine
            .policy()
            .thresholds(c.category)
            .verdict(c.probability())
            != crate::Verdict::Keep
    {
        return false;
    }
    if c.probability() < 0.20
        && !c.evidence.iter().any(|e| {
            matches!(
                e.source.as_str(),
                "name:pair" | "name:initials" | "name:title"
            )
        })
    {
        let left = &text[crate::engine::ceil_boundary(text, c.start.saturating_sub(128))..c.start];
        let right = &text[c.end..crate::engine::floor_boundary(text, (c.end + 96).min(text.len()))];
        match c.surface(text) {
            "символов" | "байтов" | "элементов" | "токенов" | "файлов" | "запросов"
                if left
                    .trim_end_matches([' ', '\t'])
                    .ends_with(|c: char| c.is_ascii_digit()) =>
            {
                return true;
            }
            "инструментов" | "запросов" | "результатов" | "токенов"
                if right.starts_with('|')
                    && left.rsplit('\n').next().is_some_and(|s| s.contains('|')) =>
            {
                return true;
            }
            "Will" if right.starts_with(" the ") || right.starts_with(" this ") => return true,
            "Mon" | "Tue" | "Wed" | "Thu" | "Fri" | "Sat" | "Sun"
                if left
                    .trim_end_matches([' ', '\t'])
                    .to_ascii_lowercase()
                    .ends_with("date:")
                    && right
                        .lines()
                        .next()
                        .is_some_and(|s| s.bytes().any(|b| b.is_ascii_digit())) =>
            {
                return true;
            }
            _ => {}
        }
    }
    matches!(c.kind.as_str(), "LNAME" | "MNAME")
        && c.evidence.iter().any(|e| e.source == "name:collision")
        && !c.evidence.iter().any(|e| {
            e.logit > 0.0 && !matches!(e.source.as_str(), "name:surname" | "name:patronymic")
        })
}

/// Match only a complete structural component, never a project next to it.
/// Don't infer that other files in a dependency or repository are public.
pub(super) fn path_syntax(text: &str, c: &Candidate) -> bool {
    if c.kind != "PATH"
        || !matches!(c.recognizer.as_str(), "paths" | "web")
        || c.hard
        || !c.evidence.iter().any(|e| e.source == "unknown-part")
        || c.evidence
            .iter()
            .any(|e| e.logit > 0.0 && !e.source.starts_with("prior:"))
    {
        return false;
    }

    let left = &text[..c.start];
    let right = &text[c.end..];
    let value = c.surface(text);
    if c.recognizer == "web" {
        // Only the revision variables in URI templates. Keep identity variables
        // such as {/repo} as well as concrete path segments like /sha.
        if left.ends_with("{/") && right.starts_with('}') && matches!(value, "sha" | "ref") {
            return true;
        }
        return value == "repos"
            && right.starts_with('/')
            && left.strip_suffix("api.github.com/").is_some_and(|prefix| {
                prefix.is_empty()
                    || prefix.ends_with("://")
                    || prefix.ends_with(char::is_whitespace)
            });
    }

    let root = left.strip_suffix("./").unwrap_or(left);
    let at_root = root.is_empty()
        || root.ends_with(char::is_whitespace)
        || root.ends_with(['"', '\'', '`', '(', '[', '=']);
    let boundary = |s: &str| {
        s.is_empty()
            || s.ends_with('/')
            || s.ends_with(char::is_whitespace)
            || s.ends_with(['"', '\'', '`', '(', '[', '='])
    };
    if !boundary(left) {
        return false;
    }
    if published_composer_file(text, c) || experiment_directory(text, c) {
        return true;
    }
    match value {
        // Generated Graphify files supply the evidence for the parent.
        // An arbitrary user file under a similarly named project does not.
        "graphify-out" => right.strip_prefix('/').is_some_and(|tail| {
            let bounded = &tail[..crate::engine::floor_boundary(tail, tail.len().min(96))];
            let file = bounded
                .split(|c: char| {
                    c.is_whitespace() || matches!(c, '"' | '\'' | '\x60' | ')' | ']' | ',')
                })
                .next()
                .unwrap_or_default();
            matches!(
                file,
                "graph.json"
                    | "graph.html"
                    | "cypher.txt"
                    | "GRAPH_REPORT.md"
                    | ".graphify_detect.json"
                    | ".graphify_extract.json"
                    | ".graphify_analysis.json"
                    | ".graphify_semantic.json"
                    | ".graphify_python"
            )
        }),
        "crates" if at_root => right
            .strip_prefix('/')
            .and_then(|s| s.split_once('/'))
            .is_some_and(|(name, tail)| {
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                    && ["src/", "tests/", "examples/", "benches/", "assets/"]
                        .iter()
                        .any(|part| tail.starts_with(part))
            }),
        "SKILL" => {
            right.strip_prefix(".md").is_some_and(|rest| {
                rest.is_empty()
                    || rest.starts_with(char::is_whitespace)
                    || rest.starts_with(['"', '\'', '`', ')', ']'])
            }) && left
                .strip_suffix('/')
                .and_then(|s| s.rsplit_once('/'))
                .is_some_and(|(prefix, name)| {
                    (prefix == "skills" || prefix.ends_with("/skills"))
                        && !name.is_empty()
                        && !matches!(name, "." | "..")
                })
        }
        "phpseclib" => {
            // The public Composer vendor, package and PSR-4 root can all
            // repeat in the same path. Require the complete package identity.
            [
                "vendor/phpseclib/phpseclib/phpseclib/",
                "vendor/phpseclib/phpseclib/",
            ]
            .iter()
            .any(|tail| {
                tail.match_indices("phpseclib").any(|(at, _)| {
                    left.strip_suffix(&tail[..at]).is_some_and(boundary)
                        && right.starts_with(&tail[at + value.len()..])
                })
            })
        }
        _ => false,
    }
}
