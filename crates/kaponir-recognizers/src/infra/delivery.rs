//! Linkable deployment references. Require a Git role, a structured
//! synchronization status or a named cluster, not a date or arbitrary hash.
use super::emit;
use kaponir_core::Candidate;
use regex::Regex;

pub(super) struct Delivery {
    ticket_shape: Regex,
    ticket: Regex,
    revision: Regex,
    context: Regex,
    cluster: Regex,
    project: Regex,
    environment: Regex,
}

impl Default for Delivery {
    fn default() -> Self {
        Self {
            // The full expression contains a Unicode boundary and a dated
            // Git log alternative. Almost every log has hyphens, very few
            // have even the ASCII prefix of a work item.
            ticket_shape: Regex::new(r"(?-u)[A-Z][A-Z0-9]{1,11}-[1-9]").expect("ticket fragment"),
            ticket: Regex::new(concat!(
                r"(?m)(?:\b(?:origin/|refs/heads/|[Bb]ranch[ \t]+[\x60'\x22]?)",
                r"|^[0-9a-f]{7,40} [0-9]{4}-[0-9]{2}-[0-9]{2} [0-9]{2}:[0-9]{2}:[0-9]{2} [+-][0-9]{4} ",
                r"(?:[a-zA-Z]+ )?)([A-Z][A-Z0-9]{1,11}-[1-9][0-9]{0,7})\b"
            )).expect("work item in Git output"),
            revision: Regex::new(concat!(
                r"(?m)(?:\bsync=(?:Synced|OutOfSync)\||\b(?:Synced|OutOfSync) rev=)",
                r"([0-9a-f]{40}|[0-9a-f]{64})(?:\|| health=)",
                r"(?:Healthy|Suspended|Progressing|Degraded|Missing|Unknown)\b",
                r"|^([0-9a-f]{40}|[0-9a-f]{64})[\t|]refs/(?:tags|heads)/[a-zA-Z0-9._/-]+[ \t]*\r?$"
            )).expect("sync or remote revision"),
            context: Regex::new(concat!(
                r"\b[a-z0-9-]+/(api-[a-z0-9]+(?:-[a-z0-9]+){2,}):(?:6443|8443)/",
                r"([a-zA-Z0-9._@-]+)"
            )).expect("OpenShift context"),
            cluster: Regex::new(concat!(
                r"(?i)\b(?:OpenShift|Kubernetes|K8s) cluster [\x60\x22']([a-z0-9-]+)[\x60\x22'], namespace\b",
                r"|\bpath=kubernetes/[a-z0-9-]+/([a-z0-9-]+)[ \t]+role="
            )).expect("named cluster"),
            project: Regex::new(concat!(
                r"\bproject:[ \t]+([a-z][a-z0-9-]{2,62})",
                r"(?:[\x60, \t]*(?:\r?\n|\\n)?[\x60 \t]*env:[ \t]+([a-z]+)\b)?"
            )).expect("project in environment"),
            environment: Regex::new(concat!(
                r"ssh://git@[a-zA-Z0-9.-]+(?::[0-9]{1,5})?/[a-zA-Z0-9_./-]+/",
                r"([a-z0-9-]+-environment)/([a-z0-9-]+)"
            )).expect("environment repository"),
        }
    }
}

fn complete(tail: &str) -> bool {
    tail.chars()
        .next()
        .is_none_or(|c| c.is_whitespace() || "'\x22\x60,):".contains(c))
}

impl Delivery {
    pub(super) fn analyze(&self, text: &str, out: &mut Vec<Candidate>) {
        if text.contains('-') && self.ticket_shape.is_match(text) {
            for cap in self.ticket.captures_iter(text) {
                let ticket = cap.get(1).unwrap();
                let prefix = ticket.as_str().split_once('-').unwrap().0;
                if !matches!(
                    prefix,
                    "ISO" | "RFC" | "CVE" | "CWE" | "UTF" | "SHA" | "AES" | "TLS"
                ) && complete(&text[ticket.end()..])
                {
                    emit(out, ticket, "ID", "git-work-item");
                }
            }
        }
        if text.contains("Synced") || text.contains("OutOfSync") || text.contains("refs/") {
            for cap in self.revision.captures_iter(text) {
                let revision = cap.get(1).or_else(|| cap.get(2)).unwrap();
                if revision.as_str().bytes().any(|b| b.is_ascii_alphabetic()) {
                    emit(out, revision, "ID", "delivery-revision");
                }
            }
        }
        if text.contains("/api-") {
            for cap in self.context.captures_iter(text) {
                let host = cap.get(1).unwrap();
                if host.len() <= 63 && host.as_str().bytes().any(|c| c.is_ascii_digit()) {
                    emit(out, host, "HOST", "cluster-api-context");
                    let account = cap.get(2).unwrap();
                    if account
                        .as_str()
                        .bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
                        && (3..=32).contains(&account.len())
                        && !matches!(account.as_str(), "default" | "example" | "user" | "admin")
                        && complete(&text[account.end()..])
                    {
                        out.push(
                            Candidate::new(
                                account.start(),
                                account.end(),
                                "USER",
                                kaponir_core::Category::Identity,
                                super::ID,
                                0.93,
                            )
                            .with_evidence("cluster-context-user", 0.0),
                        );
                    }
                }
            }
        }
        if text.contains(" namespace") || text.contains("path=kubernetes/") {
            for cap in self.cluster.captures_iter(text) {
                let name = cap.get(1).or_else(|| cap.get(2)).unwrap();
                if name.len() <= 63
                    && name.as_str().bytes().any(|b| b.is_ascii_digit())
                    && name.as_str().bytes().any(|b| b.is_ascii_alphabetic())
                {
                    emit(out, name, "PROJ", "named-cluster");
                }
            }
        }
        if text.contains("project:") {
            for cap in self.project.captures_iter(text) {
                let name = cap.get(1).unwrap();
                let env = |v: &str| crate::composite::ENVS.contains(&v);
                if !matches!(
                    name.as_str(),
                    "default" | "sample" | "example" | "demo" | "test"
                ) && (cap.get(2).is_some_and(|v| env(v.as_str()))
                    || name.as_str().rsplit_once('-').is_some_and(|(_, v)| env(v))
                        && complete(&text[name.end()..]))
                {
                    emit(out, name, "PROJ", "project-environment");
                }
            }
        }
        if text.contains("-environment/") {
            for cap in self.environment.captures_iter(text) {
                let repo = cap.get(2).unwrap();
                let tail = &text[repo.end()..];
                if complete(tail.strip_prefix(".git").unwrap_or(tail))
                    && !repo.as_str().starts_with('-')
                    && !repo.as_str().ends_with('-')
                {
                    emit(out, cap.get(1).unwrap(), "PATH", "environment-group");
                    if repo.as_str().contains('-') {
                        emit(out, repo, "PROJ", "environment-repository");
                    }
                }
            }
        }
    }
}
