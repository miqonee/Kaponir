//! Учётные данные: известные форматы ключей провайдеров, JWT, PEM, Bearer,
//! сложные сгенерированные пароли и высокоэнтропийные строки (по скользящему окну Шеннона).

use kaponir_core::s1::shannon_entropy;
use kaponir_core::{AnalyzeCtx, Candidate, Category, Input, Lexicon, Recognizer};
use regex::Regex;

use crate::word_bounded;

mod records;

const ID: &str = "secrets";
const RSA_END: &str = "-----END RSA PRIVATE KEY-----";
const PASSWORD_SPECIALS: &str = "!@#$%^&*+~?";

static PEM: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
    Regex::new(r"-----BEGIN ([A-Z0-9 ]*PRIVATE KEY|[A-Z0-9 ]*CERTIFICATE REQUEST)-----([\s\S]*?)-----END [A-Z0-9 ]+-----")
                .expect("valid regex")
});

fn rsa_range(text: &str, cap: &regex::Captures<'_>) -> Option<std::ops::Range<usize>> {
    let envelope = cap.get(0)?;
    let body = cap.get(2)?;
    if envelope.as_str().ends_with(RSA_END) {
        let prefix = &text[envelope.start()..body.end()];
        if let Some(offset) = prefix.rfind("-----BEGIN ")
            && let Some(inner) = prefix[offset..].strip_prefix(kaponir_core::kinds::RSA_PEM_HEADER)
            && !inner.trim().is_empty()
            && !inner.contains("-----END ")
            && !inner.contains(['"', '\''])
        {
            return Some(envelope.start() + offset..envelope.end());
        }
    }
    None
}

/// Complete private-key boundaries shared by the detector and text-part adapter.
pub fn rsa_line_envelopes(text: &str) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
    PEM.captures_iter(text).filter_map(|cap| {
        let range = rsa_range(text, &cap)?;
        let body = &text
            [range.start + kaponir_core::kinds::RSA_PEM_HEADER.len()..range.end - RSA_END.len()];
        // A permissive single-field match must not join unrelated prose parts.
        let body = body.trim();
        let body = if let Some(headers) = body.strip_prefix("Proc-Type: 4,ENCRYPTED") {
            let (dek, data) = headers.trim_start().split_once('\n')?;
            dek.strip_prefix("DEK-Info: ")?;
            data.trim()
        } else {
            body
        };
        (!body.is_empty()
            && body.lines().all(|line| {
                !line.is_empty()
                    && line
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
            }))
        .then_some(range)
    })
}

