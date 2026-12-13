//! Evidence from a command, an editor or a deployment inventory. Do not
//! classify every mention of a generated filename as a private project.
use super::{ID, reviewed_directory};
use kaponir_core::{Candidate, Category, Lexicon};
use regex::{Match, Regex};
use std::sync::LazyLock;

pub(super) fn emit(out: &mut Vec<Candidate>, m: Match<'_>, kind: &str, why: &str) {
    out.push(
        Candidate::new(m.start(), m.end(), kind, Category::Infra, ID, 0.93).with_evidence(why, 0.0),
    );
}

pub(super) fn permitted(lex: &Lexicon, s: &str) -> bool {
    let path = s.strip_prefix("./").unwrap_or(s);
    kaponir_core::rules::unambiguous_path(path, '/')
        && !reviewed_directory(lex, path, '/')
        && !lex.excludes_filename(path.rsplit('/').next().unwrap_or_default())
}

fn terminator(t: &str) -> bool {
    let tail = t.strip_prefix('\\').unwrap_or(t);
    tail.chars()
        .next()
        .is_none_or(|c| c.is_whitespace() || "\"'\x60),;]}".contains(c))
        || tail.starts_with('n') && t.starts_with('\\')
}

fn chunks(text: &str, lex: &Lexicon, out: &mut Vec<Candidate>) {
    static CHUNK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)(?:^|[ \t])(chunks/(chunk-[A-Z0-9]{8})\.js)").unwrap());
    static LOOP: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?:^|[; \t]|\\n)for[ \t]+[a-zA-Z_]\w*[ \t]+in$").unwrap());
    // Consecutive distinct relative paths on their own lines, or the
    // actual list in a shell for-loop. No matches inside remote URLs.
    let mut previous = None::<(usize, Match<'_>)>;
    let mut emitted = false;
    let mut public = false;
    for row in CHUNK.captures_iter(text) {
        let full = row.get(1).unwrap();
        if !permitted(lex, full.as_str()) {
            continue;
        }
        let a = full.start();
        let z = full.end();
        let before = &text[..a];
        let after = &text[z..];
        let at_start = before.trim_end_matches([' ', '\t']).ends_with('\n')
            || before.trim_end_matches([' ', '\t']).is_empty();
        let at_end = after.trim_start_matches([' ', '\t', '\r']);
        if at_start && (at_end.is_empty() || at_end.starts_with('\n')) {
            if let Some((last, prev)) = previous
                && prev.as_str() != full.as_str()
                && text[last..a].trim().is_empty()
                && text[last..a].bytes().filter(|b| *b == b'\n').count() == 1
            {
                if !public {
                    if !emitted {
                        emit(out, prev, "PATH", "build-file-list");
                    }
                    emit(out, full, "PATH", "build-file-list");
                }
                emitted = true;
            } else {
                public = crate::example_heading(text, a);
                emitted = false;
            }
            previous = Some((z, full));
        } else if terminator(after) && !crate::example_heading(text, a) {
            let from = kaponir_core::engine::ceil_boundary(text, a.saturating_sub(2048));
            let prefix = text[from..a].rsplit([';', '\n']).next().unwrap();
            let mut head = prefix.trim_end();
            while let Some((p, file)) = head.rsplit_once([' ', '\t']) {
                if !file.starts_with("chunks/") || !file.ends_with(".js") {
                    break;
                }
                head = p.trim_end();
            }
            if (LOOP.is_match(head) || (head == "in" && after.starts_with("; do")))
                && (head.len() < prefix.trim_end().len()
                    || after.trim_start().starts_with("chunks/"))
            {
                emit(out, row.get(2).unwrap(), "PATH", "build-file-loop");
            }
        }
    }
}

