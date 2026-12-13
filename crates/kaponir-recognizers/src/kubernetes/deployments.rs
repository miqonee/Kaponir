//! Corroborate names against adjacent Kubernetes metadata, not a suffix alone.
use super::resource;
use super::storage::emit;
use crate::infra::{NIL, UUID};
use kaponir_core::Candidate;
use regex::Regex;
use std::sync::LazyLock;

fn storage(text: &str, out: &mut Vec<Candidate>) {
    static TARGET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
        r#"\btarget="/var/lib/kubelet/pods/({UUID})/volumes/kubernetes\.io~csi/pvc-({UUID})/mount""#
    )).unwrap()
    });
    static PERSISTENT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
        r"\bpersistentvolumeclaim/[a-z0-9-]+-data[ \t]+Bound[ \t]+(pvc-({UUID}))[ \t]+[0-9]+[KMGTPE]i?[ \t]+RWO[ \t]+([a-z0-9-]+)[ \t]+(?:[0-9]+[smhdy])+"
    )).unwrap()
    });
    if text.contains("/var/lib/kubelet/pods/") {
        for row in TARGET.captures_iter(text) {
            if &row[1] != NIL && &row[2] != NIL {
                emit(out, row.get(1).unwrap(), "ID", "csi-mount-pod");
            }
        }
    }
    if text.contains("persistentvolumeclaim/") {
        for row in PERSISTENT.captures_iter(text) {
            if &row[2] != NIL && row[3].contains('-') {
                emit(out, row.get(1).unwrap(), "ID", "claim-storage-class");
            }
        }
    }
}

pub(super) fn analyze(text: &str, out: &mut Vec<Candidate>) {
    static DRIVER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"(?m)^([a-z0-9-]+-csi-)(node-[a-z0-9]{5})[ \t]+([a-z0-9-]+-csi-)node[ \t]+[a-z0-9./-]+:"
    ).unwrap()
    });
    static TLS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
        r"kind: Secret\r?\n(?:[0-9]+:)?[ \t]*metadata:\r?\n(?:[0-9]+:)?[ \t]+name: ([a-z0-9-]+)\r?\n",
        r"(?:[0-9]+:)?[ \t]+namespace: \{\{ \.Release\.Namespace \}\}"
    )).unwrap()
    });
    static CONFIG: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\x60([a-z0-9-]+)\x60 ConfigMap\b|\x60app=([a-z0-9-]+)\x60 pods\b").unwrap()
    });
    static TEMPLATE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"vault:\{\{ include "([a-z][a-z0-9-]+)-etcd-backup\.[a-zA-Z]+" \. \}\}"#)
            .unwrap()
    });
    static CONTROL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?m)^([a-z0-9]+-([a-z0-9-]+-master-[0-9]+))[ \t]+[0-9]+/[0-9]+[ \t]+",
            r"(?:Running|Terminating|Completed|Pending)[ \t]+[0-9]+[ \t]+[a-z0-9]+[ \t]+",
            r"(?:<none>|[a-f0-9:.]+)[ \t]+([a-z0-9-]+-master-[0-9]+)\b"
        ))
        .unwrap()
    });
    static CHECKSUM: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b[0-9a-f]{64}  (/shared/[a-z0-9-]+-[A-Z0-9]{12,24}[-a-z0-9]*\.bin)\b")
            .unwrap()
    });
    if text.contains("pvc-") {
        storage(text, out);
    }
    if text.contains("pvc-") && text.contains("Bound") {
        static CLASS: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(&format!(
            r"[a-z0-9-]+-data[ \t]+Bound[ \t]+pvc-({UUID})[ \t]+[0-9]+[KMGTPE]i?[ \t]+(?:RWO|RWX|ROX)[ \t]+([a-z0-9-]+)[ \t]+(?:[0-9]+[smhdy])+"
        )).unwrap()
        });
        for row in CLASS.captures_iter(text) {
            if &row[1] != NIL {
                resource(out, row.get(2).unwrap(), "SVC", "named-storage-class");
            }
        }
    }
    if text.contains("-csi-node") {
        for row in DRIVER.captures_iter(text) {
            if row[1] == row[3] {
                resource(out, row.get(2).unwrap(), "SVC", "csi-node-pod");
            }
        }
    }
    if text.contains(".Release.Namespace") && text.contains("kind: Secret") {
        for row in TLS.captures_iter(text) {
            resource(out, row.get(1).unwrap(), "SVC", "helm-secret-name");
        }
    }
    if text.contains(" ConfigMap") || text.contains("app=") {
        for row in CONFIG.captures_iter(text) {
            if crate::example_heading(text, row.get(0).unwrap().start()) {
                continue;
            }
            resource(
                out,
                row.get(1).or_else(|| row.get(2)).unwrap(),
                "SVC",
                "workload-report",
            );
        }
    }
    if text.contains("vault:{{ include") {
        for row in TEMPLATE.captures_iter(text) {
            emit(out, row.get(1).unwrap(), "PROJ", "helm-vault-prefix");
        }
    }
    if text.contains("-master-") {
        for row in CONTROL.captures_iter(text) {
            if row[2] == row[3] {
                resource(out, row.get(1).unwrap(), "SVC", "pod-on-named-master");
            }
        }
    }
    if text.contains("/shared/") && text.contains(".bin") {
        for row in CHECKSUM.captures_iter(text) {
            emit(out, row.get(1).unwrap(), "PATH", "shared-volume-checksum");
        }
    }
}
