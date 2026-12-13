//! Пути файловой системы (Unix, Windows, относительные). Системные каталоги, тех-термины,
//! расширения и хеши сохраняются; имя пользователя после `/home` / `C:\Users` и неизвестные
//! части сегментов становятся слотами: `/home/ANON_USER_1/ANON_PROJ_1/k8s/prod-values.yaml`.

use kaponir_core::lexicon::split_parts;
use kaponir_core::{AnalyzeCtx, Candidate, Category, Input, Lexicon, PartClass, Recognizer};
use regex::Regex;

use crate::{Slot, char_before, composite::ENVS};

const ID: &str = "paths";
mod inventory;
mod operations;
mod reports;
mod workspaces;

pub struct Paths {
    unix: Regex,
    relative: Regex,
    windows: Regex,
}

impl Default for Paths {
    fn default() -> Self {
        Self::new()
    }
}

impl Paths {
    pub fn new() -> Self {
        let seg = r"[\p{L}\p{N}._@%+=,~\-]+";
        Self {
            unix: Regex::new(&format!(r"(?:~|\.\.?)?(?:/{seg})+/?")).expect("valid regex"),
            relative: Regex::new(&format!(r"{seg}(?:/{seg})+/?")).expect("valid regex"),
            windows: Regex::new(r#"(?i)\b[a-z]:\\(?:[^\\\s:*?"<>|\r\n]+\\?)+"#)
                .expect("valid regex"),
        }
    }
}

fn boundary_ok(text: &str, start: usize) -> bool {
    match char_before(text, start) {
        None => true,
        Some(c) => c.is_whitespace() || "\"'`=([{,:>|;".contains(c),
    }
}

fn opening_quote(text: &str, start: usize) -> Option<char> {
    char_before(text, start).filter(|&c| matches!(c, '"' | '\'' | '`'))
}

// Other recognizers and explicit rules still examine the complete input.
fn reviewed_directory(lex: &Lexicon, path: &str, separator: char) -> bool {
    !lex.reviewed_directories.is_empty()
        && kaponir_core::rules::unambiguous_path(path, separator)
        && path
            .match_indices(separator)
            .any(|(i, _)| lex.reviewed_directories.contains(&path[..i + 1]))
}

fn account_component(parent: &str, index: usize) -> bool {
    index <= 3 && (parent.eq_ignore_ascii_case("home") || parent.eq_ignore_ascii_case("users"))
}

// Realm-based home directories: /home/<domain>/<initial>.<surname>/
fn realm_account(parent: &str, seg: &str) -> bool {
    let Some((name, realm)) = parent.rsplit_once('.') else {
        return false;
    };
    !name.is_empty()
        && realm.len() >= 2
        && !realm.bytes().all(|c| c.is_ascii_digit())
        && parent
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.'))
        && dotted_account(seg)
}

fn dotted_account(seg: &str) -> bool {
    let Some((initial, surname)) = seg.split_once('.') else {
        return false;
    };
    initial.len() == 1
        && initial.as_bytes()[0].is_ascii_lowercase()
        && (3..=32).contains(&surname.len())
        && surname.bytes().all(|c| c.is_ascii_lowercase() || c == b'-')
        && !KNOWN_EXTS.contains(&surname)
}

// Public runtime layout, not a blanket exclusion for files with these names.
// The installation directory, account and neighboring files remain eligible.
fn runtime_files(path: &str) -> Option<usize> {
    if !kaponir_core::rules::unambiguous_path(path, '/') {
        return None;
    }
    if let Some((app, file)) = path.strip_prefix("/opt/").and_then(|p| p.split_once('/'))
        && !app.is_empty()
        && matches!(file, "resources/app.asar" | "chrome_crashpad_handler")
    {
        return Some(path.len() - file.len());
    }
    let cache = "/.cache/ms-playwright/";
    let (home, file) = path.rsplit_once(cache)?;
    if !(home.starts_with("/home/") || home == "~") {
        return None;
    }
    let version = file
        .strip_prefix("chromium_headless_shell-")?
        .strip_suffix("/chrome-linux/headless_shell")?;
    if !(3..=6).contains(&version.len()) || !version.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(home.len() + "/.cache/".len())
}

// A GitOps application manifest under an environment-specific Argo CD tree.
// Do not extend the evidence to directories, file extensions or unrelated YAML.
fn argo_manifest(path: &str, sep: char, slot: &str) -> bool {
    let mut parts = path.rsplit(sep);
    let file = parts.next().unwrap_or_default();
    let Some((stem, "yaml" | "yml")) = file.rsplit_once('.') else {
        return false;
    };
    // A short version suffix such as "-v2" may be omitted by
    // segment_slot. Only raise the confidence of the original project stem.
    if stem != slot
        && !stem
            .strip_prefix(slot)
            .and_then(|s| s.strip_prefix('-'))
            .is_some_and(|s| matches!(s.as_bytes(), [b'a'..=b'z', b'0'..=b'9']))
    {
        return false;
    }
    let env = parts.next().unwrap_or_default();
    if !ENVS.contains(&env.split('-').next().unwrap_or_default()) {
        return false;
    }
    match parts.next() {
        Some("argocd-apps" | "argocd-applications") => true,
        Some("apps" | "applications") => parts.next() == Some("argocd"),
        _ => false,
    }
}

// An ecosystem-specific cache or a tool's fixed layout does not make the
// private parent directory public. Skip only the matching segment(s).
pub(super) fn tooling_range(
    text: &str,
    start: usize,
    end: usize,
) -> Option<std::ops::Range<usize>> {
    let path = &text[start..end];
    if path.contains("/../") || path.contains("//") {
        return None;
    }
    if path.starts_with("/opt/") && path.ends_with("-runtime/node_modules/.") {
        let left = kaponir_core::engine::ceil_boundary(text, start.saturating_sub(80));
        let prefix = text[left..start].trim_end();
        if prefix.rsplit_once("COPY --from=").is_some_and(|(_, name)| {
            !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        }) && text[end..].trim_start().starts_with("./node_modules/")
            && path.matches('/').count() == 4
        {
            return Some(start + 5..end - "/node_modules/.".len());
        }
    }
    if !path.starts_with("/home/") {
        return None;
    }
    if let Some((root, rest)) = path.split_once("/.cache/uv/archive-v")
        && let Some((version, file)) = rest.split_once('/')
        && version.parse::<u32>().is_ok()
        && let Some((hash, file)) = file.split_once("/lib/python")
        && (12..=40).contains(&hash.len())
        && hash
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        && file.split_once("/site-packages/").is_some_and(|(v, _)| {
            v.split_once('.')
                .is_some_and(|(x, y)| x.parse::<u8>().is_ok() && y.parse::<u8>().is_ok())
        })
    {
        // Only the generated key is known. The package may still be private.
        let offset = start + root.len() + "/.cache/uv/archive-v".len() + version.len() + 1;
        return Some(offset..offset + hash.len());
    }
    if let Some((root, skill)) = path.split_once("/.config/opencode/skills/")
        && text[..start].ends_with("Base directory for this skill: ")
        && text[end..]
            .trim_start()
            .starts_with("Relative paths in this skill")
        && skill.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
    {
        return Some(start + root.len() + "/.config/opencode/".len()..end);
    }
    None
}

fn segments(
    lex: &Lexicon,
    text: &str,
    start: usize,
    end: usize,
    sep: char,
    quote: Option<char>,
    out: &mut Vec<Candidate>,
) {
    let proj = Slot {
        kind: "PATH",
        category: Category::Infra,
        prior: 0.6,
        dns: false,
        recognizer: ID,
    };
    let path = &text[start..end];
    // Only omit slots within an opted-in public package's suffix. Keep inspecting
    // its parent directories and every other occurrence in the document.
    let effect_public_from = if lex.effect_dist_paths
        && text[end..]
            .chars()
            .next()
            .is_none_or(|c| c.is_whitespace() || "\"'`)]}>".contains(c))
    {
        kaponir_core::rules::effect_dist_offset(path, sep).map(|offset| start + offset)
    } else {
        None
    };
    let runtime_from = if sep == '/'
        && complete_basename(text, end, quote)
        && (path.ends_with("/app.asar")
            || path.ends_with("/chrome_crashpad_handler")
            || path.ends_with("/headless_shell"))
    {
        runtime_files(path).map(|offset| start + offset)
    } else {
        None
    };
    let published_from = runtime_from.or(effect_public_from).or_else(|| {
        if lex.public_package_files.is_empty() {
            None
        } else {
            let marker = "node_modules";
            path.rmatch_indices(marker).find_map(|(at, _)| {
                let prefix = &path[..at];
                let suffix = path[at + marker.len()..].strip_prefix(sep)?;
                if (!prefix.is_empty() && !prefix.ends_with(sep)) || suffix.is_empty() {
                    return None;
                }
                let known = if sep == '/' {
                    lex.public_package_files.contains(suffix)
                } else {
                    lex.public_package_files.contains(&suffix.replace(sep, "/"))
                };
                known.then_some(start + at + marker.len() + 1)
            })
        }
    });
    let tooling = if sep == '/' {
        tooling_range(text, start, end)
    } else {
        None
    };
    let private_root = path
        .get(..5)
        .is_some_and(|s| s.eq_ignore_ascii_case("/srv/") || s.eq_ignore_ascii_case("/opt/"))
        || path.get(..6).is_some_and(|s| {
            s.eq_ignore_ascii_case("/home/") || sep == '\\' && s.eq_ignore_ascii_case("users\\")
        });
    let mut pos = start;
    let mut prev = None;
    for (idx, seg) in path.split(sep).enumerate() {
        let (a, b) = (pos, pos + seg.len());
        pos = b + sep.len_utf8();
        if published_from.is_some_and(|from| a >= from) {
            break;
        }
        if tooling
            .as_ref()
            .is_some_and(|known| a >= known.start && b <= known.end)
        {
            prev = Some(seg);
            continue;
        }
        if seg.is_empty() || seg == "~" || seg == "." || seg == ".." {
            continue;
        }
        let home = prev.is_some_and(|p| {
            account_component(p, idx)
                || idx == 3 && path.starts_with("/home/") && b < end && realm_account(p, seg)
        });
        if home {
            if lex.classify(seg) == PartClass::Unknown
                || lex.classify(seg) == PartClass::Opaque && seg.len() > 2
            {
                out.push(
                    Candidate::new(a, b, "USER", Category::Identity, ID, 0.95)
                        .with_evidence("home-dir", 1.0),
                );
            }
        } else if !(b == end && excluded_basename(lex, text, a, b, quote))
            && let Some((s, e)) = segment_slot(lex, text, a, b)
        {
            let mut candidate = Candidate::new(s, e, proj.kind, proj.category, ID, proj.prior)
                .with_evidence("unknown-part", 0.0);
            // A server/home directory provides evidence beyond an unknown word.
            if private_root {
                candidate = candidate.with_evidence("private-path-root", 0.2);
            }
            if b == end
                && argo_manifest(path, sep, &text[s..e])
                && complete_basename(text, end, quote)
            {
                candidate = candidate.with_evidence("argocd-app-manifest", 0.6);
            }
            out.push(candidate);
        }
        prev = Some(seg);
    }
}

/// Consider only the terminal, syntactically complete component of a recognized
/// filesystem path; do not authorize a partial match before a query or suffix.
fn excluded_basename(
    lex: &Lexicon,
    text: &str,
    start: usize,
    end: usize,
    quote: Option<char>,
) -> bool {
    !lex.filename_exception_extensions.is_empty()
        && complete_basename(text, end, quote)
        && lex.excludes_filename(&text[start..end])
}

fn complete_basename(text: &str, end: usize, quote: Option<char>) -> bool {
    let next = text[end..].chars().next();
    quote.map_or_else(
        || next.is_none_or(|c| c.is_whitespace() || "\"'`)]}>".contains(c)),
        |c| next == Some(c),
    )
}

// A full table location may be sensitive even when every component is
// generic. Require storage language, an internal location and a data file.
fn internal_table(text: &str, start: usize, path: &str, lex: &Lexicon) -> bool {
    use kaponir_core::engine::ceil_boundary;
    use std::sync::LazyLock;
    if !(path.starts_with("/srv/") || path.starts_with("/var/lib/"))
        || !path
            .rsplit_once('.')
            .is_some_and(|(_, ext)| matches!(ext, "csv" | "tsv" | "xlsx" | "parquet"))
        || path.matches('/').count() < 3
        || !kaponir_core::rules::unambiguous_path(path, '/')
        || lex.excludes_filename(path.rsplit('/').next().unwrap_or_default())
    {
        return false;
    }
    static ROLE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
        r"(?i)\b(?:internal|private|confidential|непубличн[а-яё]+|внутренн[а-яё]+|конфиденциальн[а-яё]+)",
        r"[^\r\n.;]{0,96}\b(?:stored (?:at|in)|saved (?:at|in)|хранится (?:в|на) [а-яё ]{2,40}|",
        r"сервере|каталоге|хранилище)[ \t]*:?[ \t]*['\x60\x22]?\z"
    )).expect("explicit private storage location")
    });
    static EXAMPLE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)\b(?:sample|public|example|публичн[а-яё]+|открыт[а-яё]+|пример|учебн[а-яё]+)\b",
        )
        .expect("public storage example")
    });
    let begin = ceil_boundary(text, start.saturating_sub(320));
    let before = text[begin..start]
        .rsplit(['\n', ';'])
        .next()
        .unwrap_or_default();
    ROLE.is_match(before) && !EXAMPLE.is_match(before)
}

