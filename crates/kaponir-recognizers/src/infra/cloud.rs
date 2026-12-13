//! Structured cloud resources. Preserve the field keys, identifiers of
//! public providers and placeholders in example URLs.
use super::emit;
use kaponir_core::{Candidate, Lexicon};
use regex::Regex;
use std::sync::LazyLock;

pub(super) struct Cloud {
    service_key: Regex,
    mount: Regex,
    vault: Regex,
    config: Regex,
    route: Regex,
}

impl Default for Cloud {
    fn default() -> Self {
        Self {
            service_key: Regex::new(concat!(
                r#"["']id["']\s*:\s*["']([a-z0-9]{20})["']\s*,\s*"#,
                r#"["']service_account_id["']\s*:\s*["']([a-z0-9]{20})["']"#
            )).expect("service account key pair"),
            mount: Regex::new(r"\bkv/(kubernetes-[a-z0-9-]+)/data/").expect("Vault KV mount"),
            vault: Regex::new(
                r"\bkv/[^/\s]+/data/(?:ns|namespace|[a-z])/([a-z0-9]+-[a-z0-9-]+)/secret\b"
            ).expect("Vault KV namespace"),
            config: Regex::new(concat!(
                r#"(?m)^[ \t]*(?:[0-9]+:[ \t]+)?(?:export[ \t]+)?(AUTH_URL|API_URL)[ \t]*=[ \t]*["']?"#,
                r#"(https://([a-z0-9.-]+)(?::([0-9]{1,5}))?/(?:api/)?v[1-9][0-9]*/[a-z0-9_/-]+)["']?[ \t]*\r?$"#
            )).expect("versioned service endpoint"),
            route: Regex::new(
                r#"(?m)^[ \t]*"(/data-path/s3/[a-z0-9]+(?:[-/][a-z0-9]+){1,8})"[ \t]*\r?$"#
            ).expect("storage routing table"),
        }
    }
}

static BUCKET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"((?:\bhttps://([a-z0-9.-]+))?/(?:api/)?v[1-9][0-9]*/s3/[a-z0-9-]+/buckets?)",
        r"/([a-z0-9]+-[a-z0-9-]+)"
    ))
    .expect("named S3 bucket")
});

fn valid_bucket(name: &str) -> bool {
    valid_label(name) && !name.starts_with("example-")
}

// Called by the credential recognizer only for an HTTP URL with a known
// secret key. Use precisely the same route and exact name as the cloud rule.
pub(crate) fn storage_bucket(url: &str, name: &str) -> bool {
    valid_bucket(name)
        && BUCKET
            .captures(url)
            .is_some_and(|m| m.get(0).unwrap().as_str() == url && &m[3] == name)
}

fn valid_label(name: &str) -> bool {
    !name.is_empty() && name.len() <= 63 && !name.starts_with('-') && !name.ends_with('-')
}

fn provider<'a>(host: &'a str, lex: &Lexicon) -> Option<&'a str> {
    if host.len() > 253 || !host.split('.').all(valid_label) {
        return None;
    }
    let (parent, tld) = host.rsplit_once('.')?;
    let (_, domain) = parent.rsplit_once('.')?;
    let scope = &host[parent.len() - domain.len()..];
    if !lex.tlds.contains(tld)
        || lex.public_domains.contains(scope)
        || lex.public_domains.contains(host)
        || lex.suffixes.contains(scope)
        || matches!(domain, "example" | "invalid" | "localhost")
        || matches!(tld, "example" | "invalid" | "test")
    {
        return None;
    }
    Some(scope)
}