fn local_scripts(text: &str, lex: &Lexicon, out: &mut Vec<Candidate>) {
    static EXEC: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?:^|[ ;\t\n]|\\n)node[ \t]+(/tmp/([a-z][a-z0-9_-]{2,31})\.js)[ \t]+\\?"\$[A-Za-z0-9_]+\\?""#).unwrap()
    });
    static PLUGIN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"((?:~|(?:/home/|\[USER\]/)[a-zA-Z0-9_./\[\]-]+)/\.config/[a-zA-Z0-9_.\[\]-]+/",
            r"(?:plugins?|hooks?)/(?:(?:([a-z][a-z0-9_-]{2,62})|\[[A-Z]+\])/)?",
            r"(?:([a-z][a-z0-9_-]{2,62})|\[[A-Z]+\])\.js)"
        ))
        .unwrap()
    });
    static DIR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"((?:~|(?:/home/|\[USER\]/)[a-zA-Z0-9_./\[\]-]+)/\.config/[a-zA-Z0-9_.\[\]-]+/plugins?/([a-z][a-z0-9_-]{2,62})/)").unwrap()
    });
    static SHELL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?m)^[ \t]*((?:\./|/home/[A-Za-z0-9_.\[\]-]+/(?:[A-Za-z0-9_.\[\]-]+/){2,10})",
            r"([a-z][a-z0-9]{3,30}_[a-z][a-z0-9_]{3,30})\.sh)(?:[ \t]+([\pL0-9_-]+)|[ \t]*\r?$)"
        ))
        .expect("local shell entry point")
    });
    if text.contains(".sh") && text.contains('_') {
        for cap in SHELL.captures_iter(text) {
            let path = cap.get(1).unwrap();
            let name = cap.get(2).unwrap();
            if generic(name.as_str())
                || !permitted(lex, path.as_str())
                || crate::example_heading(text, path.start())
                || ["setup_", "build_", "install_", "run_tests"]
                    .iter()
                    .any(|s| name.as_str().starts_with(s))
            {
                continue;
            }
            let from = kaponir_core::engine::ceil_boundary(text, path.start().saturating_sub(640));
            let prefix = &text[from..path.start()];
            let run = cap.get(3).is_some_and(|arg| {
                arg.as_str().contains(['-', '_'])
                    && (prefix
                        .rsplit_once("\x60\x60\x60")
                        .is_some_and(|(_, block)| {
                            block.starts_with("bash\n") || block.starts_with("bash\r\n")
                        })
                        || prefix.lines().any(|line| {
                            line.trim().starts_with("bash -n ") && line.contains(name.as_str())
                        }))
            });
            let listed = prefix.lines().any(|line| {
                let mut fields = line.split_ascii_whitespace().rev();
                fields.next().and_then(|s| s.strip_suffix(".sh")) == Some(name.as_str())
                    && fields.next().is_some_and(|s| {
                        s.split_once(':').is_some_and(|(h, m)| {
                            h.len() == 2
                                && m.len() == 2
                                && h.parse::<u8>().is_ok_and(|v| v < 24)
                                && m.parse::<u8>().is_ok_and(|v| v < 60)
                        })
                    })
            });
            if run || listed || path.as_str().starts_with("/home/") {
                emit(out, name, "PATH", "local-shell-entry");
            }
        }
    }
    if text.contains("/tmp/") && text.contains("node") {
        for row in EXEC.captures_iter(text) {
            let file = row.get(1).unwrap();
            if permitted(lex, file.as_str())
                && !generic(&row[2])
                && !crate::example_heading(text, file.start())
            {
                emit(out, file, "PATH", "node-temp-exec");
            }
        }
    }
    if text.contains("/.config/") && (text.contains("/plugin") || text.contains("/hook")) {
        for re in [&*PLUGIN, &*DIR] {
            for row in re.captures_iter(text) {
                let path = row.get(1).unwrap();
                if permitted(lex, path.as_str()) && terminator(&text[path.end()..]) {
                    for name in row.iter().skip(2).flatten() {
                        if name.as_str().contains('-') && !generic(name.as_str()) {
                            emit(out, name, "PATH", "local-plugin");
                        }
                    }
                }
            }
        }
    }
}

pub(super) fn generic(name: &str) -> bool {
    name.split(['-', '_']).any(|p| {
        matches!(
            p,
            "test"
                | "demo"
                | "hello"
                | "example"
                | "sample"
                | "default"
                | "script"
                | "index"
                | "public"
        )
    })
}