/// Сегмент пути с неизвестной частью — это имя проекта или файла целиком (`sber-pay-core`,
/// а не только `sber`): маскируется весь, кроме расширения и хешей/версий по краям.
fn segment_slot(lex: &Lexicon, text: &str, a: usize, b: usize) -> Option<(usize, usize)> {
    let seg = &text[a..b];
    let mut stem_end = b;
    if let Some(dot) = seg.rfind('.').filter(|&d| d > 0) {
        let ext = &seg[dot + 1..];
        if !ext.is_empty() && ext.len() <= 6 && lex.classify(ext) != PartClass::Unknown {
            stem_end = a + dot;
        }
    }
    let parts = split_parts(&text[a..stem_end], a);
    if !parts
        .iter()
        .any(|&(s, e)| lex.classify(&text[s..e]) == PartClass::Unknown)
    {
        return None;
    }
    let core = |&&(s, e): &&(usize, usize)| lex.classify(&text[s..e]) != PartClass::Opaque;
    let first = parts.iter().find(core)?;
    let last = parts.iter().rev().find(core)?;
    Some((first.0, last.1))
}

/// Первый сегмент относительного пути похож на хост — путь разберёт распознаватель доменов.
fn looks_like_host(lex: &Lexicon, seg: &str) -> bool {
    seg.contains('.')
        && seg.rsplit('.').next().is_some_and(|tld| {
            let t = tld.to_lowercase();
            lex.tlds.contains(&t) && !lex.ambiguous_tlds.contains(&t)
        })
}

