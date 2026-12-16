//! Домены, URL и email. Если в правилах указан `mycorp.ru`, то `git.mycorp.ru`
//! маскируется как `anon-sub-1.anon-dom-1`.

use kaponir_core::{AnalyzeCtx, Candidate, Category, Input, Lexicon, Recognizer};
use regex::Regex;
use std::net::IpAddr;

use crate::{
    Slot, char_after, char_before, is_ident, is_placeholder, key_kind_class, kind_for_key,
    push_slots,
};

const ID: &str = "web";
const CLUSTER_API: &str = "kubernetes.default.svc";

pub struct Web {
    url: Regex,
    host: Regex,
    email: Regex,
}

impl Default for Web {
    fn default() -> Self {
        Self::new()
    }
}

impl Web {
    pub fn new() -> Self {
        let label = r"[\p{L}\p{N}](?:[\p{L}\p{N}\-]{0,61}[\p{L}\p{N}])?";
        Self {
            url: Regex::new(r#"(?i)\b([a-z][a-z0-9+.\-]{1,15})://([^\s"'<>`]+)"#)
                .expect("valid regex"),
            host: Regex::new(&format!(r"{label}(?:\.{label})+")).expect("valid regex"),
            email: Regex::new(&format!(r"[\p{{L}}\p{{N}}._%+\-]+@({label}(?:\.{label})+)"))
                .expect("valid regex"),
        }
    }
}

fn overlaps(spans: &[(usize, usize)], a: usize, b: usize) -> bool {
    // Each list comes from one non-overlapping regex iterator. Mixing
    // e-mail and URL spans in one list would break the ordering here.
    let next = spans.partition_point(|&(_, end)| end <= a);
    spans.get(next).is_some_and(|&(start, _)| start < b)
}

// DNS labels cannot contain whitespace. Skip words with no dot before
// running the full Unicode label expression. Keep offsets in the original
// document so adjacent URL paths and surrounding punctuation work as before.
fn dotted_words(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut offset = 0;
    text.split_inclusive(char::is_whitespace)
        .filter_map(move |part| {
            let start = offset;
            offset += part.len();
            let token = part.trim_end();
            let dot = token.find('.')?;
            (dot + 1 < token.len()).then_some((start, token))
        })
}

fn hosts<'a>(pattern: &'a Regex, text: &'a str) -> impl Iterator<Item = (usize, usize)> + 'a {
    dotted_words(text).flat_map(move |(start, token)| {
        pattern
            .find_iter(token)
            .map(move |m| (start + m.start(), start + m.end()))
    })
}

fn email_matches<'a>(
    pattern: &'a Regex,
    text: &'a str,
) -> impl Iterator<Item = (usize, usize, usize)> + 'a {
    dotted_words(text)
        .filter(|(_, token)| token.contains('@'))
        .flat_map(move |(start, token)| {
            pattern.captures_iter(token).map(move |cap| {
                let m = cap.get(0).expect("match");
                let dom = cap.get(1).expect("domain");
                (start + m.start(), start + dom.start(), start + m.end())
            })
        })
}

