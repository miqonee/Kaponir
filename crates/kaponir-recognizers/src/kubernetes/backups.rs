//! Explicit Kubernetes backup workloads in manifests, logs and run reports.
//! Keep YAML syntax, chart versions, Helm keys and path extensions visible.
use super::{ID, resource};
use kaponir_core::{Candidate, Category};
use regex::Regex;

pub(super) struct Backups {
    namespace: Regex,
    label: Regex,
    job: Regex,
    run: Regex,
    template: Regex,
    node: Regex,
    pod: Regex,
}

impl Default for Backups {
    fn default() -> Self {
        Self {
            namespace: Regex::new(concat!(
                r"\b(?:namespace[: ]+[\x60'\x22]?|chart=)([a-z0-9-]+-backup)",
                r"(?:-[0-9]+\.[0-9]+\.[0-9]+)?(?:[\x60'\x22, \t\r\n]|$)"
            )).expect("backup namespace or chart"),
            label: Regex::new(
                r#""app\.kubernetes\.io/(?:name|instance)"\s*:\s*"([a-z0-9-]+-backup)""#
            ).expect("backup application"),
            job: Regex::new(concat!(
                r"\b(?:[Jj]ob [\x60\x22']?|cronjob/)([a-z0-9-]+-backup-[a-z0-9-]+)",
                r"(?:[\x60'\x22 \r\n]|$)"
            )).expect("backup job"),
            run: Regex::new(
                r"\brestic-(?:backup|check|prune|clean|restore|forget|ls)-(?:[a-z0-9-]+-)?([0-9]{8}|[0-9]{10})\b"
            ).expect("Restic invocation"),
            template: Regex::new(concat!(
                r"(?:^|[\s\x60\x22'/])(?:\.?[Hh]elm/|--show-only[ \t]+)",
                r"templates/([a-z0-9-]+-(?:backup|restore)-(?:job|cronjob))\.ya?ml\b"
            )).expect("Helm batch template"),
            node: Regex::new(concat!(
                r"(?i)\b(?:pods?|snapshot)(?: ran| running| scheduled| was)? on [\x60]",
                r"((?:master|worker|control-plane)-[0-9]{1,3})[\x60]",
                r"(?:/[\x60]((?:master|worker|control-plane)-[0-9]{1,3})[\x60])?"
            )).expect("backup node"),
            pod: Regex::new(concat!(
                r"(?m)^[ \t]*(?:pod/)?((?:copy|backup|snapshot|restore)-[a-z0-9-]+-master-[0-9]{1,3})",
                r"[ \t]+[0-9]+/[0-9]+[ \t]+(?:Running|Completed|Error|Pending|Terminating|ContainerCreating)\b"
            )).expect("backup pod on control plane"),
        }
    }
}

impl Backups {
    pub(super) fn analyze(&self, text: &str, out: &mut Vec<Candidate>) {
        if text.contains("backup-run:") {
            static APP: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
                Regex::new(r"labels:\r?\n[ \t]+app: (backup-[a-z0-9-]+)\r?\n\+?[ \t]+backup-run:")
                    .unwrap()
            });
            for row in APP.captures_iter(text) {
                resource(out, row.get(1).unwrap(), "SVC", "labeled-backup-app");
            }
        }
        if text.contains("-backup") || text.contains("-restore") {
            for row in self
                .namespace
                .captures_iter(text)
                .chain(self.label.captures_iter(text))
                .chain(self.job.captures_iter(text))
            {
                resource(out, row.get(1).unwrap(), "SVC", "backup-workload");
            }
            if text.contains("templates/") && (text.contains("helm") || text.contains("Helm")) {
                for row in self.template.captures_iter(text) {
                    let tail = &text[row.get(0).unwrap().end()..];
                    if tail
                        .chars()
                        .next()
                        .is_none_or(|c| c.is_whitespace() || "'\x22\x60:".contains(c))
                    {
                        resource(out, row.get(1).unwrap(), "PROJ", "backup-template");
                    }
                }
            }
        }
        if text.contains("restic-") {
            for row in self.run.captures_iter(text) {
                let stamp = row.get(1).unwrap();
                if !text[stamp.end()..].starts_with(['-', '.']) {
                    out.push(
                        Candidate::new(stamp.start(), stamp.end(), "ID", Category::Infra, ID, 0.92)
                            .with_evidence("backup-run-id", 0.0),
                    );
                }
            }
        }
        if text.contains("master-") || text.contains("worker-") || text.contains("control-plane-") {
            for row in self.node.captures_iter(text) {
                for name in [row.get(1), row.get(2)].into_iter().flatten() {
                    resource(out, name, "HOST", "pod-node-report");
                }
            }
            for row in self.pod.captures_iter(text) {
                resource(out, row.get(1).unwrap(), "SVC", "backup-pod");
            }
        }
    }
}