const KNOWN_DIRS: &[&str] = &[
    "src",
    "lib",
    "bin",
    "pkg",
    "cmd",
    "app",
    "etc",
    "var",
    "opt",
    "srv",
    "usr",
    "home",
    "users",
    "k8s",
    "deploy",
    "config",
    "conf",
    "crates",
    "services",
    "internal",
    "test",
    "tests",
    "docs",
    "scripts",
    "assets",
    "log",
    "logs",
    "api",
    "core",
    "web",
    "ui",
    "db",
    "migrations",
    "helm",
    "charts",
    "terraform",
    "ansible",
    "docker",
];

const KNOWN_EXTS: &[&str] = &[
    "rs",
    "py",
    "js",
    "ts",
    "tsx",
    "jsx",
    "go",
    "java",
    "kt",
    "c",
    "cpp",
    "h",
    "hpp",
    "cs",
    "rb",
    "php",
    "swift",
    "scala",
    "sh",
    "bash",
    "zsh",
    "ps1",
    "yaml",
    "yml",
    "json",
    "toml",
    "ini",
    "cfg",
    "conf",
    "env",
    "xml",
    "html",
    "css",
    "sql",
    "md",
    "txt",
    "csv",
    "tsv",
    "pem",
    "key",
    "crt",
    "cer",
    "lock",
    "dockerfile",
    " proto",
    "graphql",
    "tf",
    "hcl",
];