/// Разбор хоста. Возвращает `false`, если строка не похожа на хост (нет известного TLD).
fn host(
    lex: &Lexicon,
    text: &str,
    hs: usize,
    he: usize,
    in_url: bool,
    out: &mut Vec<Candidate>,
) -> bool {
    let raw = &text[hs..he];
    if raw.parse::<IpAddr>().is_ok() {
        return true;
    }
    let lower = raw.to_lowercase();
    let mut labels: Vec<(usize, usize)> = Vec::new();
    let mut s = hs;
    for part in raw.split('.') {
        labels.push((s, s + part.len()));
        s += part.len() + 1;
    }
    let n = labels.len();
    let names: Vec<&str> = lower.split('.').collect();
    let join = |k: usize| names[n - k..].join(".");
    let sub = |kind, prior| Slot {
        kind,
        category: Category::Infra,
        prior,
        dns: true,
        recognizer: ID,
    };

    if let Some(corp_dom) = lex
        .corp_domains
        .iter()
        .filter(|d| lower == **d || lower.ends_with(&format!(".{d}")))
        .max_by_key(|d| d.len())
    {
        let corp_parts = corp_dom.split('.').filter(|s| !s.is_empty()).count();
        if n >= corp_parts && corp_parts >= 1 {
            let reg = n - corp_parts;
            let (a, _) = labels[reg];
            let b = he;
            out.push(
                Candidate::new(a, b, "DOM", Category::Infra, ID, 0.99)
                    .hard()
                    .dns()
                    .canonical(text[a..b].to_lowercase())
                    .with_evidence("corp-domain", 1.0),
            );
            for &(sa, sb) in &labels[..reg] {
                let seg_low = text[sa..sb].to_ascii_lowercase();
                if seg_low == "www" {
                    continue;
                }
                let before_len = out.len();
                push_slots(lex, text, sa, sb, &sub("SUB", 0.95), out);
                if out.len() == before_len {
                    out.push(
                        Candidate::new(sa, sb, "SUB", Category::Infra, ID, 0.92)
                            .dns()
                            .canonical(seg_low)
                            .with_evidence("corp-subdomain", 0.8),
                    );
                }
            }
            return true;
        }
    }

    // In-cluster default DNS name of the Kubernetes API, with no tenant or
    // custom namespace. Explicit corporate domains above retain precedence.
    if lower == CLUSTER_API && lex.internal_suffixes.contains("svc.cluster.local") {
        return true;
    }
    if let Some(k) = (1..=n)
        .rev()
        .find(|&k| lex.internal_suffixes.contains(&join(k)))
    {
        if n > k + 1 && private_dns_label(text, hs) {
            out.push(
                Candidate::new(hs, he, "HOST", Category::Infra, ID, 0.94)
                    .dns()
                    .canonical(lower)
                    .with_evidence("private-dns-name", 0.0),
            );
            return true;
        }
        for &(a, b) in &labels[..n - k] {
            push_slots(lex, text, a, b, &sub("HOST", 0.75), out);
        }
        return true;
    }
    let suffix_k = (1..n)
        .rev()
        .find(|&k| lex.suffixes.contains(&join(k)))
        .or_else(|| lex.tlds.contains(names[n - 1]).then_some(1));
    let Some(k) = suffix_k else {
        if in_url {
            for &(a, b) in &labels {
                push_slots(lex, text, a, b, &sub("HOST", 0.7), out);
            }
            return true;
        }
        return false;
    };
    if n <= k {
        return false;
    }
    if !in_url && n == 2 && k == 1 && lex.ambiguous_tlds.contains(names[1]) {
        return false;
    }
    let reg = n - k - 1;
    let registrable = join(k + 1);
    let public = lex.public_domains.contains(&registrable) || lex.public_domains.contains(&lower);
    if !public && reg > 0 && names[reg] != "example" && private_dns_label(text, hs) {
        out.push(
            Candidate::new(hs, he, "HOST", Category::Infra, ID, 0.94)
                .dns()
                .canonical(lower)
                .with_evidence("private-dns-name", 0.0),
        );
        return true;
    }
    let (dom_prior, sub_prior) = if public { (0.0, 0.6) } else { (0.65, 0.65) };
    if !public {
        let (a, b) = labels[reg];
        out.push(
            Candidate::new(a, b, "DOM", Category::Infra, ID, dom_prior)
                .dns()
                .canonical(text[a..b].to_lowercase())
                .with_evidence("unknown-domain", 0.0),
        );
    }
    for &(a, b) in &labels[..reg] {
        push_slots(lex, text, a, b, &sub("SUB", sub_prior), out);
    }
    true
}

