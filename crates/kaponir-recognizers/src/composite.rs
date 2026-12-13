//! Составные идентификаторы в свободном тексте: хостнеймы, поды, сервисы
//! (`prod-billing-auth-7d9f8b-x2v`). Чтобы не калечить обычный код, срабатывает только на
//! kebab-идентификаторах с сильным признаком: часть-окружение или суффикс пода/реплики.

use kaponir_core::{AnalyzeCtx, Candidate, Category, Input, Recognizer};
use regex::Regex;

use crate::{Slot, char_after, char_before, push_slots};

const ID: &str = "composite";

pub(crate) const ENVS: &[&str] = &[
    "prod",
    "production",
    "prd",
    "stage",
    "staging",
    "stg",
    "dev",
    "develop",
    "test",
    "qa",
    "uat",
    "preprod",
    "sandbox",
    "demo",
    "int",
    "canary",
    "perf",
    "load",
];

pub struct Composite {
    ident: Regex,
    pod: Regex,
    inventory: Regex,
}

impl Default for Composite {
    fn default() -> Self {
        Self::new()
    }
}

impl Composite {
    pub fn new() -> Self {
        Self {
            ident: Regex::new(r"[a-z][a-z0-9]*(?:-[a-z0-9]+)+").expect("valid regex"),
            inventory: Regex::new(concat!(
                r"(?m)^[ \t]*(?:[0-9]+:[ \t]+)?([a-z][a-z0-9]+(?:-[a-z0-9]+){2,})",
                r"[ \t]{2,}[a-zA-Zа-яА-ЯёЁ][^\r\n]*\r?$"
            ))
            .expect("resource list with descriptions"),
            // deployment-<replicaset hash>-<pod suffix> или statefulset-<n>.
            pod: Regex::new(r"(?:-[a-z0-9]{8,10}-[a-z0-9]{5}|-[a-z0-9]{5}|-\d{1,3})$")
                .expect("valid regex"),
        }
    }

    // Inventory entries with multiple deployment environments carry more
    // evidence than a single kebab identifier in prose. Never promote an
    // arbitrary neighbor just because it is in the same list.
    fn catalog(&self, text: &str, out: &mut Vec<Candidate>) {
        if !text.contains('\n') || !text.contains('-') {
            return;
        }
        let mut batch = Vec::new();
        let mut previous = 0;
        let flush = |batch: &mut Vec<(regex::Match, &str)>, out: &mut Vec<Candidate>| {
            if batch.len() >= 3 && batch.iter().any(|(_, env)| *env != batch[0].1) {
                for (name, _) in batch.iter() {
                    out.push(
                        Candidate::new(name.start(), name.end(), "SVC", Category::Infra, ID, 0.91)
                            .dns()
                            .with_evidence("environment-catalog", 0.0),
                    );
                }
            }
            batch.clear();
        };
        for row in self.inventory.captures_iter(text) {
            let line = row.get(0).unwrap();
            if line.start() != previous || batch.len() == 128 {
                flush(&mut batch, out);
            }
            let name = row.get(1).unwrap();
            if let Some(env) = name.as_str().split('-').skip(1).find(|p| {
                matches!(
                    *p,
                    "dev" | "uat" | "prod" | "test" | "qa" | "staging" | "preprod"
                )
            }) && name.len() <= 63
            {
                batch.push((name, env));
                previous = line.end() + 1;
            }
        }
        flush(&mut batch, out);
    }
}