pub struct Secrets {
    known: Vec<(&'static str, Regex)>,
    auth: Regex,
    credential: Regex,
    entropy: Regex,
    password_token: Regex,
    uuid: Regex,
    public_metadata: Regex,
}

impl Default for Secrets {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Lower,
    Upper,
    Digit,
    Special,
    Other,
}

fn char_class(c: char) -> CharClass {
    if c.is_ascii_lowercase() {
        CharClass::Lower
    } else if c.is_ascii_uppercase() {
        CharClass::Upper
    } else if c.is_ascii_digit() {
        CharClass::Digit
    } else if PASSWORD_SPECIALS.contains(c) {
        CharClass::Special
    } else {
        CharClass::Other
    }
}

/// Максимальная энтропия Шеннона по скользящему окну шириной `window` символов (и по всей строке).
fn sliding_window_entropy(s: &str, window: usize) -> f32 {
    let chars: Vec<char> = s.chars().collect();
    let full = shannon_entropy(s);
    if chars.len() <= window {
        return full;
    }
    let mut max_e = full;
    for w in chars.windows(window) {
        let sub: String = w.iter().collect();
        let e = shannon_entropy(&sub);
        if e > max_e {
            max_e = e;
        }
    }
    max_e
}

fn class_transitions(s: &str) -> usize {
    let mut prev: Option<CharClass> = None;
    let mut count = 0;
    for c in s.chars() {
        let cls = char_class(c);
        if let Some(p) = prev
            && p != cls
        {
            count += 1;
        }
        prev = Some(cls);
    }
    count
}

// The password heuristic also accepts punctuation. A match such as
// "login?token=..." must not win over the URL parser and swallow the key.
// Only remove recognized HTTP syntax from the front. Keep the *entire*
// credential covered, even in a recognizer pipeline without Web.
fn query_start(text: &str, start: usize, raw: &str, lex: &Lexicon) -> Option<usize> {
    let (route, query) = raw.split_once('?')?;
    let (key, value) = query.split_once('=')?;
    if !matches!(
        key,
        "password" | "token" | "api_key" | "access_token" | "secret"
    ) || !crate::kind_for_key(lex, key).is_some_and(|k| crate::key_kind_class(k).1)
        || value.is_empty()
        || value.contains(['&', '#', '?'])
        || !text[..start].ends_with('/')
    {
        return None;
    }
    let left = kaponir_core::engine::ceil_boundary(text, start.saturating_sub(1024));
    let prefix = text[left..start]
        .rsplit(|c: char| c.is_whitespace() || "'\x22\x60<>".contains(c))
        .next()?;
    let origin = prefix
        .strip_prefix("https://")
        .or_else(|| prefix.strip_prefix("http://"))?;
    let (host, path) = origin.split_once('/')?;
    if host.is_empty() || origin.contains(['?', '#', '@']) || path.contains('=') {
        return None;
    }
    if !matches!(
        route,
        "login" | "api" | "auth" | "token" | "oauth" | "callback"
    ) && !crate::infra::storage_bucket(&text[start - prefix.len()..start + route.len()], route)
    {
        return None;
    }
    Some(start + raw.len() - value.len())
}

impl Secrets {
    pub fn new() -> Self {
        let known = [
            ("aws-access-key", r"\b(?:AKIA|ASIA|AGPA|AIDA|AROA|ANPA|ANVA|AIPA)[A-Z0-9]{16}\b"),
            ("github", r"\bgh[pousr]_[A-Za-z0-9]{36,255}\b"),
            ("github-pat", r"\bgithub_pat_[A-Za-z0-9_]{22,255}\b"),
            ("gitlab", r"\bgl(?:pat|rt|dt|ptt|cbt|ft|imt|agent)-[A-Za-z0-9_\-]{20,}\b"),
            ("slack", r"\bxox[abprs]-[A-Za-z0-9\-]{10,}\b"),
            ("slack-webhook", r"https://hooks\.slack\.com/services/[A-Za-z0-9/_\-]+"),
            ("google-api", r"\bAIza[0-9A-Za-z_\-]{35}\b"),
            ("openai-anthropic", r"\bsk-(?:ant-|proj-|svcacct-|admin-)?[A-Za-z0-9_\-]{20,}\b"),
            ("stripe", r"\b(?:sk|rk|pk)_(?:live|test)_[A-Za-z0-9]{16,}\b"),
            ("jwt", r"\beyJ[A-Za-z0-9_\-]{8,}\.eyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}"),
            ("telegram-bot", r"\b\d{8,10}:AA[A-Za-z0-9_\-]{33}\b"),
            ("yandex-cloud", r"\b(?:AQVN[A-Za-z0-9_\-]{35,38}|y[0-3]_[A-Za-z0-9_\-]{55}|t1\.[A-Za-z0-9_\-]+=*\.[A-Za-z0-9_\-]{86}=*)"),
            ("npm", r"\bnpm_[A-Za-z0-9]{36}\b"),
            ("pypi", r"\bpypi-AgEIcHlwaS5vcmc[A-Za-z0-9_\-]{50,}"),
            ("hashicorp-vault", r"\bhv[sbr]\.[A-Za-z0-9_\-]{24,}\b"),
            ("sendgrid", r"\bSG\.[A-Za-z0-9_\-]{22}\.[A-Za-z0-9_\-]{43}\b"),
            ("azure-storage", r"AccountKey=[A-Za-z0-9+/=]{40,}"),
        ]
        .into_iter()
        .map(|(n, p)| (n, Regex::new(p).expect("valid secret regex")))
        .collect();
        Self {
            known,
            auth: Regex::new(r"(?i)\b(?:bearer|basic|token|apikey|api-key)[ \t]+([A-Za-z0-9._~+/\-]{16,}=*)")
                .expect("valid regex"),
            credential: Regex::new(concat!(
                r"(?i)\b(?:access[ _-]secret|client[ _-]secret|api[ _-]secret|",
                r"(?:active|live|service)[ _-]credential|ключ доступа|секрет доступа|токен доступа)",
                r"(?:[ \t]+(?:for|для)(?:[ \t]+[a-zа-яё-]+){1,4})?",
                r"(?:[ \t]*[:=][ \t]*|[ \t]+(?:is[ \t]+)?)['\x22\x60]?",
                r"([a-z0-9_~+/-]{12,256}={0,2})"
            )).expect("credential in a handover"),
            entropy: Regex::new(r"[A-Za-z0-9+/_\-]{20,}={0,2}").expect("valid regex"),
            password_token: Regex::new(r"[A-Za-z0-9!@#$%^&*+~=?_\-]{12,128}").expect("valid regex"),
            uuid: Regex::new(r"(?i)^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$").expect("valid regex"),
            public_metadata: Regex::new(r"(?i)(?:\.(?:py|md|rs|js|ts|json|yaml|yml|txt)\?ref=[a-f0-9]{7,64}\b|\bMDEwOlJlcG9zaXRvcnk[A-Za-z0-9+/]{8,}={0,2})").expect("metadata regex"),
        }
    }