fn deployment(text: &str, lex: &Lexicon, out: &mut Vec<Candidate>) {
    static HELM: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^[ \t]*[-*][ \t]+\x60(\.helm/(?:templates/[a-zA-Z0-9_-]+\.(?:ya?ml|tpl)|values\.ya?ml))\x60:[ \t]+\S").unwrap()
    });
    static MANIFEST: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^[ \t]*(?:\./)?((argocd-apps/(dev|stage|prod|uat|test|qa)-[a-z0-9-]+)/[a-z0-9-]+-([a-z]+)\.ya?ml)[ \t]*\r?$").unwrap()
    });
    static JOB: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^[ \t]*[-*][ \t]+\x60(/tmp/[a-zA-Z0-9_\[\]-]+/([a-z0-9-]+-job)\.ya?ml)\x60:[ \t]+\S").unwrap()
    });
    static SNAPSHOT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(/data/([a-z0-9][-a-z0-9]{3,60}-(?:master|control-plane))-\d+/snapshot_\d{4}-\d\d-\d\d_[0-9:-]+\.db(?:\.gz)?)").unwrap()
    });
    if text.contains(".helm/") && text.matches(".helm/").nth(1).is_some() {
        for row in HELM.captures_iter(text) {
            // Batch templates carry a more specific PROJ slot in kubernetes::Backups.
            let stem = row[1].rsplit_once('.').unwrap().0;
            if ![
                "-backup-job",
                "-backup-cronjob",
                "-restore-job",
                "-restore-cronjob",
            ]
            .iter()
            .any(|s| stem.ends_with(s))
                && permitted(lex, &row[1])
            {
                emit(out, row.get(1).unwrap(), "PATH", "helm-inventory");
            }
        }
    }
    if text.contains("argocd-apps/") {
        for row in MANIFEST.captures_iter(text) {
            if row[3] == row[4] && permitted(lex, &row[1]) {
                emit(out, row.get(2).unwrap(), "PATH", "gitops-environment");
            }
        }
    }
    if text.contains("-job.y") && text.contains("/tmp/") {
        for row in JOB.captures_iter(text) {
            if permitted(lex, &row[1]) {
                emit(out, row.get(2).unwrap(), "PATH", "job-manifest");
            }
        }
    }
    if text.contains("/snapshot_") {
        for row in SNAPSHOT.captures_iter(text) {
            if permitted(lex, &row[1]) && terminator(&text[row.get(1).unwrap().end()..]) {
                emit(out, row.get(2).unwrap(), "PATH", "snapshot-node");
            }
        }
    }
}

pub(super) fn analyze(text: &str, lex: &Lexicon, out: &mut Vec<Candidate>) {
    if text.contains("chunks/chunk-") {
        chunks(text, lex, out);
    }
    if text.contains(".js") || text.contains("/plugin") || text.contains(".sh") {
        local_scripts(text, lex, out);
    }
    deployment(text, lex, out);
    project_files(text, lex, out);
    manifests(text, lex, out);
}

fn project_files(text: &str, lex: &Lexicon, out: &mut Vec<Candidate>) {
    static CRATE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?:^|[ \t])((?:crates|\[PATH\]|ANON_PATH_[0-9]+)/",
            r"([a-z][a-z0-9]{2,30}-[a-z][a-z0-9-]{2,31})/src(?:/[a-z0-9_/]+\.rs)?)"
        ))
        .unwrap()
    });
    static BACKUP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(/\.config/[a-zA-Z0-9_\[\]-]+/([a-z][a-z0-9_-]*\.json\.bak)-20[0-9]{12}):[0-9]+:",
        )
        .unwrap()
    });
    static RUN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i:\blogs?[^\r\n\x60]{0,40})\x60(/tmp/[a-z0-9-]+/(run-[0-9]{10})/)\x60")
            .unwrap()
    });
    static DOWNLOAD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r#"(?:\b|\\n)curl[ \t][^\r\n;|]{0,150}[ \t]-o[ \t]+main\.js[ \t]+\\?"https://[a-zA-Z0-9.\[\]-]+/main-([A-Z0-9]{8})\.js\\?""#
    ).unwrap()
    });
    if text.contains("/src") && text.contains("\"command\"") {
        for cap in CRATE.captures_iter(text) {
            let path = cap.get(1).unwrap();
            let from = kaponir_core::engine::ceil_boundary(text, path.start().saturating_sub(512));
            let prefix = &text[from..path.start()];
            if prefix
                .rsplit_once("\"command\"")
                .is_some_and(|(_, command)| {
                    ["sed ", "grep ", "rg ", "cat ", "wc ", "find ", "ls "]
                        .iter()
                        .any(|s| command.contains(s))
                })
                && !prefix.ends_with("vendor/")
                && permitted(lex, path.as_str())
                && terminator(&text[path.end()..])
                && !generic(&cap[2])
            {
                emit(out, cap.get(2).unwrap(), "PATH", "checkout-command");
            }
        }
    }
    if text.contains(".json.bak-") {
        for cap in BACKUP.captures_iter(text) {
            if permitted(lex, &cap[1]) {
                emit(out, cap.get(2).unwrap(), "PATH", "config-backup");
            }
        }
    }
    if text.contains("/run-") && text.contains("/tmp/") {
        for cap in RUN.captures_iter(text) {
            if permitted(lex, &cap[1]) {
                emit(out, cap.get(2).unwrap(), "PATH", "temporary-run");
            }
        }
    }
    if text.contains("-o main.js") && text.contains("main-") && !lex.excludes_filename("main.js") {
        for cap in DOWNLOAD.captures_iter(text) {
            if !cap[0].contains("example.") && !cap[0].contains("github.com") {
                emit(out, cap.get(1).unwrap(), "PATH", "build-main-download");
            }
        }
    }
}

