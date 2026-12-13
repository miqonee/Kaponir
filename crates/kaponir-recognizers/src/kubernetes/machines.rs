//! Machine-set labels in logs and partially displayed node names in tables.
//! A suffix is eligible only in a node column or a list explicitly about nodes.
use super::{resource, tasks::generated};
use kaponir_core::{Candidate, engine::ceil_boundary};
use regex::Regex;

pub(super) struct Machines {
    name: Regex,
    node_list: Regex,
    column: Regex,
    volume: Regex,
}

impl Default for Machines {
    fn default() -> Self {
        Self {
            // <cluster>-<installation>-<role>[-<pool>]-<machine>.
            // Some tools split a hostname at a display boundary.
            name: Regex::new(concat!(
                r"\b((?:([a-z0-9]+)-)?([a-z0-9]{5})-",
                r"(?:worker|infra|master|control-plane)(?:-[a-z0-9]+)?-([a-z0-9]{5}))\b",
                r"|\b((?:worker|infra|master|control-plane)-[a-z0-9]+-([a-z0-9]{5}))\b"
            ))
            .expect("machine-set node"),
            node_list: Regex::new(r"(?i)\b(?:nodes|ноды|узлы)\b[ \t]*[:|]").expect("node list"),
            volume: Regex::new(&format!(r"^-pvc-{}\b", crate::infra::UUID))
                .expect("complete volume identifier"),
            column: Regex::new(concat!(
                r"^[ \t]+(?:(?:Not)?Ready(?:,SchedulingDisabled)?[ \t]+",
                r"(?:[a-z0-9_,-]+|<none>)[ \t]+(?:[0-9]+[smhdy])+[ \t]+v[0-9]+\.[0-9]+\.[0-9]+",
                r"|<none>[ \t]+<none>(?:\s|$))"
            ))
            .expect("node columns"),
        }
    }
}

impl Machines {
    pub(super) fn analyze(&self, text: &str, out: &mut Vec<Candidate>) {
        if !["worker-", "infra-", "master-", "control-plane-"]
            .iter()
            .any(|s| text.contains(s))
        {
            return;
        }
        for cap in self.name.captures_iter(text) {
            let name = cap.get(0).unwrap();
            let tail = &text[name.end()..];
            let before = &text[..name.start()];
            if tail.starts_with(['.', '/', '@']) || before.ends_with(['.', '@']) {
                continue;
            }
            let machine = cap.get(4).or_else(|| cap.get(6)).unwrap();
            if !generated(machine.as_str()) || cap.get(3).is_some_and(|id| !generated(id.as_str()))
            {
                continue;
            }
            let full = cap.get(2).is_some_and(|owner| {
                owner.as_str().bytes().any(|b| b.is_ascii_alphabetic())
                    && owner.as_str().bytes().any(|b| b.is_ascii_digit())
            });
            let volume = tail.starts_with("-pvc-") && self.volume.is_match(tail);
            if tail.starts_with('-') && !volume {
                continue;
            }
            let left = ceil_boundary(before, before.len().saturating_sub(160));
            let line = before[left..].rsplit('\n').next().unwrap_or_default();
            let column = self.column.is_match(tail) || self.node_list.is_match(line);
            if column || full && (!before.ends_with('-') || volume) {
                resource(out, name, "HOST", "machine-set-node");
            }
        }
    }
}