    fn high_entropy(&self, s: &str, lex: &Lexicon) -> Option<f32> {
        if self.uuid.is_match(s) || s.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let upper = s.chars().filter(char::is_ascii_uppercase).count();
        let lower = s.chars().filter(char::is_ascii_lowercase).count();
        let digit = s.chars().filter(char::is_ascii_digit).count();
        if upper < 2 || lower < 2 || digit < 2 {
            return None;
        }
        // Длинные серии строчных букв — признак идентификатора, если нет частых переходов классов.
        let mut max_lower_run = 0;
        let mut run = 0;
        for c in s.chars() {
            run = if c.is_ascii_lowercase() { run + 1 } else { 0 };
            max_lower_run = max_lower_run.max(run);
        }
        let max_allowed_run = if s.len() >= 24 { 7 } else { 6 };
        if max_lower_run >= max_allowed_run {
            return None;
        }
        let parts = s.split(['-', '_', '/']).filter(|p| !p.is_empty()).count();
        if parts >= 4 {
            return None;
        }
        // Если токен состоит преимущественно из словарных слов (camelCase / snake_case), пропускаем.
        let camel_words = kaponir_core::lexicon::split_camel(s);
        if camel_words.len() >= 2 {
            let known_bytes: usize = camel_words
                .iter()
                .filter(|w| w.len() >= 4 && lex.is_word(&w.to_lowercase()))
                .map(|w| w.len())
                .sum();
            if known_bytes * 2 >= s.len() {
                return None;
            }
        }
        let e = sliding_window_entropy(s, 18);
        let threshold = if s.len() >= 24 { 3.7 } else { 3.85 };
        (e >= threshold).then_some(e)
    }

    /// Распознавание сложных паролей со спецсимволами (`Xd13*8sdasdhujNsda!#fsd` и др.)
    /// по разнообразию классов символов, числу переходов между классами и скользящей энтропии Шеннона.
    fn complex_password(&self, s: &str) -> Option<f32> {
        if s.len() < 12
            || crate::is_placeholder(s)
            || self.uuid.is_match(s)
            || s.starts_with("--")
            || s.contains("://")
        {
            return None;
        }
        let upper = s.chars().filter(char::is_ascii_uppercase).count();
        let lower = s.chars().filter(char::is_ascii_lowercase).count();
        let digit = s.chars().filter(char::is_ascii_digit).count();
        let special = s.chars().filter(|&c| PASSWORD_SPECIALS.contains(c)).count();
        if special == 0 {
            return None;
        }
        let classes = (upper > 0) as usize
            + (lower > 0) as usize
            + (digit > 0) as usize
            + (special > 0) as usize;
        let transitions = class_transitions(s);
        let win_e = sliding_window_entropy(s, 16);

        // 4 класса символов (строчные + заглавные + цифры + спецсимволы пароля)
        if classes == 4 && s.len() >= 12 && transitions >= 4 && win_e >= 3.25 {
            return Some(win_e);
        }
        // 3 класса символов (включая хотя бы 2 спецсимвола или высокую энтропию) при длине >= 14
        if classes >= 3
            && s.len() >= 14
            && (special >= 2 || digit >= 2)
            && transitions >= 5
            && win_e >= 3.45
        {
            return Some(win_e);
        }
        None
    }
}

// Filter the statistical heuristics only at the exact metadata location.
// A token with the same spelling in a command, header or credential field
// still passes through all ordinary detectors.
fn structured_metadata(text: &str, start: usize, end: usize) -> bool {
    let raw = &text[start..end];
    let tail = &text[end..];
    if raw.len() == 29
        && raw.starts_with("sh_")
        && raw[3..].bytes().all(|b| b.is_ascii_alphanumeric())
        && text[..start].ends_with("<background-result kind=\"shell\" id=\"")
        && tail.starts_with("\" state=\"completed\" command=\"")
    {
        return true;
    }
    if let Some(id) = raw
        .strip_prefix('/')
        .and_then(|s| s.strip_suffix("/events"))
        && tail.starts_with(".jsonl")
        && text[..start].ends_with('…')
        && id.split_once('-').is_some_and(|(key, short)| {
            key.len() == 16
                && key
                    .bytes()
                    .all(|b| b.is_ascii_digit() || b.is_ascii_uppercase())
                && short.len() == 6
                && short.bytes().all(|b| b.is_ascii_hexdigit())
        })
    {
        return true;
    }
    // A high-entropy heuristic can start at the port of an API URL.
    if let Some((port, _)) = raw.split_once('/')
        && port.parse::<u16>().is_ok()
        && text[..start].ends_with(':')
    {
        return crate::web::api_operation(text, start + port.len() + 1, end);
    }
    false
}

impl Recognizer for Secrets {
    fn id(&self) -> &str {
        ID
    }