fn private_dns_label(text: &str, start: usize) -> bool {
    static ROLE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)\b(?:(?:private|internal) (?:dns(?: name| zone)?|hostname|host|server)|",
            r"(?:частн(?:ая|ое|ый|ой)|внутренн(?:ей|яя|ее|ий)) (?:dns(?:[- ]зон[аеы])?|имя|хост|",
            r"сервер(?: (?:кэша|приложений|почты|печати|файлов|БД))?))",
            r"(?:[ \t]*[:=][ \t]*|[ \t]+)['\x22\x60]?\z"
        ))
        .expect("private DNS role")
    });
    let left = kaponir_core::engine::ceil_boundary(text, start.saturating_sub(96));
    ROLE.is_match(&text[left..start])
}

/// A named REST/SOAP method within an API setting. Check the complete
/// assignment, including scalar boundaries. A query, userinfo, or extra
/// path component disqualifies the exception.
pub(super) fn api_operation(text: &str, start: usize, end: usize) -> bool {
    let name = &text[start..end];
    if !(8..=64).contains(&name.len())
        || !(name.ends_with("REST") || name.ends_with("SOAP"))
        || !name.as_bytes()[0].is_ascii_uppercase()
        || !name.bytes().all(|b| b.is_ascii_alphabetic())
        || !name.bytes().any(|b| b.is_ascii_lowercase())
    {
        return false;
    }
    let from = kaponir_core::engine::ceil_boundary(text, start.saturating_sub(340));
    let before = &text[from..start];
    let Some((key, addr)) = before.rsplit_once("https://") else {
        return false;
    };
    let Some((host, port)) = addr.strip_suffix('/').and_then(|a| a.rsplit_once(':')) else {
        return false;
    };
    if !host.contains('.')
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
        || !port.parse::<u16>().is_ok_and(|n| n > 0)
    {
        return false;
    }
    let Some(quote @ ('\x22' | '\'')) = key.chars().last() else {
        return false;
    };
    if !text[end..].starts_with(quote) {
        return false;
    }
    let key = key[..key.len() - 1].trim_end();
    let Some(field) = key.strip_suffix("=>").or_else(|| key.strip_suffix('=')) else {
        return false;
    };
    let field = field
        .trim_end()
        .rsplit([' ', '\n', '\t'])
        .next()
        .unwrap_or_default()
        .trim_matches(['\x22', '\'']);
    matches!(field, "api_url" | "base_url")
}

/// Сегменты пути URL / образа контейнера / scp-пути.
fn url_path(lex: &Lexicon, text: &str, start: usize, end: usize, out: &mut Vec<Candidate>) {
    let slot = Slot {
        kind: "PATH",
        category: Category::Infra,
        prior: 0.6,
        dns: false,
        recognizer: ID,
    };
    let path = &text[start..end];
    let (p, query) = match path.find(['?', '#']) {
        Some(i) => (&path[..i], Some(i)),
        None => (path, None),
    };
    let mut pos = start;
    let mut previous = "";
    for seg in p.split('/') {
        // An opaque session ID can be split into a public prefix and a
        // high-entropy suffix. Keep both parts together at this URL position.
        if previous == "session"
            && seg.strip_prefix("ses_").is_some_and(|id| {
                id.len() == 26
                    && id.bytes().all(|b| b.is_ascii_alphanumeric())
                    && id.bytes().any(|b| b.is_ascii_digit())
                    && id.bytes().any(|b| b.is_ascii_alphabetic())
            })
        {
            out.push(
                Candidate::new(pos, pos + seg.len(), "ID", Category::Identity, ID, 0.95)
                    .with_evidence("session-url", 0.0),
            );
        } else if !seg.is_empty() && !api_operation(text, pos, pos + seg.len()) {
            push_slots(lex, text, pos, pos + seg.len(), &slot, out);
        }
        previous = seg;
        pos += seg.len() + 1;
    }
    let Some(qi) = query else {
        return;
    };
    let qstart = start + qi + 1;
    let q = &text[qstart..end];
    let q = q.split('#').next().unwrap_or_default();
    let mut pos = qstart;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && let Some(kind) = kind_for_key(lex, k)
            && !is_placeholder(v)
        {
            let (category, hard, prior) = key_kind_class(kind);
            let vs = pos + k.len() + 1;
            let mut c = Candidate::new(vs, vs + v.len(), kind, category, ID, prior)
                .with_evidence(format!("query-key:{k}"), 1.0);
            if hard {
                c = c.hard();
            }
            out.push(c);
        }
        pos += pair.len() + 1;
    }
}

