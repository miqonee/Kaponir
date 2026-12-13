//! Concrete Kubernetes resource names in CLI output. A hyphen, a UUID or a
//! READY fraction on its own is insufficient to classify an identifier.
use kaponir_core::{AnalyzeCtx, Candidate, Category, Input, Recognizer};
use regex::Regex;
use std::net::IpAddr;

mod backups;
mod deployments;
mod machines;
mod routes;
mod storage;
mod tasks;
pub(super) use tasks::generated as machine_suffix;

const ID: &str = "kubernetes";

pub struct Kubernetes {
    nodes: Regex,
    wide: Regex,
    event: Regex,
    tasks: tasks::Tasks,
    backups: backups::Backups,
    machines: machines::Machines,
    storage: storage::Storage,
}

impl Default for Kubernetes {
    fn default() -> Self {
        Self {
            tasks: tasks::Tasks::default(),
            backups: backups::Backups::default(),
            machines: machines::Machines::default(),
            storage: storage::Storage::default(),
            // kubectl get nodes: NAME STATUS ROLES AGE VERSION
            nodes: Regex::new(concat!(
                r"(?m)^[ \t]*(?:node/)?([a-z0-9-]+)[ \t]+(?:Not)?Ready(?:,SchedulingDisabled)?",
                r"[ \t]+(?:[a-z0-9_,-]+|<none>)[ \t]+(?:[0-9]+[smhdy])+",
                r"[ \t]+v[0-9]+\.[0-9]+\.[0-9]+(?:[+.-][\w.-]+)?(?:\s|$)"
            )).expect("node table"),
            // kubectl get pods -o wide: [NAMESPACE] NAME READY STATUS RESTARTS AGE IP NODE ...
            wide: Regex::new(concat!(
                r"(?m)^[ \t]*(?:[a-z0-9-]+[ \t]+)?(?:pod/)?([a-z0-9.-]+)[ \t]+[0-9]+/[0-9]+",
                r"[ \t]+(Running|Pending|ContainerCreating|Terminating|Completed|CrashLoopBackOff|Error)",
                r"[ \t]+[0-9]+(?:[ \t]+\((?:[0-9]+[smhdy])+ ago\))?[ \t]+(?:[0-9]+[smhdy])+",
                r"[ \t]+(<none>|[0-9a-fA-F:.]+)[ \t]+([a-z0-9-]+)(?:\s|$)"
            )).expect("pod table"),
            event: Regex::new(r#"\bpods?[ \t]+\\?"([a-z0-9-]+)\\?"[ \t]+(?:is forbidden|not found|deleted|created)\b"#)
                .expect("pod event"),
        }
    }
}

fn resource(out: &mut Vec<Candidate>, name: regex::Match<'_>, kind: &str, evidence: &str) {
    let s = name.as_str();
    if s.len() <= 63
        && s.contains('-')
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.bytes().any(|b| b.is_ascii_alphabetic())
    {
        out.push(
            Candidate::new(name.start(), name.end(), kind, Category::Infra, ID, 0.92)
                .with_evidence(evidence, 0.0)
                .dns(),
        );
    }
}

impl Recognizer for Kubernetes {
    fn id(&self) -> &str {
        ID
    }

    fn analyze(&self, input: &Input<'_>, ctx: &AnalyzeCtx<'_>, out: &mut Vec<Candidate>) {
        let text = input.text;
        self.tasks.analyze(text, ctx.lexicon, out);
        deployments::analyze(text, out);
        routes::analyze(text, out);
        if text.contains("Ready") {
            for row in self.nodes.captures_iter(text) {
                resource(out, row.get(1).unwrap(), "HOST", "node-status-row");
            }
        }
        if text.contains('/') {
            let mut table_end = None;
            for row in self.wide.captures_iter(text) {
                // Only carry the header across adjacent rows in this table.
                let start = row.get(0).unwrap().start();
                let inventory = table_end.is_some_and(|end: usize| {
                    text[end..start].bytes().filter(|&b| b == b'\n').count() == 1
                }) || {
                    let from = kaponir_core::engine::ceil_boundary(text, start.saturating_sub(512));
                    text[from..start].lines().next_back().is_some_and(|header| {
                        header.contains("NOMINATED NODE")
                            && header.trim_end().ends_with("READINESS GATES")
                    })
                };
                table_end = inventory.then(|| row.get(4).unwrap().end());
                let ip = row[3].parse::<IpAddr>();
                if &row[3] == "<none>" || ip.is_ok() {
                    resource(out, row.get(4).unwrap(), "HOST", "pod-node-column");
                }
                if inventory
                    && matches!(ip, Ok(IpAddr::V4(v)) if v.is_private())
                    && &row[2] == "Running"
                    && row[4].contains("-worker-")
                    && tasks::scheduled_replica(&row[1], ctx.lexicon)
                {
                    resource(out, row.get(1).unwrap(), "SVC", "scheduled-replica");
                }
            }
        }
        if text.contains("pod") {
            for event in self.event.captures_iter(text) {
                resource(out, event.get(1).unwrap(), "SVC", "pod-event");
            }
        }
        self.machines.analyze(text, out);
        self.storage.analyze(text, out);
        self.backups.analyze(text, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kaponir_core::Lexicon;

    #[test]
    fn only_grounded_resources_in_multiline_output() {
        let text = concat!(
            "Состояние узлов\r\n",
            "zone-a-12 Ready worker,infra 2y4d v1.31.4+build\r\n",
            "node/zone-b-34 NotReady,SchedulingDisabled <none> 15m v1.32.0\n",
            "default worker-0 1/1 Running 2 (4h ago) 8h 10.0.0.2 zone-a-12 <none> <none>\n",
            "pod/worker-1 0/1 ContainerCreating 0 12s <none> zone-b-34\n",
            "ошибка: pods \\\"frost-api\\\" is forbidden: policy\n",
            "pod \"frost-job\" deleted\n",
            "node-ab Ready for release\n",
            "score 1/1 Running 2 5m 999.0.0.0 host-b\n",
            "score 1/1 Running 2 5m <none> host-b.example.org\n",
            "worker-2 0/1 Pending 0 3s <none> <none>\n",
            "pod \"example-app\" is mentioned. UUID pvc-123-456"
        );
        let mut out = Vec::new();
        Kubernetes::default().analyze(
            &Input::text(text),
            &AnalyzeCtx::new(&Lexicon::default()),
            &mut out,
        );
        assert_eq!(
            out.iter()
                .map(|c| (c.kind.as_str(), c.surface(text)))
                .collect::<Vec<_>>(),
            [
                ("HOST", "zone-a-12"),
                ("HOST", "zone-b-34"),
                ("HOST", "zone-a-12"),
                ("HOST", "zone-b-34"),
                ("SVC", "frost-api"),
                ("SVC", "frost-job")
            ]
        );
    }
}
