//! Identify artifacts through their role in a repository or report.
//! Common script names and isolated Markdown files carry no such evidence.
use super::operations::{emit, generic, permitted};
use kaponir_core::{Candidate, Lexicon, PartClass};
use regex::Regex;
use std::sync::LazyLock;

fn workers(text: &str, lex: &Lexicon, out: &mut Vec<Candidate>) {
    // Two adjacent files in a script inventory share a non-public package
    // prefix and one of them is the worker entry point.
    static SCRIPT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^[ \t]*(([a-z][a-z0-9]{2,30})_([a-z][a-z0-9_]{2,40})\.py)[ \t]*\r?$")
            .unwrap()
    });
    let mut previous = None;
    for row in SCRIPT.captures_iter(text) {
        let all = row.get(0).unwrap();
        let name = row.get(1).unwrap();
        if let Some((last, prev, owner, role)) = previous
            && last == all.start()
            && owner == &row[2]
            && role != &row[3]
            && (role == "worker" || &row[3] == "worker")
            && !generic(owner)
            && lex.classify(owner) == PartClass::Unknown
            && !lex.excludes_filename(name.as_str())
        {
            emit(out, prev, "PATH", "package-worker");
            emit(out, name, "PATH", "package-worker");
        }
        previous = Some((
            all.end() + 1,
            name,
            row.get(2).unwrap().as_str(),
            row.get(3).unwrap().as_str(),
        ));
    }
}

fn reports(text: &str, lex: &Lexicon, out: &mut Vec<Candidate>) {
    static DATED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\x60([A-Z][A-Z0-9_]+_20[0-9]{2}-[01][0-9]-[0-3][0-9]\.md)\x60").unwrap()
    });
    static SERIES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"\b([A-Z][A-Z0-9_]+_RESULTS)\.json(?:/|[\x60, \t]+)[A-Z][A-Z0-9_]+_RESULTS\.json\b",
        )
        .unwrap()
    });
    static CHECKOUT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?m)^(/home/[a-zA-Z0-9_.-]+/[a-zA-Z0-9_.-]+/[\p{L}\p{N}_./-]+/",
            r"(docs/(?:CONTROL|AUDIT|SECURITY|PRIVATE)_[A-Z0-9_]+\.md)):\r?\n[ \t]+Line [0-9]+:"
        ))
        .unwrap()
    });
    if text.contains("_RESULTS.json") && text.contains("docs/") {
        for cap in DATED.captures_iter(text) {
            if permitted(lex, &cap[1]) {
                emit(out, cap.get(1).unwrap(), "PATH", "dated-project-report");
            }
        }
        if text.contains(".git") && text.contains("reports") {
            for cap in SERIES.captures_iter(text) {
                if !lex.excludes_filename(&format!("{}.json", &cap[1])) {
                    emit(out, cap.get(1).unwrap(), "PATH", "project-results");
                }
            }
        }
    }
    if text.contains("/docs/") && text.contains(".md:") {
        for row in CHECKOUT.captures_iter(text) {
            if permitted(lex, &row[1]) {
                emit(out, row.get(2).unwrap(), "PATH", "checkout-report");
            }
        }
    }
}

pub(super) fn analyze(text: &str, lex: &Lexicon, out: &mut Vec<Candidate>) {
    static PLUGIN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i:\bplugin path:)[ \t]+\x60(\./([a-z][a-z0-9-]{3,48})\.js)\x60").unwrap()
    });
    static REFS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"(/tmp/[a-zA-Z0-9_\[\]-]+/([a-z0-9-]+-refs)\.txt)[:;][^\r\n]{1,100}\btag\b[^\r\n]{0,50}\b[0-9a-f]{7,40}\b"
    ).unwrap()
    });
    static CONFIG: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\x60(~/\.config/([a-z][a-z0-9-]{3,48}))\x60[^\r\n]{0,100}\x60vault\.key\x60")
            .unwrap()
    });
    if text.contains("_worker.py") && text.contains('\n') {
        workers(text, lex, out);
    }
    if text.contains(".md") || text.contains("_RESULTS.json") {
        reports(text, lex, out);
    }
    if text.contains("plugin path:") || text.contains("Plugin path:") {
        for cap in PLUGIN.captures_iter(text) {
            if permitted(lex, &cap[1]) && cap[2].contains('-') && !generic(&cap[2]) {
                emit(out, cap.get(2).unwrap(), "PATH", "relative-plugin");
            }
        }
    }
    if text.contains("-refs.txt") {
        for cap in REFS.captures_iter(text) {
            if permitted(lex, &cap[1]) && !generic(&cap[2]) {
                emit(out, cap.get(2).unwrap(), "PATH", "deployment-git-refs");
            }
        }
    }
    if text.contains("vault.key") && text.contains("~/.config/") {
        for cap in CONFIG.captures_iter(text) {
            if permitted(lex, &cap[1])
                && lex.classify(&cap[2]) == PartClass::Unknown
                && !generic(&cap[2])
            {
                emit(out, cap.get(2).unwrap(), "PROJ", "vault-config-owner");
            }
        }
    }
}