fn manifests(text: &str, lex: &Lexicon, out: &mut Vec<Candidate>) {
    static LOCAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?m)(?:^[ \t]*(?:M|A|\?\?)[ \t]+[a-z][a-z0-9_-]*",
            r"|\.safe_load\(open\(\\?[\x22\x27]/home/[A-Za-z0-9_./ \[\]-]+)",
            r"(/\.local/values\.ya?ml)(?:[ \t]*\r?$|\\?[\x22\x27])"
        ))
        .unwrap()
    });
    static BENCH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(/home/[a-zA-Z0-9._/\[\]-]+/([a-zA-Z0-9_-]+-benchmark)/fixtures/[a-zA-Z0-9._/-]+)",
        )
        .unwrap()
    });
    static REPO: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"\brepo:[ \t]*\x60s3:https://[a-zA-Z0-9.\[\]-]+/[a-zA-Z0-9_\[\]-]+-backup/([a-z0-9-]+)\x60; repo ID \x60[0-9a-f]{8,64}\x60"
    ).unwrap()
    });
    static HOME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\x60((/home/[a-z][a-z0-9_.-]+)/backup)\x60").unwrap());
    static CERT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"(?m)^cert files:[ \t]+(/tmp/[a-zA-Z0-9_-]+(/[a-z0-9-]+-tls\.[a-zA-Z0-9]{6,12}))[ \t]*\r?$"
    ).unwrap()
    });
    static CA: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(/usr/local/share/ca-certificates/([a-z0-9-]+-root\.crt))[\x22\x27]").unwrap()
    });
    if text.contains("/.local/values.") {
        for row in LOCAL.captures_iter(text) {
            if permitted(lex, &row[1]) {
                emit(out, row.get(1).unwrap(), "PATH", "checkout-local-values");
            }
        }
    }
    if text.contains("-benchmark/fixtures/") {
        for row in BENCH.captures_iter(text) {
            if permitted(lex, &row[1]) && !generic(&row[2]) {
                emit(out, row.get(2).unwrap(), "PROJ", "benchmark-checkout");
            }
        }
    }
    if text.contains("repo ID") {
        for row in REPO.captures_iter(text) {
            emit(out, row.get(1).unwrap(), "PATH", "storage-repository-id");
        }
    }
    if text.contains("/home/")
        && text.contains("/backup")
        && (text.contains("S3") || text.contains("restic"))
    {
        for row in HOME.captures_iter(text) {
            if permitted(lex, &row[1]) {
                emit(out, row.get(2).unwrap(), "PATH", "backup-account-path");
            }
        }
    }
    if text.contains("cert files:") {
        for row in CERT.captures_iter(text) {
            if permitted(lex, &row[1]) {
                emit(out, row.get(2).unwrap(), "PATH", "temporary-certificate");
            }
        }
    }
    if text.contains("/ca-certificates/") {
        for row in CA.captures_iter(text) {
            if permitted(lex, &row[1]) && !generic(&row[2]) {
                emit(out, row.get(2).unwrap(), "PATH", "local-root-cert");
            }
        }
    }
}