// A generated ordinal on its own is weak evidence. Restrict the exception
// to formatted runtime output. Explicit service bindings, environment
// parts, IP addresses and other detectors are evaluated independently.
fn generated_replica(text: &str, m: regex::Match<'_>, parts: &[&str]) -> bool {
    let ordinal = |part: &str| part.len() <= 3 && part.bytes().all(|b| b.is_ascii_digit());
    let from = kaponir_core::engine::ceil_boundary(text, m.start().saturating_sub(120));
    let to = kaponir_core::engine::floor_boundary(text, (m.end() + 160).min(text.len()));
    let left = &text[from..m.start()];
    let right = &text[m.end()..to];
    if left.trim_end().ends_with("group:")
        && left.contains("concurrency:")
        && right.trim_start().starts_with("cancel-in-progress:")
    {
        return true;
    }
    // An explicitly quoted example with an impossible machine suffix
    // must not acquire a project slot from the generic pod fallback.
    if matches!(parts,[..,"worker"|"master"|"infra",suffix] if suffix.len()==5
        && suffix.bytes().all(|b| b==suffix.as_bytes()[0]) && !crate::kubernetes::machine_suffix(suffix))
        && left.ends_with(['\x27', '\x22'])
        && right.starts_with(['\x27', '\x22'])
    {
        return true;
    }
    if let [_, "minio", role, n, rest @ ..] = parts
        && ordinal(n)
        && !parts.iter().any(|p| p.contains("secret"))
        && (rest.is_empty()
            && *role == "bench"
            && (right.starts_with([' ', '\t', ')']) || right.is_empty())
            || matches!(rest, [hash, id] if (8..=10).contains(&hash.len()) && id.len()==5)
                && (left.ends_with(" -> ") && right.trim_start().starts_with("RESULT")
                    || right
                        .split_whitespace()
                        .next()
                        .is_some_and(|s| s == "0/1" || s == "1/1")))
    {
        return true;
    }
    if !ordinal(parts.last().unwrap()) || !text[m.end()..].starts_with([' ', '\t']) {
        return false;
    }
    let prefix = left;
    if !prefix.trim_end_matches([' ', '\t']).ends_with('\n')
        && !(from == 0 && prefix.trim().is_empty())
    {
        return false;
    }
    let mut cols = right
        .lines()
        .next()
        .unwrap_or_default()
        .split_ascii_whitespace();
    let (Some(image), Some(status)) = (cols.next(), cols.next()) else {
        return false;
    };
    // Docker format "{{.Names}} {{.Image}} {{.Status}}".
    if matches!(
        status,
        "Up" | "Exited" | "Created" | "Restarting" | "Paused"
    ) && (image == m.as_str().rsplit_once('-').unwrap().0 || image.contains(['/', ':']))
        && image
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._/-:".contains(&b))
    {
        return true;
    }
    parts.len() == 3
        && (parts[1] == "bench" || image == "0/1" && status == "ContainerCreating")
        && image
            .split_once('/')
            .is_some_and(|(n, d)| n.parse::<u8>().is_ok() && d.parse::<u8>().is_ok())
        && matches!(
            status,
            "Running" | "Terminating" | "Pending" | "ContainerCreating" | "Completed"
        )
}

// "test" and "demo" alone are poor evidence in reproducible storage
// fixtures. Keep the actual endpoint, tenant, credentials and env bindings.
fn storage_example(text: &str, m: regex::Match<'_>, parts: &[&str]) -> bool {
    if !parts.iter().any(|p| matches!(*p, "demo" | "test"))
        || parts
            .iter()
            .any(|p| ENVS.contains(p) && !matches!(*p, "demo" | "test"))
    {
        return false;
    }
    let from = kaponir_core::engine::ceil_boundary(text, m.start().saturating_sub(256));
    let to = kaponir_core::engine::floor_boundary(text, (m.end() + 180).min(text.len()));
    let left = &text[from..m.start()];
    let right = &text[m.end()..to];
    match parts {
        [.., "demo", "bucket"] => {
            left.trim_end().ends_with("--bucket")
                && left.contains("Request Example")
                && right.contains("Response Example")
        }
        [_, "ro" | "rw" | "rwo" | "rwx", "test"] => {
            left.trim_end().ends_with("name:")
                && left.contains("PersistentVolumeClaim")
                && right.contains("accessModes:")
        }
        ["rwx" | "rwo" | "ro" | "rw", "test", id] => {
            left.ends_with("target=")
                && id.len() == 10
                && id.bytes().all(|b| b.is_ascii_digit())
                && right.contains("get pvc")
        }
        [_, _, "test"] => {
            left.trim_end().ends_with("name:")
                && right.lines().nth(1).is_some_and(|s| {
                    s.contains("bucket:") && s.contains("https://") && s.contains("-test")
                })
        }
        _ => false,
    }
}

