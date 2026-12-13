//! Storage identifiers in controller logs. The same UUID in a generic
//! inventory or a plain "Bound" row does not establish a private resource.
use super::{ID, resource};
use crate::infra::{NIL, UUID};
use kaponir_core::{Candidate, Category};
use regex::Regex;

pub(super) struct Storage {
    attached: Regex,
    bound: Regex,
    nfs: Regex,
    mount: Regex,
    claim: Regex,
    manifest: Regex,
    container: Regex,
    probe: Regex,
    scc: Regex,
}

impl Default for Storage {
    fn default() -> Self {
        Self {
            attached: Regex::new(&format!(
                r#"(?:-(?:worker|master|infra)-[a-z0-9-]+-|\bvolumeI[dD]="|\bMountVolume\.SetUp failed for volume "|\b(?:[Mm]ount|[Aa]ttach) for volume ")(pvc-({UUID}))\b"#
            )).expect("volume attachment"),
            bound: Regex::new(&format!(
                r"(?m)^[ \t]*STATUS[ \t]+PV[ \t]*\r?\n[ \t]*Bound[ \t]+(pvc-({UUID}))[ \t]*\r?$"
            )).expect("selected volume"),
            nfs: Regex::new(&format!(
                r"(?m)^[ \t]*([0-9.]+):(/pvc-({UUID}))[ \t]+/[^ \t\r\n]*[ \t]+nfs4?[ \t]"
            )).expect("NFS volume in mount table"),
            mount: Regex::new(&format!(
                r"\b(?:ready at|mounted at|[Mm]ountpoint:)[ \t]+(/[a-z0-9_-]+/pvc-({UUID})(?:-[a-z0-9]+)?)"
            )).expect("mount location"),
            claim: Regex::new(&format!(concat!(
                r"\bpersistentvolumeclaim/([a-z0-9-]+-(rwx|rwo|rox)-[a-z0-9-]+)[ \t]+Bound[ \t]+",
                r"(pvc-({}))[ \t]+[0-9]+[KMGTPE]i?[ \t]+(RWX|RWO|ROX)\b"
            ), UUID)).expect("claim and matching access mode"),
            manifest: Regex::new(concat!(
                r"(?m)^[ \t]*kind: +PersistentVolumeClaim[ \t]*\r?\n[ \t]*metadata:[ \t]*\r?\n",
                r"[ \t]+name: +([a-z0-9-]+-(?:rwx|rwo|rox)-[a-z0-9-]+)[ \t]*\r?$"
            )).expect("named volume claim"),
            container: Regex::new(
                r#""containerID"\s*:\s*"((?:containerd|docker|cri-o)://[a-f0-9]{64})""#
            ).expect("runtime container ID"),
            probe: Regex::new(concat!(
                r"(?m)(?:^|['\x22])([a-z0-9-]+-(?:rwx|rwo|rox)-[a-z0-9])",
                r"(?:[\t|](?:FailedMount|FailedAttachVolume|SuccessfulMountVolume)[\t|]|",
                r"[ \t]+[a-z0-9-]+-(?:master|worker|infra)-[a-z0-9-]+['\x22])"
            )).expect("access test on a node"),
            scc: Regex::new(
                r#"\bserviceaccount, provider \\?"([a-z0-9-]+-scc-[a-z0-9-]+)(?:\\?"|\\\r?\n)"#
            ).expect("OpenShift security context constraint"),
        }
    }
}

pub(super) fn emit(out: &mut Vec<Candidate>, m: regex::Match<'_>, kind: &str, evidence: &str) {
    out.push(
        Candidate::new(m.start(), m.end(), kind, Category::Infra, ID, 0.94)
            .with_evidence(evidence, 0.0),
    );
}

impl Storage {
    pub(super) fn analyze(&self, text: &str, out: &mut Vec<Candidate>) {
        if text.contains("pvc-") {
            for row in self
                .attached
                .captures_iter(text)
                .chain(self.bound.captures_iter(text))
            {
                if &row[2] != NIL {
                    emit(out, row.get(1).unwrap(), "ID", "volume-attachment");
                }
            }
            for row in self.nfs.captures_iter(text) {
                if &row[3] != NIL && row[1].parse::<std::net::Ipv4Addr>().is_ok() {
                    emit(out, row.get(2).unwrap(), "PATH", "nfs-volume");
                }
            }
            for row in self.mount.captures_iter(text) {
                let path = row.get(1).unwrap();
                if &row[2] != NIL
                    && text[path.end()..]
                        .chars()
                        .next()
                        .is_none_or(|c| c.is_whitespace() || "'\"".contains(c))
                {
                    emit(out, path, "PATH", "mounted-volume");
                }
            }
            for row in self.claim.captures_iter(text) {
                if row[2].eq_ignore_ascii_case(&row[5]) && &row[4] != NIL {
                    resource(out, row.get(1).unwrap(), "SVC", "volume-claim");
                    emit(out, row.get(3).unwrap(), "ID", "bound-volume");
                }
            }
        }
        if text.contains("PersistentVolumeClaim") {
            for row in self.manifest.captures_iter(text) {
                resource(out, row.get(1).unwrap(), "SVC", "volume-claim");
            }
        }
        if text.contains("containerID") {
            for row in self.container.captures_iter(text) {
                emit(out, row.get(1).unwrap(), "ID", "runtime-container");
            }
        }
        if text.contains("-rwx-") || text.contains("-rwo-") || text.contains("-rox-") {
            for row in self.probe.captures_iter(text) {
                resource(out, row.get(1).unwrap(), "SVC", "volume-probe");
            }
        }
        if text.contains("-scc-") {
            for row in self.scc.captures_iter(text) {
                resource(
                    out,
                    row.get(1).unwrap(),
                    "SVC",
                    "security-context-constraint",
                );
            }
        }
    }
}