    fn analyze(&self, input: &Input<'_>, ctx: &AnalyzeCtx<'_>, out: &mut Vec<Candidate>) {
        let text = input.text;
        records::analyze(text, out);
        let metadata: Vec<_> = self
            .public_metadata
            .find_iter(text)
            .map(|m| (m.start(), m.end()))
            .collect();
        for (name, re) in &self.known {
            for m in re.find_iter(text) {
                let (mut s, e) = (m.start(), m.end());
                if *name == "azure-storage" {
                    s += "AccountKey=".len();
                }
                out.push(
                    Candidate::new(s, e, "SECRET", Category::Credential, ID, 0.98)
                        .hard()
                        .with_evidence(format!("format:{name}"), 1.0),
                );
            }
        }
        for cap in PEM.captures_iter(text) {
            let body = cap.get(2).expect("group 2");
            let mut generic_end = body.end();
            if ctx.lexicon.whole_rsa_private_key
                && let Some(range) = rsa_range(text, &cap)
            {
                let start = range.start;
                out.push(
                    Candidate::new(start, range.end, "RSA", Category::Credential, ID, 0.99)
                        .hard()
                        .with_evidence("format:rsa-pem", 1.0),
                );
                generic_end = start.max(body.start());
            }
            let generic = &text[body.start()..generic_end];
            let trimmed = generic.trim();
            if !trimmed.is_empty() {
                let start = body.start() + generic.len() - generic.trim_start().len();
                out.push(
                    Candidate::new(
                        start,
                        start + trimmed.len(),
                        "SECRET",
                        Category::Credential,
                        ID,
                        0.99,
                    )
                    .hard()
                    .with_evidence("format:pem", 1.0),
                );
            }
        }
        for cap in self.auth.captures_iter(text) {
            let v = cap.get(1).expect("group 1");
            if crate::is_placeholder(v.as_str()) {
                continue;
            }
            out.push(
                Candidate::new(v.start(), v.end(), "SECRET", Category::Credential, ID, 0.95)
                    .hard()
                    .with_evidence("format:auth-header", 1.0),
            );
        }
        // Short service keys can be below the entropy threshold. Require
        // an explicit credential role plus a complete, mixed-case value.
        for cap in self.credential.captures_iter(text) {
            let value = cap.get(1).unwrap();
            let key = value.as_str();
            let tail = &text[value.end()..];
            let tail = tail.strip_prefix('.').unwrap_or(tail);
            if key.bytes().any(|b| b.is_ascii_uppercase())
                && key.bytes().any(|b| b.is_ascii_lowercase())
                && key.bytes().any(|b| b.is_ascii_digit())
                && !key.starts_with('/')
                && tail
                    .chars()
                    .next()
                    .is_none_or(|c| c.is_whitespace() || "'\x22\x60,;)]}".contains(c))
            {
                out.push(
                    Candidate::new(
                        value.start(),
                        value.end(),
                        "SECRET",
                        Category::Credential,
                        ID,
                        0.98,
                    )
                    .hard()
                    .with_evidence("credential-role", 1.0),
                );
            }
        }
        for m in self.password_token.find_iter(text) {
            if metadata.iter().any(|&(a, b)| m.start() < b && a < m.end()) {
                continue;
            }
            let (mut s, mut e) = (m.start(), m.end());
            // Если токен имеет вид KEY=VALUE (например, в env или командной строке), оцениваем само значение.
            let raw = &text[s..e];
            if let Some(eq_pos) = raw.find('=') {
                let prefix = &raw[..eq_pos];
                if !prefix.is_empty()
                    && prefix
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                {
                    s += eq_pos + 1;
                }
            }
            // Отсекаем одиночный завершающий знак вопроса/восклицания в конце предложения,
            // если внутри токена больше нет спецсимволов пароля.
            while e > s && text.as_bytes()[e - 1].is_ascii_punctuation() {
                let last = text.as_bytes()[e - 1] as char;
                let inner_specials = text[s..e - 1]
                    .chars()
                    .filter(|&c| PASSWORD_SPECIALS.contains(c))
                    .count();
                if (last == '?' || last == '!') && inner_specials == 0 {
                    e -= 1;
                } else {
                    break;
                }
            }
            if e <= s || !word_bounded(text, s, e) {
                continue;
            }
            let candidate_str = &text[s..e];
            if let Some(ent) = self.complex_password(candidate_str) {
                if structured_metadata(text, s, e) {
                    continue;
                }
                if let Some(value) = query_start(text, s, candidate_str, ctx.lexicon) {
                    s = value;
                }
                out.push(
                    Candidate::new(s, e, "SECRET", Category::Credential, ID, 0.92)
                        .hard()
                        .with_evidence(format!("password-entropy:{ent:.2}"), 1.2),
                );
            }
        }
        for m in self.entropy.find_iter(text) {
            if metadata.iter().any(|&(a, b)| m.start() < b && a < m.end()) {
                continue;
            }
            if !word_bounded(text, m.start(), m.end()) {
                continue;
            }
            if out.iter().any(|c| c.start <= m.start() && m.end() <= c.end) {
                continue;
            }
            if let Some(e) = self.high_entropy(m.as_str(), ctx.lexicon) {
                if structured_metadata(text, m.start(), m.end()) {
                    continue;
                }
                out.push(
                    Candidate::new(m.start(), m.end(), "SECRET", Category::Credential, ID, 0.65)
                        .with_evidence(format!("entropy:{e:.2}"), (e - 3.7) * 1.5),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_complex_password_without_keyword_prefix() {
        let lex = Lexicon::default();
        let secrets = Secrets::new();
        let text = "Подключись к базе, используй Xd13*8sdasdhujNsda!#fsd для входа.";
        let mut out = Vec::new();
        secrets.analyze(&Input::text(text), &AnalyzeCtx::new(&lex), &mut out);
        let found: Vec<&str> = out.iter().map(|c| &text[c.start..c.end]).collect();
        assert!(
            found.contains(&"Xd13*8sdasdhujNsda!#fsd"),
            "Expected password to be detected without prefix, got: {found:?}"
        );
        let cand = out
            .iter()
            .find(|c| &text[c.start..c.end] == "Xd13*8sdasdhujNsda!#fsd")
            .unwrap();
        assert_eq!(cand.kind, "SECRET");
        assert_eq!(cand.category, Category::Credential);
        assert!(cand.hard);
    }

    #[test]
    fn ignores_ordinary_words_and_questions() {
        let lex = Lexicon::default();
        let secrets = Secrets::new();
        let text = "Почему система работает нестабильно? Проверьте конфигурацию!";
        let mut out = Vec::new();
        secrets.analyze(&Input::text(text), &AnalyzeCtx::new(&lex), &mut out);
        assert!(out.is_empty(), "Unexpected candidates: {out:?}");
    }

    #[test]
    fn git_references_and_repository_ids_are_not_entropy_passwords() {
        let text = "https://github.com/acme/repo/file.py?ref=a7acf7442f68a01bff5fbbb028ad357ac88dfb49 file.md?ref=fc3c0ffa989a3860cda84ef5198226410e1ec6ed MDEwOlJlcG9zaXRvcnkxMjY1MTM3NzI2";
        let lex = Lexicon::default();
        let mut out = Vec::new();
        Secrets::new().analyze(&Input::text(text), &AnalyzeCtx::new(&lex), &mut out);
        assert!(out.is_empty(), "{out:?}");
        let text = "Bearer ghp_1234567890abcdefghijklmnopqrstuvwx123456";
        Secrets::new().analyze(&Input::text(text), &AnalyzeCtx::new(&lex), &mut out);
        assert!(out.iter().any(|c| c.hard));
    }
}
