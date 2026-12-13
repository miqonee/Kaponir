//! Short revisions need a Git role. Reject plain hex data, dotted
//! software versions and dates outside deployment status records.
use super::emit;
use kaponir_core::Candidate;
use regex::{Match, Regex};
use std::sync::LazyLock;

fn oid(out: &mut Vec<Candidate>, m: Match<'_>) {
    if m.as_str().bytes().any(|b| b.is_ascii_alphabetic())
        && m.as_str().bytes().any(|b| b.is_ascii_digit())
    {
        emit(out, m, "ID", "short-git-revision");
    }
}

fn short_refs(text: &str, out: &mut Vec<Candidate>) {
    static SHORT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
        r#"(?m)(?:\b(?:[Cc]ommits?|[Rr]evision|merge of|container image for|git show)[ \t]+\x60?|"#,
        r#"^test[ \t]+"\$revision"[ \t]*=[ \t]*)([a-f0-9]{7,12})\b"#,
        r#"|(?i:\bобраза[ \t]+(?:[а-яё]+[ \t]+){0,2}из[ \t]+(?:коммита[ \t]+)?)\x60([a-f0-9]{7,12})\x60"#,
        r#"|^([a-f0-9]{7,12})[ \t]+[A-Z][a-z]+[ \t]+(?:request|branch|pull|issue)\b"#,
        r#"|^[ \t]+([a-f0-9]{7,12})\.\.([a-f0-9]{7,12})[ \t]+HEAD[ \t]+->[ \t]+\S"#,
        r#"|\x60([a-f0-9]{7,12})\x60[ \t]+20[0-9]{2}-\d\d-\d\d \d\d:\d\d [+-]\d{4}"#,
        r#"|\x60([a-f0-9]{7,12})[ \t]+(?:--[a-z-]+|(?:[a-z]+[ \t]+){1,4}(?:backup|restore))\x60"#
    )).expect("anchored commit reference")
    });
    static SNAPSHOT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\(snapshot ([0-9a-f]{8,12})\)|\brepo ID \x60([0-9a-f]{8,12})\x60").unwrap()
    });
    static REF: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\btag \x60refs/tags/(20[0-9]{6})\x60[ \t]+\(\x60[a-f0-9]{7,64}\x60").unwrap()
    });
    if text.contains("Revision")
        || text.contains("commit")
        || text.contains("Commit")
        || text.contains("HEAD")
        || text.contains(" request ")
        || text.contains("merge of")
        || text.contains("container image")
        || text.contains("образа ")
        || text.contains("Образа ")
        || text.contains("revision")
        || text.contains("snapshot")
        || text.contains("git show")
    {
        for row in SHORT.captures_iter(text) {
            for m in row.iter().skip(1).flatten() {
                if !text[m.end()..].starts_with(['-', '_']) {
                    oid(out, m);
                }
            }
        }
    }
    if text.contains("snapshot ") || text.contains("repo ID ") {
        for row in SNAPSHOT.captures_iter(text) {
            oid(out, row.get(1).or_else(|| row.get(2)).unwrap());
        }
    }
    if text.contains("refs/tags/") {
        for row in REF.captures_iter(text) {
            emit(out, row.get(1).unwrap(), "ID", "named-git-tag");
        }
    }
}

fn shared_origin(remote: &str) -> bool {
    static PUBLIC: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)(?:^|[@/])(?:github\.com|gitlab\.com|bitbucket\.org|",
            r"(?:[a-z0-9-]+\.)*example(?:\.[a-z]+)?)(?::[0-9]{1,5})?(?:/|$)"
        ))
        .expect("shared forge or example host")
    });
    PUBLIC.is_match(remote)
}