/// Whether the last component has a recognized technical file extension.
pub fn has_file_extension(lex: &Lexicon, seg: &str) -> bool {
    let Some(dot) = seg.rfind('.').filter(|&d| d > 0) else {
        return false;
    };
    let ext = seg[dot + 1..].to_ascii_lowercase();
    !ext.is_empty()
        && ext.len() <= 10
        && ext.chars().all(|c| c.is_ascii_alphanumeric())
        && (KNOWN_EXTS.contains(&ext.as_str()) || lex.classify(&ext) != PartClass::Unknown)
}

/// Отличает реальный относительный путь (`zorgproj/src/main.rs`, `my-svc/k8s`)
/// от обычной речи со слэшем (`сервер/клиент`, `демон/клиент`, `client/server`).
fn looks_like_relative_path(lex: &Lexicon, raw: &str) -> bool {
    // В относительных путях без `./`, `../`, `~/` кириллица и не-ASCII буквы — это естественная речь («или»).
    if !raw.is_ascii() {
        return false;
    }
    let segs: Vec<&str> = raw.split('/').filter(|s| !s.is_empty()).collect();
    if segs.len() < 2 {
        return false;
    }
    let has_ext = segs
        .last()
        .is_some_and(|last| has_file_extension(lex, last));
    let has_known_dir = segs.iter().any(|s| {
        let low = s.to_ascii_lowercase();
        KNOWN_DIRS.contains(&low.as_str()) || lex.is_word(&low)
    });
    if segs.len() >= 3 {
        return has_ext || has_known_dir || segs.iter().any(|s| s.contains(['-', '_', '.']));
    }
    // Для ровно 2 сегментов (`a/b`) требуем файловое расширение (`dir/file.rs`)
    // или сочетание известного каталога с техническим именем (`my-proj/k8s`, `src/zorgproj`).
    if has_ext {
        return true;
    }
    let has_tech_punct = segs.iter().any(|s| s.contains(['-', '_']));
    has_known_dir && has_tech_punct
}

