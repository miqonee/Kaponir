//! Project roots in editor events. A workspace can have redacted parent
//! directories. Parse the last component without guessing any hidden value.
use super::{ID, dotted_account, reviewed_directory};
use kaponir_core::{Candidate, Category, Lexicon, PartClass};
use regex::Regex;
use std::collections::HashSet;
use std::sync::LazyLock;

static ROOT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"(?:"(?:directory|cwd)"[ \t]*:[ \t]*"(/home/[a-zA-Z0-9_./\[\]-]+)"|"#,
        r"\broot folder:[ \t]+(/home/[a-zA-Z0-9_./\[\]-]+)",
        r"\s+Is directory a git repo:)"
    ))
    .expect("explicit workspace location")
});

fn workspace_name(name: &str, lex: &Lexicon) -> bool {
    (4..=63).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name.bytes().any(|b| b.is_ascii_lowercase())
        && lex.classify(name) == PartClass::Unknown
        && !matches!(
            name.to_ascii_lowercase().as_str(),
            "desktop"
                | "documents"
                | "downloads"
                | "library"
                | "onedrive"
                | "pictures"
                | "public"
                | "workspace"
                | "projects"
                | "repositories"
        )
}

// A project named in prose is independently corroborated by an exact
// checkout directory under a user or service home in this same input.
// A bare "Project: …" still goes to discovery. Require a private label
// or a deployment relation to auto-mask the reference. Do not broadcast
// a document-wide value rule or expose the contents of the path.
fn project_mentions(text: &str, lex: &Lexicon, out: &mut Vec<Candidate>) {
    static PATH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?:^|[\s\x22\x27\x60(])(/(?:home/[a-zA-Z0-9_.-]+|srv|opt)/",
            r"([a-z][a-z0-9-]{3,39})/(?:deploy|config|src|manifests|charts|infra)/[a-zA-Z0-9_./-]+)"
        ))
        .expect("checkout path")
    });
    static REF: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i:\b(?:внутренний|закрытый|приватный|internal|private)[ \t]+(?:проект|project))",
            r"(?:[ \t]*[:=][ \t]*|[ \t]+)([a-z][a-z0-9-]{3,39})\b",
            r"|(?i:\b(?:проект|project))[ \t]+([a-z][a-z0-9-]{3,39})",
            r"(?i:[ \t]+(?:(?:разв[её]рнут (?:на|в)|deployed (?:on|to))[ \t]+[a-z0-9-]",
            r"|(?:и |and )?(?:узел|сервер|host|server)[ \t]+[a-z0-9-]{1,63}\.[a-z0-9-]{2,63}\b))"
        ))
        .expect("project reference")
    });
    static OPEN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(?:публичный|открытый|пример|public|open[- ]source|example|sample)\b")
            .expect("public project example")
    });
    if !["проект", "Проект", "project", "Project"]
        .iter()
        .any(|w| text.contains(w))
    {
        return;
    }
    let mut checkouts = HashSet::new();
    for path in PATH.captures_iter(text) {
        let name = path.get(2).unwrap().as_str();
        if !name.ends_with('-')
            && lex.classify(name) == PartClass::Unknown
            && !matches!(name, "sample" | "demo" | "example" | "default" | "test")
            && !reviewed_directory(lex, &path[1], '/')
            && kaponir_core::rules::unambiguous_path(&path[1], '/')
        {
            checkouts.insert(name);
        }
    }
    if !checkouts.is_empty() {
        for row in REF.captures_iter(text) {
            let name = row.get(1).or_else(|| row.get(2)).unwrap();
            let start = kaponir_core::engine::ceil_boundary(text, name.start().saturating_sub(144));
            let clause = text[start..name.start()]
                .rsplit([';', '\n'])
                .next()
                .unwrap();
            if checkouts.contains(name.as_str())
                && !OPEN.is_match(clause)
                && text[name.end()..]
                    .chars()
                    .next()
                    .is_none_or(|c| c.is_whitespace() || ",:;)".contains(c))
            {
                out.push(
                    Candidate::new(name.start(), name.end(), "PROJ", Category::Infra, ID, 0.94)
                        .with_evidence("project-checkout", 0.0),
                );
            }
        }
    }
}

pub(super) fn analyze(text: &str, lex: &Lexicon, out: &mut Vec<Candidate>) {
    if text.contains("/home/") || text.contains("/srv/") || text.contains("/opt/") {
        project_mentions(text, lex, out);
    }
    if !text.contains("/home/")
        || !(text.contains("\"cwd\"")
            || text.contains("\"directory\"")
            || text.contains("root folder:"))
    {
        return;
    }
    for row in ROOT.captures_iter(text) {
        let root = row.get(1).or_else(|| row.get(2)).unwrap();
        let path = root.as_str().trim_end_matches('/');
        if root.len() > 1024
            || !kaponir_core::rules::unambiguous_path(root.as_str(), '/')
            || reviewed_directory(lex, root.as_str(), '/')
            || path.split('/').any(|s| {
                matches!(
                    s,
                    ".config"
                        | ".cache"
                        | ".git"
                        | ".local"
                        | "vendor"
                        | "node_modules"
                        | "target"
                        | ".cargo"
                        | "registry"
                )
            })
        {
            continue;
        }
        let Some((owner, rest)) = path.strip_prefix("/home/").and_then(|p| p.split_once('/'))
        else {
            continue;
        };
        let Some((account, _)) = rest.split_once('/') else {
            continue;
        };
        if owner.is_empty() || account.is_empty() {
            continue;
        }
        // A realm user is stored as /home/<realm>/<initial>.<surname>/.
        // A complete component is required. Leave file extensions alone.
        if dotted_account(account) {
            let start = root.start() + path.len() - rest.len();
            out.push(
                Candidate::new(
                    start,
                    start + account.len(),
                    "USER",
                    Category::Identity,
                    ID,
                    0.94,
                )
                .with_evidence("workspace-account", 0.0),
            );
        }
        let name = path.rsplit('/').next().unwrap();
        // Require either a mixed-case project name, or a structured name.
        let short_repo = row.get(2).is_some()
            && (3..=6).contains(&name.len())
            && name.bytes().all(|c| c.is_ascii_uppercase())
            && lex.classify(name) == PartClass::Unknown
            && !matches!(name, "TMP" | "HOME" | "USER" | "SDK" | "SRC");
        if short_repo
            || (name.bytes().any(|b| b.is_ascii_uppercase()) || name.contains(['-', '_']))
                && workspace_name(name, lex)
        {
            let end = root.start() + path.len();
            out.push(
                Candidate::new(end - name.len(), end, "PROJ", Category::Infra, ID, 0.93)
                    .with_evidence("workspace-root", 0.0),
            );
        }
    }
}