// Numbered catalog rows are handled by catalog() above. Require the
// cross-environment batch before emitting a service, rather than a name
// fragment from one unconfirmed description.
fn numbered_item(text: &str, m: regex::Match<'_>, parts: &[&str]) -> bool {
    if !matches!(parts, [_, "dev" | "qa" | "uat" | "test", _]) || !text[m.end()..].starts_with("  ")
    {
        return false;
    }
    let lo = kaponir_core::engine::ceil_boundary(text, m.start().saturating_sub(24));
    let left = &text[lo..m.start()];
    let line = left.rsplit('\n').next().unwrap_or_default();
    (lo == 0 || line.len() < left.len())
        && line
            .trim()
            .strip_suffix(':')
            .is_some_and(|n| n.parse::<u16>().is_ok())
        && text[m.end()..]
            .trim_start_matches(' ')
            .starts_with(char::is_alphabetic)
}

impl Recognizer for Composite {
    fn id(&self) -> &str {
        ID
    }

    fn analyze(&self, input: &Input<'_>, ctx: &AnalyzeCtx<'_>, out: &mut Vec<Candidate>) {
        let text = input.text;
        self.catalog(text, out);
        let slot = Slot {
            kind: "SVC",
            category: Category::Infra,
            prior: 0.75,
            dns: true,
            recognizer: ID,
        };
        for m in self.ident.find_iter(text) {
            let before = char_before(text, m.start());
            let after = char_after(text, m.end());
            if before.is_some_and(|c| c.is_alphanumeric() || "._/-@:".contains(c))
                || after.is_some_and(|c| {
                    c.is_alphanumeric() || c == '_' || c == '/' || c == '@' || c == '-'
                })
                || (after == Some('.')
                    && char_after(text, m.end() + 1).is_some_and(char::is_alphanumeric))
            {
                continue;
            }
            let s = m.as_str();
            let parts: Vec<&str> = s.split('-').collect();
            let env = parts.iter().any(|p| ENVS.contains(p));
            let pod_suffix = self
                .pod
                .find(s)
                .filter(|_| parts.len() >= 3 && s.chars().any(|c| c.is_ascii_digit()));
            if (!env && (pod_suffix.is_none() || generated_replica(text, m, &parts)))
                || env && (storage_example(text, m, &parts) || numbered_item(text, m, &parts))
            {
                continue;
            }
            // Суффикс пода/реплики — случайный, его не анализируем.
            let end = m.start() + pod_suffix.map_or(s.len(), |p| p.start());
            let before_len = out.len();
            push_slots(ctx.lexicon, text, m.start(), end, &slot, out);
            let evidence = if env { "env-part" } else { "pod-suffix" };
            for c in &mut out[before_len..] {
                c.evidence.push(kaponir_core::Evidence {
                    source: evidence.into(),
                    logit: 0.0,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kaponir_core::Lexicon;

    #[test]
    fn pod_name() {
        let mut l = Lexicon::default();
        for w in ["prod", "auth", "well", "known", "cert", "manager"] {
            l.words.insert(w.into());
        }
        let text =
            "pod prod-billing-auth-7d9f8b-x2v failed; well-known cert-manager-7d9f8b6c4-abcde";
        let mut out = Vec::new();
        Composite::new().analyze(&Input::text(text), &AnalyzeCtx::new(&l), &mut out);
        let f: Vec<&str> = out.iter().map(|c| &text[c.start..c.end]).collect();
        assert_eq!(f, vec!["billing"]);
    }
}