impl Paths {
    /// Complete filesystem basenames that cannot support a heuristic discovery.
    /// A selected extension is sufficient evidence of a file even on paths too
    /// short for the fast detector to propose private directory components.
    pub fn excluded_filenames(&self, text: &str, lex: &Lexicon) -> Vec<std::ops::Range<usize>> {
        let unix = self
            .unix
            .find_iter(text)
            .chain(self.relative.find_iter(text))
            .map(|m| (m, '/'));
        let windows = self.windows.find_iter(text).map(|m| (m, '\\'));
        let mut ranges = Vec::new();
        for (m, sep) in unix.chain(windows) {
            if !boundary_ok(text, m.start()) || m.as_str().starts_with("//") {
                continue;
            }
            let end = if let Some(quote) = opening_quote(text, m.start()) {
                // In a quoted filesystem path a space can belong to the basename.
                let tail = &text[m.end()..];
                let Some(i) = tail.find([quote, '\r', '\n']) else {
                    continue;
                };
                if !tail[i..].starts_with(quote) {
                    continue;
                }
                m.end() + i
            } else {
                // Prose delimiters are outside the path only at a complete token boundary.
                let end = m.start() + m.as_str().trim_end_matches(['.', ',']).len();
                let rest = text[end..].trim_start_matches(['.', ',', ';', '!']);
                if !rest
                    .chars()
                    .next()
                    .is_none_or(|c| c.is_whitespace() || "\"'`)]}>".contains(c))
                {
                    continue;
                }
                end
            };
            let path = &text[m.start()..end];
            let path = if sep == '\\' { &path[3..] } else { path };
            if sep == '/' && looks_like_host(lex, path.split('/').next().unwrap_or_default()) {
                continue;
            }
            let (parent, name) = path.rsplit_once(sep).unwrap_or(("", path));
            if account_component(
                parent.rsplit(sep).next().unwrap_or_default(),
                parent.split(sep).count(),
            ) {
                continue;
            }
            if lex.excludes_filename(name) {
                ranges.push(end - name.len()..end);
            }
        }
        ranges
    }
}

impl Recognizer for Paths {
    fn id(&self) -> &str {
        ID
    }

