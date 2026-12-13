//! Adjacent manifests or file counts under the same directory provide
//! stronger evidence than a package name in a single arbitrary path.
use super::{ID, reviewed_directory};
use kaponir_core::{Candidate, Category, Lexicon, PartClass};

#[derive(PartialEq)]
enum Kind {
    Manifest,
    Counts,
}

struct Row<'a> {
    kind: Kind,
    parent: &'a str,
    name: &'a str,
    start: usize,
}

fn row<'a>(line: &'a str, start: usize, lex: &Lexicon) -> Option<Row<'a>> {
    let line = line.trim_end();
    let (kind, path) = if let Some(path) = line.strip_suffix("/Cargo.toml") {
        (Kind::Manifest, path)
    } else {
        let (path, counts) = line.split_once("/ ")?;
        let counts = counts.trim_start().strip_prefix("files=")?;
        let (files, lines) = counts.split_once(" lines=")?;
        if files.parse::<u32>().is_err() || lines.parse::<u64>().is_err() {
            return None;
        }
        (Kind::Counts, path)
    };
    let (parent, name) = path.rsplit_once('/')?;
    let parent = parent.trim_start();
    if name.is_empty()
        || parent.is_empty()
        || parent.contains([':', '?', '=', '#', '\\'])
        || path.trim_start().contains(char::is_whitespace)
        || !kaponir_core::rules::unambiguous_path(
            path.trim_start()
                .strip_prefix("./")
                .unwrap_or(path.trim_start()),
            '/',
        )
        || parent.split('/').any(|d| {
            matches!(
                d,
                ".cargo" | "registry" | "vendor" | "node_modules" | "target" | ".cache" | ".git"
            )
        })
        || reviewed_directory(lex, line.trim_start(), '/')
    {
        return None;
    }
    Some(Row {
        kind,
        parent,
        name,
        start: start + path.len() - name.len(),
    })
}

fn emit(row: &Row<'_>, lex: &Lexicon, out: &mut Vec<Candidate>) {
    let Some((owner, _)) = row.name.split_once('-') else {
        return;
    };
    if row.name.len() > 64
        || owner.len() < 3
        || !owner.starts_with(|c: char| c.is_ascii_lowercase())
        || lex.classify(owner) != PartClass::Unknown
        || row.name.split('-').any(|p| {
            p.is_empty()
                || !p
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
    {
        return;
    }
    let (base, suffix) = row.name.rsplit_once('-').unwrap();
    // Language and version suffixes can still be useful to the recipient.
    let name = if matches!(suffix, "ru" | "en" | "fr" | "de" | "es" | "ja" | "zh")
        || suffix.len() >= 2
            && suffix.as_bytes()[0].is_ascii_lowercase()
            && suffix.as_bytes()[1..].iter().all(u8::is_ascii_digit)
    {
        base
    } else {
        row.name
    };
    let source = match row.kind {
        Kind::Manifest => "workspace-manifests",
        Kind::Counts => "workspace-file-counts",
    };
    out.push(
        Candidate::new(
            row.start,
            row.start + name.len(),
            "PATH",
            Category::Infra,
            ID,
            0.91,
        )
        .with_evidence(source, 0.0),
    );
}

pub(super) fn analyze(text: &str, lex: &Lexicon, out: &mut Vec<Candidate>) {
    if !(text.contains("/Cargo.toml") || text.contains("files=") && text.contains(" lines=")) {
        return;
    }
    let mut offset = 0;
    let mut previous = None::<Row<'_>>;
    let mut emitted = false;
    for line in text.split_inclusive('\n') {
        let current = row(line, offset, lex);
        offset += line.len();
        if let (Some(a), Some(b)) = (&previous, &current)
            && a.kind == b.kind
            && a.parent == b.parent
            && a.name != b.name
        {
            if !emitted {
                emit(a, lex, out);
            }
            emit(b, lex, out);
            emitted = true;
        } else {
            emitted = false;
        }
        previous = current;
    }
}