fn releases(text: &str, out: &mut Vec<Candidate>) {
    static REV: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?m)(?:^|[ \t])(?:\.helm[ \t]+v[0-9]+\.[0-9]+\.[0-9]+-(20[0-9]{6})",
            r"|manifests[ \t]+(20[0-9]{6})",
            r"|argocd-apps/[a-z-]+[ \t]+([a-z]+-[0-9]+\.[0-9]+\.[0-9]+-20[0-9]{6}))",
            r"[ \t]+(?:Synced|OutOfSync)[ \t]+(?:Healthy|Degraded|Progressing|Suspended|Missing)\b"
        ))
        .unwrap()
    });
    let checkout = text.split("ssh://git@").skip(1).any(|s| {
        s.split_once('/').is_some_and(|(host, _)| {
            !host.is_empty() && !host.contains(char::is_whitespace) && !shared_origin(host)
        })
    });
    for row in REV.captures_iter(text) {
        let m = row
            .get(1)
            .or_else(|| row.get(2))
            .or_else(|| row.get(3))
            .unwrap();
        let from = kaponir_core::engine::ceil_boundary(text, m.start().saturating_sub(400));
        let left = text[from..m.start()].rsplit('\n').next().unwrap();
        // Helm also accepts a repository URL without a .git suffix. In that
        // case require a compound project in a versioned checkout inventory.
        let chart_origin = left.split_once("-environment/").is_some_and(|(_, tail)| {
            let repo = tail.split_ascii_whitespace().next().unwrap_or_default();
            row.get(1).is_none() || repo.ends_with(".git") || (repo.contains('-') && checkout)
        });
        let apps = row.get(3).is_some() && (left.contains("ssh://") || checkout);
        if (chart_origin || apps) && !shared_origin(left) {
            emit(out, m, "PROJ", "gitops-target-revision");
        }
    }
}

fn checkout(text: &str, out: &mut Vec<Candidate>) {
    static REMOTE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
        r"\bssh://(?:git@)?([a-z0-9-]+\.([a-z][a-z0-9-]+)\.[a-z]{2,}|[a-zA-Z0-9.\[\]-]+):([0-9]{2,5})/",
        r"([a-z0-9-]+|\[[A-Z]+\])/([a-z0-9-]+|\[[A-Z]+\])/v[0-9]+/",
        r"([a-z0-9-]+-environment|(?:([a-z0-9-]+)|\[(?:PATH|PROJ)\])\[(?:PATH|PROJ)\])/([a-z0-9-]+)"
    )).expect("versioned environment checkout")
    });
    static ARGO: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r#"repoURL:[ \t]*['"]ssh://git@[a-zA-Z0-9.\[\]-]+:[0-9]{2,5}/[a-zA-Z\[\]0-9-]+/"#,
            r#"([a-z0-9-]+)/[A-Za-z0-9\[\]-]+/v[0-9]+/[a-z0-9-]+\.git['"]"#
        ))
        .unwrap()
    });
    if text.contains("targetRevision:") {
        for row in ARGO.captures_iter(text) {
            if !matches!(
                &row[1],
                "git" | "repos" | "public" | "example" | "sample" | "default"
            ) && !shared_origin(&row[0])
            {
                emit(out, row.get(1).unwrap(), "PATH", "gitops-owner");
            }
        }
    }
    for row in REMOTE.captures_iter(text) {
        let repo = row.get(8).unwrap();
        let tail = &text[repo.end()..];
        let tail = tail.strip_prefix(".git").unwrap_or(tail);
        if !tail
            .chars()
            .next()
            .is_none_or(|c| c.is_whitespace() || "'\x22\x60.,):".contains(c))
            || shared_origin(&row[1])
            || repo.as_str().starts_with('-')
            || repo.as_str().ends_with('-')
            || !row[3].parse::<u16>().is_ok_and(|n| n > 0)
        {
            continue;
        }
        if let Some(domain) = row.get(2) {
            emit(out, domain, "DOM", "versioned-repository");
        }
        if &row[3] != "22" && &row[3] != "443" {
            emit(out, row.get(3).unwrap(), "ID", "repository-port");
        }
        if !row[4].starts_with('[')
            && !matches!(&row[4], "git" | "projects" | "repos" | "public" | "example")
        {
            emit(out, row.get(4).unwrap(), "PROJ", "repository-owner");
        }
        if !row[5].starts_with('[')
            && !matches!(&row[5], "git" | "projects" | "repos" | "public" | "example")
        {
            emit(out, row.get(5).unwrap(), "PATH", "repository-team");
        }
        // Delivery already handles a complete git@ checkout on any forge.
        // Only infer these two fields for an abbreviated or redacted URI.
        if row[0].starts_with("ssh://git@") && !row[0].contains('[') {
            continue;
        }
        if let Some(group) = row.get(7) {
            emit(out, group, "PATH", "environment-group");
        }
        if !row[6].ends_with(']') {
            emit(out, row.get(6).unwrap(), "PATH", "environment-group");
        }
        if repo.as_str().contains('-') {
            emit(out, repo, "PROJ", "environment-repository");
        }
    }
}

pub(super) fn analyze(text: &str, out: &mut Vec<Candidate>) {
    short_refs(text, out);
    if text.contains("Synced") || text.contains("OutOfSync") {
        releases(text, out);
    }
    if text.contains("ssh://") && text.contains("/v") {
        checkout(text, out);
    }
}