fn trim_trailing(s: &str) -> usize {
    let mut end = s.len();
    while let Some(c) = s[..end].chars().next_back() {
        if ".,;:!?)]}'\"*".contains(c) {
            end -= c.len_utf8();
        } else {
            break;
        }
    }
    end
}

/// Длина «хвоста пути» после хоста: до пробела, кавычки или скобки.
fn path_tail(text: &str, from: usize) -> usize {
    let rest = &text[from..];
    let len = rest
        .find(|c: char| c.is_whitespace() || "\"'<>`()[]{}|,;".contains(c))
        .unwrap_or(rest.len());
    trim_trailing(&rest[..len])
}

// Desktop extension IDs share the syntax of e-mail addresses. A suffix
// is insufficient evidence. Require a complete directory entry, a listing
// and either an extension role or two independent cache markers. A configured
// corporate domain always has priority in the caller.
fn desktop_extension(text: &str, start: usize, end: usize, local: &str, domain: &str) -> bool {
    if !text[..start].ends_with('\n')
        || !text[end..].starts_with(['\n', '\r'])
        || !local
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return false;
    }
    let from = kaponir_core::engine::ceil_boundary(text, start.saturating_sub(256));
    let to = kaponir_core::engine::floor_boundary(text, (end + 256).min(text.len()));
    let left = &text[from..start];
    let right = &text[end..to];
    let parent = left
        .lines()
        .zip(left.lines().skip(1))
        .any(|(a, b)| a == "." && b == "..");
    let cache = right.contains("-cache.") || right.contains("_cache");
    let extension = local.ends_with("-indicator") && (parent || cache)
        || domain
            .strip_suffix(".github.com")
            .is_some_and(|s| !s.contains('.') && s != "noreply")
            && (local.ends_with("-clipboard") && parent
                || left.contains(".cache") && right.contains("_cache_db"));
    extension
        && left
            .lines()
            .rev()
            .chain(right.lines())
            .filter(|s| {
                !s.is_empty()
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
            })
            .take(4)
            .count()
            == 4
}

// A Mattermost permalink contains the team slug and the opaque post ID.
// Keep the structural /pl/ segment and following query arguments intact.
// A known-domain substitution produced by the local review step may have
// interrupted the host, but may not span a line boundary.
fn post_links(text: &str, out: &mut Vec<Candidate>) {
    use std::sync::LazyLock;
    static LINK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"\bhttps?://(?:[a-zA-Z0-9][a-zA-Z0-9.-]{0,251}[a-zA-Z0-9](?::[0-9]{1,5})?",
            r"|(?:[a-zA-Z0-9-]+\.)?[ \t]*\[KNOWN\][ \t]*)",
            r"/([a-z0-9][a-z0-9-]{0,62}[a-z0-9])/pl/([a-z0-9]{26})"
        ))
        .expect("post link")
    });
    for link in LINK.captures_iter(text) {
        let team = link.get(1).expect("team");
        let post = link.get(2).expect("post");
        if !text[post.end()..]
            .chars()
            .next()
            .is_none_or(|c| c.is_whitespace() || "?&#)'\"\x60,;]>".contains(c))
            || !post.as_str().bytes().any(|c| c.is_ascii_alphabetic())
            || !post.as_str().bytes().any(|c| c.is_ascii_digit())
        {
            continue;
        }
        if team
            .as_str()
            .split('-')
            .any(|w| matches!(w, "example" | "sample" | "demo" | "placeholder" | "your"))
        {
            continue;
        }
        let distinct = post
            .as_str()
            .bytes()
            .fold(0u64, |mask, b| mask | (1u64 << (b & 63)));
        // Lower-case ASCII letters and decimal digits have distinct low six bits.
        if distinct.count_ones() < 8 {
            continue;
        }
        for span in [team, post] {
            out.push(
                Candidate::new(span.start(), span.end(), "PATH", Category::Infra, ID, 0.95)
                    .with_evidence("chat-permalink", 0.0),
            );
        }
    }
}

