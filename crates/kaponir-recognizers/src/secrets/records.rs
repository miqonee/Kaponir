//! An endpoint, login and complex value on three consecutive whole lines.
//! Avoid global changes to entropy thresholds for ordinary prose and logs.
use super::{ID, PASSWORD_SPECIALS};
use kaponir_core::{Candidate, Category};
use regex::Regex;
use std::sync::LazyLock;

static ROWS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?m)^[ \t]*(?:([0-9]{1,8}):[ \t]+)?(https?://[^\r\n]{1,512})\r?\n",
        r"[ \t]*(?:([0-9]{1,8}):[ \t]+)?([a-zA-Z][a-zA-Z0-9_.-]{1,47})[ \t]*\r?\n",
        r"[ \t]*(?:([0-9]{1,8}):[ \t]+)?([!-~]{8,128})[ \t]*\r?$"
    ))
    .expect("three-line credentials")
});

fn endpoint(t: &str) -> bool {
    let Some((_, raw)) = t.split_once("://") else {
        return false;
    };
    // A previous revision can contain a locally substituted hostname.
    let restored = raw
        .trim_end()
        .replace(" [KNOWN] ", "redacted")
        .replace("[KNOWN]", "redacted");
    let body = restored.trim();
    if body.chars().any(char::is_whitespace) || body.contains(['"', '\\', '<', '>']) {
        return false;
    }
    let host_port = body.split(['/', '?', '#']).next().unwrap_or_default();
    let host = match host_port.rsplit_once(':') {
        Some((host, port)) if port.parse::<u16>().is_ok_and(|x| x > 0) => host,
        Some(_) => return false,
        None => host_port,
    };
    host.len() <= 253
        && host.contains('.')
        && host.split('.').all(|p| {
            (1..=63).contains(&p.len())
                && !p.starts_with('-')
                && !p.ends_with('-')
                && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

// This only qualifies the extra three-line inference. Never exempt a
// login, status or URL globally, or suppress an independent secret match.
fn looks_like_caption(before: &str, url: &str, login: &str, value: &str) -> bool {
    if !value.ends_with(['!', '?']) {
        return false;
    }
    let title = before
        .strip_suffix('\n')
        .and_then(|t| t.rsplit('\n').next())
        .filter(|t| t.len() <= 128)
        .unwrap_or_default()
        .trim()
        .trim_start_matches('#')
        .trim()
        .trim_end_matches(':')
        .to_lowercase();
    if matches!(
        title.as_str(),
        "user credentials"
            | "credentials"
            | "account credentials"
            | "login details"
            | "учетные данные"
            | "учётные данные"
            | "данные для входа"
            | "логин и пароль"
    ) {
        return false;
    }
    let ordinary_heading = login.bytes().next().is_some_and(|b| b.is_ascii_uppercase())
        && login.bytes().skip(1).all(|b| b.is_ascii_lowercase())
        || matches!(
            login,
            "release" | "manual" | "project" | "readme" | "guide" | "chapter" | "docs"
        );
    if ordinary_heading && super::class_transitions(value) <= 3 {
        return true;
    }
    let Some(at) = value.find(|c: char| c.is_ascii_digit()) else {
        return false;
    };
    let (stem, digits) = value[..value.len() - 1].split_at(at);
    if !(1..=6).contains(&digits.len()) || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let heading = login.to_ascii_lowercase();
    let stem = stem.to_ascii_lowercase();
    let documentation = url
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .split_once("://")
        .and_then(|(_, s)| s.split_once('/'))
        .is_some_and(|(_, path)| {
            matches!(
                path.trim_end_matches('/').rsplit('/').next(),
                Some("docs" | "manual" | "guide" | "documentation" | "reference" | "releases")
            )
        });
    if documentation
        && matches!(
            heading.as_str(),
            "reference" | "guide" | "manual" | "release" | "docs" | "chapter"
        )
        && matches!(
            stem.as_str(),
            "changelog" | "version" | "build" | "chapter" | "release"
        )
    {
        return true;
    }
    // A tool status also needs an explicit example heading and a component name.
    title
        .split_whitespace()
        .any(|w| matches!(w, "public" | "sample" | "example" | "пример" | "демо"))
        && title.split_whitespace().any(|w| {
            matches!(
                w,
                "tool" | "output" | "guide" | "log" | "manual" | "вывод" | "инструмента"
            )
        })
        && heading.split(['-', '_']).any(|w| {
            matches!(
                w,
                "worker" | "job" | "client" | "server" | "module" | "task" | "utility"
            )
        })
        && matches!(
            stem.as_str(),
            "retrying" | "skipped" | "succeeded" | "failed" | "completed" | "attempts"
        )
}

pub(super) fn analyze(text: &str, out: &mut Vec<Candidate>) {
    if !text.contains("://") || !text.contains('\n') {
        return;
    }
    for record in ROWS.captures_iter(text) {
        let index = |i| record.get(i).and_then(|v| v.as_str().parse::<u32>().ok());
        match (index(1), index(3), index(5)) {
            (None, None, None) => {}
            (Some(a), Some(b), Some(c)) if b == a + 1 && c == b + 1 => {}
            _ => continue,
        }
        let login = record.get(4).unwrap();
        let secret = record.get(6).unwrap();
        let s = secret.as_str();
        if !s.bytes().any(|b| b.is_ascii_uppercase())
            || !s.bytes().any(|b| b.is_ascii_lowercase())
            || !s.bytes().any(|b| b.is_ascii_digit())
            || !s.contains(|c| PASSWORD_SPECIALS.contains(c))
            || s.contains(['<', '>', '"', '\'', '\x60'])
            || s.starts_with(['-', '$'])
            || s.contains("://")
            || crate::is_placeholder(s)
            || !endpoint(&record[2])
            || looks_like_caption(
                &text[..record.get(0).unwrap().start()],
                &record[2],
                login.as_str(),
                s,
            )
        {
            continue;
        }
        out.push(
            Candidate::new(
                secret.start(),
                secret.end(),
                "SECRET",
                Category::Credential,
                ID,
                0.97,
            )
            .hard()
            .with_evidence("endpoint-login-password", 1.2),
        );
        if !matches!(
            login.as_str(),
            "username" | "login" | "user" | "your-username" | "example" | "placeholder"
        ) && !crate::is_placeholder(login.as_str())
        {
            out.push(
                Candidate::new(
                    login.start(),
                    login.end(),
                    "USER",
                    Category::Identity,
                    ID,
                    0.90,
                )
                .with_evidence("endpoint-login", 0.0),
            );
        }
    }
}