impl Cloud {
    pub(super) fn analyze(&self, text: &str, lex: &Lexicon, out: &mut Vec<Candidate>) {
        if text.contains("service_account_id") {
            for pair in self.service_key.captures_iter(text) {
                if [&pair[1], &pair[2]].iter().all(|s| {
                    s.bytes().any(|c| c.is_ascii_digit())
                        && s.bytes().any(|c| c.is_ascii_alphabetic())
                }) {
                    for i in [1, 2] {
                        emit(out, pair.get(i).unwrap(), "ID", "service-account-key");
                    }
                }
            }
        }
        if text.contains("kv/") && text.contains("/data/") {
            for row in self
                .mount
                .captures_iter(text)
                .chain(self.vault.captures_iter(text))
            {
                let name = row.get(1).unwrap();
                if valid_label(name.as_str()) {
                    emit(out, name, "PATH", "vault-kv-path");
                }
            }
        }
        if text.contains("/s3/") {
            if text.contains("-storage.") {
                scoped_storage(text, out);
            }
            for row in BUCKET.captures_iter(text) {
                let name = row.get(3).unwrap();
                if valid_bucket(name.as_str())
                    && text[name.end()..]
                        .chars()
                        .next()
                        .is_none_or(|c| c.is_whitespace() || "'\x22\x60?/#\\".contains(c))
                {
                    emit(out, name, "BUCKET", "storage-api-bucket");
                    if row
                        .get(2)
                        .is_some_and(|host| provider(host.as_str(), lex).is_some())
                    {
                        emit(out, row.get(1).unwrap(), "ENDPOINT", "storage-api-base");
                    }
                }
            }
            if text.contains("/data-path/s3/") {
                let mut last = None::<regex::Match<'_>>;
                let mut emitted = false;
                for row in self.route.captures_iter(text) {
                    let path = row.get(1).unwrap();
                    if let Some(prev) = last
                        && prev.as_str() != path.as_str()
                        && text[prev.end()..path.start()].trim_matches([' ', '\t', '"', '\r'])
                            == "\n"
                    {
                        if !emitted {
                            emit(out, prev, "PATH", "storage-route-table");
                        }
                        emit(out, path, "PATH", "storage-route-table");
                        emitted = true;
                    } else {
                        emitted = false;
                    }
                    last = Some(path);
                }
            }
        }
        if !text.contains("AUTH_URL") || !text.contains("API_URL") {
            return;
        }
        // Require the paired settings of a service on the same domain. Don't
        // turn an arbitrary URL, query, fragment or userinfo into one mask.
        let mut previous: Option<(bool, regex::Match, Option<&str>)> = None;
        for row in self.config.captures_iter(text) {
            let url = row.get(2).unwrap();
            let valid_port = row
                .get(4)
                .is_none_or(|m| m.as_str().parse::<u16>().is_ok_and(|n| n > 0));
            let scope = provider(row.get(3).unwrap().as_str(), lex).filter(|_| valid_port);
            let auth = &row[1] == "AUTH_URL";
            if let Some((key, other, domain)) = previous
                && key != auth
                && domain == scope
                && scope.is_some()
                && url.start() - other.end() < 256
                && text[other.end()..url.start()]
                    .bytes()
                    .filter(|&b| b == b'\n')
                    .count()
                    == 1
            {
                emit(out, other, "ENDPOINT", "paired-service-urls");
                emit(out, url, "ENDPOINT", "paired-service-urls");
                previous = None;
            } else {
                previous = Some((auth, url, scope));
            }
        }
    }
}

// A copied storage route may have a hidden authority or a hidden tenant.
// The segments are role-bound. Do not infer an organization from a
// provider's public host or include credentials in the matched interval.
fn scoped_storage(text: &str, out: &mut Vec<Candidate>) {
    static URL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"https://([A-Za-z0-9\[\].-]+-storage\.[A-Za-z0-9\[\].-]+)/(?:api/)?v[1-9][0-9]*/s3/",
            r"([a-z0-9-]+|\[[A-Z]+\]|ANON_[A-Z]+_[0-9]+)/buckets?/([a-z0-9-]+|<[^>\n]{1,40}>)"
        ))
        .unwrap()
    });
    for row in URL.captures_iter(text) {
        if row[1].contains(".example.") || row[1].ends_with(".example") {
            continue;
        }
        if !row[1].contains('[') && !row[2].starts_with('[') && !row[2].starts_with("ANON_") {
            continue;
        }
        let name = row.get(2).unwrap();
        if !name.as_str().starts_with('[')
            && !name.as_str().starts_with("ANON_")
            && !matches!(
                name.as_str(),
                "public"
                    | "default"
                    | "user"
                    | "admin"
                    | "test"
                    | "sample"
                    | "example"
                    | "demo"
                    | "ops"
            )
            && name.len() >= 4
            && valid_label(name.as_str())
        {
            emit(out, name, "PATH", "storage-tenant");
        }
        let bucket = row.get(3).unwrap();
        if valid_bucket(bucket.as_str())
            && bucket.as_str().ends_with("-file-storage")
            && text[bucket.end()..]
                .chars()
                .next()
                .is_none_or(|c| c.is_whitespace() || "'\x22\x60?/#\\".contains(c))
        {
            emit(out, bucket, "BUCKET", "storage-api-bucket");
        }
    }
}
