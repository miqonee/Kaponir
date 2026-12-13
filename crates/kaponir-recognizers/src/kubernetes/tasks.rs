//! A Kubernetes task can expose a project in its name and an identifier in
//! its generated suffix. Use the whole identifier only with independent
//! evidence from the table or a controller message.
use super::resource;
use kaponir_core::{Candidate, Lexicon, PartClass};
use regex::Regex;

pub(super) struct Tasks {
    status: Regex,
    phase: Regex,
    controller: Regex,
    rollout: Regex,
    job: Regex,
    run: Regex,
    verification: Regex,
}

impl Default for Tasks {
    fn default() -> Self {
        Self {
            status: Regex::new(concat!(
                r"(?m)^[ \t]*(?:[a-z0-9-]+[ \t]+)?(pod/)?([a-z0-9-]+)[ \t]+[0-9]+/[0-9]+",
                r"[ \t]+(?:Running|Pending|ContainerCreating|Terminating|Completed|CrashLoopBackOff|Error)",
                r"[ \t]+[0-9]+(?:[ \t]+\((?:[0-9]+[smhdy])+ ago\))?[ \t]+(?:[0-9]+[smhdy])+(?:[ \t]|\r?$)"
            )).expect("pod status"),
            // Custom columns NAME, NODE, PHASE. The node must carry a role.
            phase: Regex::new(concat!(
                r"(?m)^[ \t]*([a-z0-9-]+)[ \t]+([a-z0-9-]+-(?:worker|master|control-plane)-[a-z0-9-]+)",
                r"[ \t]+(?:Pending|Running|Succeeded|Failed|Unknown)(?:[ \t]|\r?$)"
            )).expect("pod and node by phase"),
            controller: Regex::new(concat!(
                r"(?m)^[ \t]*(?:deployment\.apps|replicaset\.apps)/([a-z0-9-]+)",
                r"[ \t]+[0-9]+(?:/[0-9]+)?[ \t]+[0-9]+[ \t]+[0-9]+[ \t]+(?:[0-9]+[smhdy])+(?:[ \t]|\r?$)"
            )).expect("controller status"),
            rollout: Regex::new(concat!(
                r#"\b(?:[Ww]aiting for deployment|ReplicaSet)[ \t]+\\?"([a-z0-9-]+)\\?""#,
                r"[ \t]+(?:rollout to finish|is progressing|has successfully progressed)\b"
            )).expect("controller message"),
            job: Regex::new(concat!(
                r"(?m)^[ \t]*job\.batch/([a-z0-9-]+)[ \t]+[0-9]+/[0-9]+",
                r"[ \t]+(?:[0-9]+[smhdy])+[ \t]+(?:[0-9]+[smhdy])+(?:[ \t]|\r?$)"
            )).expect("batch job status"),
            run: Regex::new(concat!(
                r#"(?:\b(?:[Cc]reated|[Dd]eleted|[Kk]illing) pod: +|\bappName="|"name": *")"#,
                r"([a-z0-9-]+-[a-z0-9]{8,10}-[a-z0-9]{5})\b"
            )).expect("named pod in a controller record"),
            verification: Regex::new(concat!(
                r"(?m)^[ \t]*([a-z0-9-]+)[ \t]+->[ \t]+([a-z0-9-]+):[ \t]+",
                r"[0-9a-f]{16,64}(?:\s|$)"
            )).expect("pod-to-pod verification"),
        }
    }
}

pub(crate) fn generated(s: &str) -> bool {
    s.bytes()
        .all(|b| b"bcdfghjklmnpqrstvwxz2456789".contains(&b))
}