    fn analyze(&self, input: &Input<'_>, ctx: &AnalyzeCtx<'_>, out: &mut Vec<Candidate>) {
        let text = input.text;
        let lex = ctx.lexicon;
        inventory::analyze(text, lex, out);
        operations::analyze(text, lex, out);
        reports::analyze(text, lex, out);
        workspaces::analyze(text, lex, out);
        let mut covered: Vec<(usize, usize)> = Vec::new();
        for m in self.unix.find_iter(text) {
            if !boundary_ok(text, m.start()) || text[m.end()..].starts_with("//") {
                continue;
            }
            // `https://` уже разобран распознавателем URL.
            if text[..m.start()].ends_with(':') && m.as_str().starts_with("//") {
                continue;
            }
            let raw = m.as_str();
            let seg_count = raw
                .split('/')
                .filter(|s| !s.is_empty() && *s != "~" && *s != "." && *s != "..")
                .count();
            // Одиночный `/слово` без префикса `./` или второго сегмента (особенно кириллицей) —
            // это слэш с пробелом в тексте («сервер /клиент»), а не путь от корня ФС.
            let has_dot_or_tilde =
                raw.starts_with("./") || raw.starts_with("../") || raw.starts_with("~/");
            if !has_dot_or_tilde && (seg_count < 2 || !raw.is_ascii()) {
                continue;
            }
            if !reviewed_directory(lex, raw, '/') {
                let path = raw.strip_suffix('.').unwrap_or(raw);
                if internal_table(text, m.start(), path, lex)
                    && complete_basename(text, m.end(), opening_quote(text, m.start()))
                {
                    out.push(
                        Candidate::new(
                            m.start(),
                            m.start() + path.len(),
                            "PATH",
                            Category::Infra,
                            ID,
                            0.94,
                        )
                        .with_evidence("private-table-location", 0.0),
                    );
                }
                segments(
                    lex,
                    text,
                    m.start(),
                    m.end(),
                    '/',
                    opening_quote(text, m.start()),
                    out,
                );
            }
            covered.push((m.start(), m.end()));
        }
        for m in self.relative.find_iter(text) {
            // Covered absolute paths come from a single ordered, disjoint scan.
            let next = covered.partition_point(|&(_, end)| end <= m.start());
            if covered.get(next).is_some_and(|&(start, _)| start < m.end())
                || !boundary_ok(text, m.start())
            {
                continue;
            }
            let first = m.as_str().split('/').next().unwrap_or_default();
            if looks_like_host(lex, first)
                || text[m.end()..].starts_with("://")
                || text[m.start()..].contains("://") && text[m.start()..m.end()].ends_with(':')
                || !looks_like_relative_path(lex, m.as_str())
            {
                continue;
            }
            segments(
                lex,
                text,
                m.start(),
                m.end(),
                '/',
                opening_quote(text, m.start()),
                out,
            );
        }
        for m in self.windows.find_iter(text) {
            let s = m.start() + 3;
            if s < m.end()
                && !(boundary_ok(text, m.start()) && reviewed_directory(lex, m.as_str(), '\\'))
            {
                segments(
                    lex,
                    text,
                    s,
                    m.end(),
                    '\\',
                    opening_quote(text, m.start()),
                    out,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lex() -> Lexicon {
        let mut l = Lexicon::default();
        for w in [
            "home",
            "k8s",
            "prod",
            "values",
            "yaml",
            "etc",
            "nginx",
            "conf",
            "src",
            "main",
            "users",
            "documents",
            "core",
            "pay",
            "var",
            "log",
            "srv",
            "api",
        ] {
            l.words.insert(w.into());
        }
        l.tlds.insert("ru".into());
        l
    }

    fn found(text: &str) -> Vec<(String, String)> {
        let l = lex();
        let mut out = Vec::new();
        Paths::new().analyze(&Input::text(text), &AnalyzeCtx::new(&l), &mut out);
        out.into_iter()
            .map(|c| (c.kind.clone(), text[c.start..c.end].to_string()))
            .collect()
    }

    #[test]
    fn opt_in_extensions_skip_only_final_path_components() {
        let mut lex = lex();
        lex.words.extend(
            ["js", "php", "css", "md", "sh"]
                .into_iter()
                .map(str::to_owned),
        );
        let rec = Paths::new();
        let paths = [
            "/home/mgoloshanov/zorg-secret/zyxwidget.JS",
            "/srv/zorg-secret/zyxwidget.php",
            "./src/zyxwidget.css",
            "src/zyxwidget.md",
            r"C:\Users\mgoloshanov\zyxwidget.sh",
        ];
        for (text, ext) in paths.into_iter().zip(["js", "php", "css", "md", "sh"]) {
            let scan = |lex: &Lexicon| {
                let mut out = Vec::new();
                rec.analyze(&Input::text(text), &AnalyzeCtx::new(lex), &mut out);
                out.into_iter()
                    .map(|c| (c.kind, text[c.start..c.end].to_owned()))
                    .collect::<Vec<_>>()
            };
            let before = scan(&lex);
            assert!(
                before.iter().any(|(_, value)| value == "zyxwidget"),
                "{text}: {before:?}"
            );
            let mut chosen = lex.clone();
            chosen.filename_exception_extensions.insert(ext.into());
            let expected = before
                .into_iter()
                .filter(|(_, value)| value != "zyxwidget")
                .collect::<Vec<_>>();
            assert_eq!(scan(&chosen), expected, "{text}");
        }
        lex.filename_exception_extensions.insert("js".into());
        let quoted = r#"read "/srv/zyxwidget.js""#;
        let mut out = Vec::new();
        rec.analyze(&Input::text(quoted), &AnalyzeCtx::new(&lex), &mut out);
        assert!(!out.iter().any(|c| &quoted[c.start..c.end] == "zyxwidget"));
        for text in [
            "/srv/zyxwidget.js/",
            "/srv/zyxwidget.js/config",
            "/srv/zyxwidget.js?query",
            r#"read "/srv/zyxwidget.js partial.txt""#,
            r#"read "C:\src\zyxwidget.js partial.txt""#,
        ] {
            let mut out = Vec::new();
            rec.analyze(&Input::text(text), &AnalyzeCtx::new(&lex), &mut out);
            assert!(
                out.iter().any(|c| &text[c.start..c.end] == "zyxwidget"),
                "{text}"
            );
        }
    }

    #[test]
    fn filename_exceptions_never_hide_the_same_value_in_a_directory() {
        let mut lex = lex();
        lex.words.insert("js".into());
        lex.filename_exception_extensions.insert("js".into());
        let rec = Paths::new();
        for text in [
            "/srv/zyxwidget.js then /srv/zyxwidget/src",
            "/srv/zyxwidget/src then /srv/zyxwidget.js",
            r"C:\src\zyxwidget/other.js",
        ] {
            let mut out = Vec::new();
            rec.analyze(&Input::text(text), &AnalyzeCtx::new(&lex), &mut out);
            assert_eq!(
                out.iter()
                    .filter(|c| text[c.start..c.end].contains("zyxwidget"))
                    .count(),
                1,
                "{text}: {out:?}"
            );
        }
    }

    #[test]
    fn home_and_project() {
        let f = found("cat /home/mgoloshanov/sber-pay-core/k8s/prod-values.yaml");
        assert_eq!(
            f,
            vec![
                ("USER".to_string(), "mgoloshanov".to_string()),
                ("PATH".to_string(), "sber-pay-core".to_string())
            ]
        );
    }

    #[test]
    fn file_name_keeps_extension_and_hash() {
        let f = found("/srv/zorg-api-7d9f8b.yaml and /etc/nginx/zorg.conf");
        assert_eq!(
            f,
            vec![
                ("PATH".to_string(), "zorg-api".to_string()),
                ("PATH".to_string(), "zorg".to_string())
            ]
        );
    }

    #[test]
    fn windows_and_relative() {
        let f = found(r"C:\Users\ivanov\Documents\zorgproj\main.rs and zorgproj/src/main.rs");
        assert!(f.contains(&("USER".into(), "ivanov".into())), "{f:?}");
        assert_eq!(
            f.iter()
                .filter(|(k, v)| k == "PATH" && v == "zorgproj")
                .count(),
            2,
            "{f:?}"
        );
    }

    #[test]
    fn only_unambiguous_suffixes_in_the_reviewed_directory_skip_path_heuristics() {
        let mut lexicon = lex();
        lexicon.reviewed_directories.insert("/home/alice/".into());
        let recognizer = Paths::new();
        for (path, ordinary) in [
            ("/home/alice/customer-schedule.txt", true),
            ("/home/alice/../bob/customer-schedule.txt", false),
            ("/home/alice/one.txt,/home/bob/customer-schedule.txt", false),
        ] {
            let mut found = Vec::new();
            recognizer.analyze(&Input::text(path), &AnalyzeCtx::new(&lexicon), &mut found);
            assert_eq!(found.is_empty(), ordinary, "{path}");
        }
    }

    #[test]
    fn published_file_exception_is_per_occurrence() {
        let mut lex = lex();
        lex.public_package_files
            .insert("effect/dist/Deferred.d.ts".into());
        let text = "/home/velvetkite/node_modules/effect/dist/Deferred.d.ts /srv/tenant/Deferred.d.ts /srv/tenant/notnode_modules/effect/dist/Deferred.d.ts";
        let mut out = Vec::new();
        Paths::new().analyze(
            &Input {
                text,
                format: kaponir_core::Format::Text,
            },
            &AnalyzeCtx::new(&lex),
            &mut out,
        );
        let starts: Vec<_> = text.match_indices("Deferred").map(|(i, _)| i).collect();
        for (i, start) in starts.into_iter().enumerate() {
            assert_eq!(out.iter().any(|c| c.start == start), i > 0);
        }
        assert!(
            out.iter()
                .any(|c| c.kind == "USER" && &text[c.start..c.end] == "velvetkite")
        );
    }

    #[test]
    fn effect_dist_paths_are_per_occurrence_and_opt_in() {
        let target = "QxPrivateLabel";
        for public in [
            "node_modules/effect/dist/QxPrivateLabel.js",
            "node_modules/effect/dist/QxPrivateLabel",
            "node_modules/effect/dist/.QxPrivateLabel",
            "node_modules/effect/dist/assets/QxPrivateLabel.json",
            "./node_modules/effect/dist/internal/core/QxPrivateLabel.d.ts",
            "/home/velvetkite/workspace/node_modules/effect/dist/internal/QxPrivateLabel.d.ts",
            r"C:\Users\velvetkite\workspace\node_modules\effect\dist\inner\QxPrivateLabel.d.ts",
        ] {
            let private = "/srv/tenant/QxPrivateLabel.d.ts";
            for first_public in [false, true] {
                let (left, right) = if first_public {
                    (public, private)
                } else {
                    (private, public)
                };
                let text = format!("{left} {right}");
                for enabled in [false, true] {
                    let mut lex = lex();
                    lex.effect_dist_paths = enabled;
                    let mut found = Vec::new();
                    Paths::new().analyze(&Input::text(&text), &AnalyzeCtx::new(&lex), &mut found);
                    let actual = text
                        .match_indices(target)
                        .map(|(i, _)| {
                            found.iter().any(|c| {
                                c.kind == "PATH" && c.start <= i && c.end >= i + target.len()
                            })
                        })
                        .collect::<Vec<_>>();
                    let expected = [!(enabled && first_public), !(enabled && !first_public)];
                    assert_eq!(actual, expected, "{text}, enabled={enabled}");
                    if text.contains("velvetkite") {
                        assert!(
                            found
                                .iter()
                                .any(|c| c.kind == "USER" && &text[c.start..c.end] == "velvetkite")
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn effect_pack_does_not_exempt_paths_outside_dist() {
        let mut lex = lex();
        lex.effect_dist_paths = true;
        for text in [
            "node_modules/effect/dist-extra/QxPrivateLabel.d.ts",
            "notnode_modules/effect/dist/QxPrivateLabel.d.ts",
            "node_modules/effect-other/dist/QxPrivateLabel.d.ts",
            "node_modules/effect/dist/../QxPrivateLabel.d.ts",
            "node_modules/effect/dist/../../QxPrivateLabel.js",
            "node_modules/effect/dist-extra/QxPrivateLabel",
        ] {
            let mut found = Vec::new();
            Paths::new().analyze(&Input::text(text), &AnalyzeCtx::new(&lex), &mut found);
            let i = text.find("QxPrivateLabel").unwrap();
            assert!(
                found
                    .iter()
                    .any(|c| c.kind == "PATH" && c.start <= i && c.end > i),
                "{text}"
            );
        }
    }

    #[test]
    fn system_paths_untouched() {
        assert!(found("/etc/nginx/nginx.conf and /var/log").is_empty());
    }

    #[test]
    fn russian_and_prose_slashes_are_not_projects() {
        let f = found(
            "Архитектура сервер/клиент и демон/клиент, а также ввод/вывод или daemon/client.",
        );
        assert!(
            f.is_empty(),
            "Prose slashes must not be detected as PROJ: {f:?}"
        );
    }
}