impl Recognizer for Web {
    fn id(&self) -> &str {
        ID
    }

    fn analyze(&self, input: &Input<'_>, ctx: &AnalyzeCtx<'_>, out: &mut Vec<Candidate>) {
        let text = input.text;
        let lex = ctx.lexicon;
        if text.contains("/pl/") && text.contains("://") {
            post_links(text, out);
        }
        let mut mail_spans = Vec::new();

        let dotted = text.contains('.');
        let mail_text = if dotted && text.contains('@') {
            text
        } else {
            ""
        };
        for (start, dom, end) in email_matches(&self.email, mail_text) {
            if char_before(text, start).is_some_and(|c| is_ident(c) || c == '/' || c == ':') {
                continue;
            }
            let local = &text[start..dom - 1];
            if local.eq_ignore_ascii_case("git") || local.starts_with('.') {
                continue;
            }
            let domain = text[dom..end].to_lowercase();
            let corp = lex
                .corp_domains
                .iter()
                .any(|d| domain == *d || domain.ends_with(&format!(".{d}")));
            if !corp
                && !lex
                    .tlds
                    .contains(domain.rsplit('.').next().unwrap_or_default())
            {
                continue;
            }
            if !corp && desktop_extension(text, start, end, local, &domain) {
                continue;
            }
            let prior = if corp { 0.97 } else { 0.9 };
            out.push(
                Candidate::new(start, end, "EMAIL", Category::Contact, ID, prior)
                    .canonical(text[start..end].to_lowercase()),
            );
            mail_spans.push((start, end));
        }

        let mut url_spans = Vec::new();
        let urls = if text.contains("://") { text } else { "" };
        for cap in self.url.captures_iter(urls) {
            let m = cap.get(0).expect("match");
            let rest = cap.get(2).expect("rest");
            if overlaps(&mail_spans, m.start(), m.end()) {
                continue;
            }
            let end = rest.start() + trim_trailing(rest.as_str());
            // An escaped line break in an encoded log must not become
            // part of the canonical in-cluster hostname. Keep the URL
            // parser on the normal path so corporate-domain rules win.
            let end = if let Some(raw) = text.get(rest.start()..end)
                && raw
                    .get(..CLUSTER_API.len())
                    .is_some_and(|s| s.eq_ignore_ascii_case(CLUSTER_API))
                && matches!(&raw[CLUSTER_API.len()..], "\\n" | "\\r" | "\\r\\n" | "\\t")
            {
                rest.start() + CLUSTER_API.len()
            } else {
                end
            };
            let body = &text[rest.start()..end];
            let auth_len = body.find(['/', '?', '#']).unwrap_or(body.len());
            let authority = &body[..auth_len];
            let mut hs = rest.start();
            if let Some(at) = authority.rfind('@') {
                let info = &authority[..at];
                let (user, pass) = match info.split_once(':') {
                    Some((u, p)) => (u, Some(p)),
                    None => (info, None),
                };
                if !user.is_empty()
                    && lex.classify(user) == kaponir_core::PartClass::Unknown
                    && !is_placeholder(user)
                {
                    out.push(Candidate::new(
                        hs,
                        hs + user.len(),
                        "USER",
                        Category::Identity,
                        ID,
                        0.9,
                    ));
                }
                if let Some(p) = pass
                    && !p.is_empty()
                    && !is_placeholder(p)
                {
                    let ps = hs + user.len() + 1;
                    out.push(
                        Candidate::new(ps, ps + p.len(), "SECRET", Category::Credential, ID, 0.98)
                            .hard()
                            .with_evidence("url-password", 1.0),
                    );
                }
                hs += at + 1;
            }
            let hostport = &text[hs..rest.start() + auth_len];
            let host_end = if hostport.starts_with('[') {
                hostport.find(']').map_or(hostport.len(), |i| i + 1)
            } else {
                hostport
                    .rfind(':')
                    .filter(|&i| hostport[i + 1..].chars().all(|c| c.is_ascii_digit()))
                    .unwrap_or(hostport.len())
            };
            // A bare S3 template authority is not a private DNS label.
            // Ports, userinfo, suffixes and configured domains stay eligible.
            let s3_placeholder = cap[1].eq_ignore_ascii_case("s3")
                && matches!(
                    authority,
                    "your-bucket" | "your-s3-bucket" | "your-bucket-name"
                )
                && !lex.corp_domains.contains(authority);
            if !hostport.starts_with('[') && host_end > 0 && !s3_placeholder {
                host(lex, text, hs, hs + host_end, true, out);
            }
            if auth_len < body.len() {
                url_path(lex, text, rest.start() + auth_len, end, out);
            }
            url_spans.push((m.start(), end));
        }

        if !dotted {
            return;
        }
        let mut previous_end = 0;
        for (hs, he) in hosts(&self.host, text) {
            if hs < previous_end || overlaps(&mail_spans, hs, he) || overlaps(&url_spans, hs, he) {
                continue;
            }
            let before = char_before(text, hs);
            if before.is_some_and(|c| is_ident(c) || c == '/' || c == '.' || c == '-' || c == '\\')
            {
                continue;
            }
            let after = char_after(text, he);
            if after == Some('(') || after.is_some_and(|c| is_ident(c) || c == '-') {
                continue;
            }
            if !host(lex, text, hs, he, false, out) {
                continue;
            }
            let mut end = he;
            if let Some(port) = text[he..].strip_prefix(':')
                && port.starts_with(|c: char| c.is_ascii_digit())
            {
                end += 1 + port.chars().take_while(char::is_ascii_digit).count();
            }
            let next = char_after(text, end);
            if next == Some('/')
                || (next == Some(':')
                    && end == he
                    && char_after(text, end + 1).is_some_and(|c| c.is_alphanumeric() || c == '~'))
            {
                let tail = path_tail(text, end + 1);
                url_path(lex, text, end + 1, end + 1 + tail, out);
                end += 1 + tail;
            }
            previous_end = end;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segmented_host_scan_matches_the_full_unicode_scan() {
        let web = Web::new();
        let fragments = [
            "alpha.beta",
            "юзер@север.рф",
            "abc+x@alpha.beta",
            "user@a.b,test@b.c",
            "arm.рф",
            ".leading",
            "lead.",
            "z",
            "...",
            "例子.测试",
            "10.0.3.1",
            "a.b,c.d",
            "host.aa:/path/z.z",
            "k8s.cluster.local",
            "@e.org?q=x.y",
            "",
            "a.-q",
            "x.y.",
        ];
        for separator in ["", "\t", "\r\n", "\u{2009}", " ", "🧩", "\u{2028}"] {
            let text = fragments.join(separator);
            let full: Vec<_> = web
                .host
                .find_iter(&text)
                .map(|m| (m.start(), m.end()))
                .collect();
            assert_eq!(hosts(&web.host, &text).collect::<Vec<_>>(), full);
            let full_mail: Vec<_> = web
                .email
                .captures_iter(&text)
                .map(|cap| {
                    let m = cap.get(0).unwrap();
                    (m.start(), cap.get(1).unwrap().start(), m.end())
                })
                .collect();
            assert_eq!(
                email_matches(&web.email, &text).collect::<Vec<_>>(),
                full_mail
            );
        }
    }

    fn lex() -> Lexicon {
        let mut l = Lexicon::default();
        for w in [
            "harbor",
            "manifests",
            "api",
            "team",
            "billing",
            "secret",
            "infra",
            "docs",
        ] {
            l.words.insert(w.into());
        }
        for t in ["ru", "com", "io", "rs", "local"] {
            l.tlds.insert(t.into());
        }
        l.ambiguous_tlds.insert("rs".into());
        l.public_domains.insert("github.com".into());
        l.internal_suffixes.insert("cluster.local".into());
        l.keys.insert("token".into(), "SECRET".into());
        l
    }

    fn found(text: &str) -> Vec<(String, String)> {
        let l = lex();
        let mut out = Vec::new();
        Web::new().analyze(&Input::text(text), &AnalyzeCtx::new(&l), &mut out);
        out.into_iter()
            .map(|c| (c.kind.clone(), text[c.start..c.end].to_string()))
            .collect()
    }

    #[test]
    fn url_with_corp_core() {
        let f = found(
            "see https://harbor.infra.mycompany.ru/v2/secret-billing/manifests?token=abc123xyz.",
        );
        assert!(f.contains(&("DOM".into(), "mycompany".into())), "{f:?}");
        assert!(
            !f.iter()
                .any(|(_, v)| v == "harbor" || v == "infra" || v == "manifests"),
            "{f:?}"
        );
        assert!(f.contains(&("SECRET".into(), "abc123xyz".into())), "{f:?}");
    }

    #[test]
    fn credentials_in_url() {
        let f = found("postgres://svc_billing:p4ss@db.mycorp.ru:5432/main");
        assert!(f.contains(&("SECRET".into(), "p4ss".into())), "{f:?}");
        assert!(f.contains(&("USER".into(), "svc_billing".into())), "{f:?}");
    }

    #[test]
    fn bare_hosts_images_scp() {
        let f = found(
            "image: harbor.mycorp.ru/team/zorgsvc:1.2 and git@github.com:acmecorp/repo.git, main.rs, x.billing.svc.cluster.local",
        );
        assert!(f.contains(&("DOM".into(), "mycorp".into())), "{f:?}");
        assert!(f.contains(&("PATH".into(), "zorgsvc".into())), "{f:?}");
        assert!(f.contains(&("PATH".into(), "acmecorp".into())), "{f:?}");
        assert!(
            !f.iter().any(|(_, v)| v == "main" || v == "github"),
            "{f:?}"
        );
    }

    #[test]
    fn emails() {
        let f = found("write to ivan.petrov@mycorp.ru today");
        assert_eq!(
            f,
            vec![("EMAIL".to_string(), "ivan.petrov@mycorp.ru".to_string())]
        );
    }

    #[test]
    fn corporate_domains_masked_in_all_contexts() {
        let mut l = lex();
        l.ambiguous_tlds.insert("io".into());
        l.corp_domains.insert("company.com".into());
        l.corp_domains.insert("acme.io".into());
        l.corp_domains.insert("intranet.corp".into());
        let text = "Visit company.com or acme.io, push to https://git.company.com/core and ping api.intranet.corp";
        let mut out = Vec::new();
        Web::new().analyze(&Input::text(text), &AnalyzeCtx::new(&l), &mut out);
        let f: Vec<(String, String)> = out
            .into_iter()
            .map(|c| (c.kind.clone(), text[c.start..c.end].to_string()))
            .collect();
        assert!(f.contains(&("DOM".into(), "company.com".into())), "{f:?}");
        assert!(f.contains(&("DOM".into(), "acme.io".into())), "{f:?}");
        assert!(f.contains(&("SUB".into(), "git".into())), "{f:?}");
        assert!(f.contains(&("DOM".into(), "intranet.corp".into())), "{f:?}");
        assert!(f.contains(&("SUB".into(), "api".into())), "{f:?}");
    }
}