// Require a role and a non-dictionary owner. Don't treat an ordinal,
// a conventional service name or a bare build hash as a private task.
fn task(name: &str, lex: &Lexicon, pod: bool) -> bool {
    let stem = if pod {
        let Some((base, suffix)) = name.rsplit_once('-') else {
            return false;
        };
        if suffix.len() != 5 || !generated(suffix) {
            return false;
        }
        base
    } else {
        name
    };
    // The numeric minute stamp on a scheduled database backup identifies a
    // particular run, including when the application's words are all public.
    if let Some((owner, stamp)) = stem.rsplit_once("-backup-")
        && owner.contains('-')
        && stamp.len() == 8
        && stamp.bytes().all(|b| b.is_ascii_digit())
    {
        return true;
    }
    let stem = match stem.rsplit_once('-') {
        Some((owner, tag))
            if (8..=10).contains(&tag.len())
                && (generated(tag) || tag.bytes().all(|b| b.is_ascii_digit())) =>
        {
            owner
        }
        _ if pod => return false,
        _ => stem,
    };
    let Some((owner, role)) = stem.rsplit_once('-') else {
        return false;
    };
    matches!(
        role,
        "check"
            | "healthcheck"
            | "smoke"
            | "probe"
            | "backup"
            | "restore"
            | "migration"
            | "migrate"
            | "snapshot"
    ) && owner
        .split('-')
        .any(|p| lex.classify(p) == PartClass::Unknown)
}

fn explicit_pod(name: &str, lex: &Lexicon) -> bool {
    // A bare customized name (pod/team-migrate-a), not a numbered replica.
    name.split('-')
        .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_lowercase()))
        && name
            .split('-')
            .filter(|p| lex.classify(p) == PartClass::Unknown)
            .take(2)
            .count()
            == 2
}

/// A generated ReplicaSet name confirmed by a running pod on a private worker.
pub(super) fn scheduled_replica(name: &str, lex: &Lexicon) -> bool {
    let mut parts = name.rsplitn(3, '-');
    let (Some(run), Some(hash), Some(owner)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    run.len() == 5
        && generated(run)
        && (8..=10).contains(&hash.len())
        && generated(hash)
        && owner.matches('-').count() >= 2
        && !owner
            .split('-')
            .any(|p| matches!(p, "demo" | "example" | "sample" | "public" | "kube"))
        && owner
            .split('-')
            .any(|p| lex.classify(p) == PartClass::Unknown)
}

impl Tasks {
    pub(super) fn analyze(&self, text: &str, lex: &Lexicon, out: &mut Vec<Candidate>) {
        if !text.contains('-') {
            return;
        }
        if text.contains('/') {
            for row in self.status.captures_iter(text) {
                if task(&row[2], lex, true) || row.get(1).is_some() && explicit_pod(&row[2], lex) {
                    resource(out, row.get(2).unwrap(), "SVC", "pod-task-row");
                }
            }
        }
        if text.contains("job.batch/") {
            for row in self.job.captures_iter(text) {
                if task(&row[1], lex, false) {
                    resource(out, row.get(1).unwrap(), "SVC", "batch-job-row");
                }
            }
        }
        if text.contains("pod:") || text.contains("appName=") || text.contains("\"name\"") {
            for row in self.run.captures_iter(text) {
                let name = row.get(1).unwrap();
                let tail = &text[name.end()..];
                if (tail.starts_with('"')
                    || tail.is_empty()
                    || tail.starts_with(char::is_whitespace))
                    && task(name.as_str(), lex, true)
                {
                    resource(out, name, "SVC", "task-event");
                }
            }
        }
        if text.contains("->") {
            for row in self.verification.captures_iter(text) {
                if task(&row[1], lex, true) && task(&row[2], lex, true) {
                    for i in [1, 2] {
                        resource(out, row.get(i).unwrap(), "SVC", "task-verification");
                    }
                }
            }
        }
        if text.contains("-worker-")
            || text.contains("-master-")
            || text.contains("-control-plane-")
        {
            for row in self.phase.captures_iter(text) {
                if !row[1].contains('-') {
                    continue;
                }
                resource(out, row.get(2).unwrap(), "HOST", "pod-phase-node");
                if task(&row[1], lex, true) || explicit_pod(&row[1], lex) {
                    resource(out, row.get(1).unwrap(), "SVC", "pod-phase-name");
                }
            }
        }
        if text.contains("deployment")
            || text.contains("replicaset.apps/")
            || text.contains("ReplicaSet")
        {
            for row in self
                .controller
                .captures_iter(text)
                .chain(self.rollout.captures_iter(text))
            {
                if task(&row[1], lex, false) {
                    resource(out, row.get(1).unwrap(), "SVC", "task-controller");
                }
            }
        }
    }
}
