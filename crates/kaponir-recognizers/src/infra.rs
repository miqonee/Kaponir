//! Infrastructure identifiers with a concrete role in a structured record.
//! An arbitrary UUID, hexadecimal word, or archive name carries no such role.
use kaponir_core::{AnalyzeCtx, Candidate, Category, Input, Recognizer};
use regex::{Match, Regex};
mod cloud;
mod delivery;
mod inventories;
mod revisions;
mod runtime;
pub(super) use cloud::storage_bucket;

const ID: &str = "infra";
pub(crate) const NIL: &str = "00000000-0000-0000-0000-000000000000";
pub(crate) const UUID: &str = r"[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}";

pub struct Infrastructure {
    cloud: cloud::Cloud,
    delivery: delivery::Delivery,
    selector: Regex,
    uuid_field: Regex,
    labels: Regex,
    owner: Regex,
    restic: Regex,
    backup_ref: Regex,
    archive: Regex,
}

impl Default for Infrastructure {
    fn default() -> Self {
        Self {
            cloud: cloud::Cloud::default(),
            delivery: delivery::Delivery::default(),
            selector: Regex::new(&format!(
                r#"(?:^|[\s,])(?:batch\.kubernetes\.io/)?controller-uid=({UUID})"#
            )).expect("job selector"),
            uuid_field: Regex::new(&format!(
                r#""(diskUUID|uid|controller-uid|batch\.kubernetes\.io/controller-uid)"\s*:\s*"({UUID})""#
            )).expect("infrastructure UUID"),
            labels: Regex::new(r#"^\s*,\s*"labels"\s*:\s*\{\s*"(?:app|batch)\.kubernetes\.io/"#)
                .expect("Kubernetes labels"),
            owner: Regex::new(concat!(
                r#""kind"\s*:\s*"(?:StatefulSet|Deployment|DaemonSet|ReplicaSet|Job|Pod)"\s*,\s*"#,
                r#""name"\s*:\s*"[a-z0-9.-]+"\s*,\s*\z"#
            )).expect("Kubernetes object reference"),
            restic: Regex::new(r"(?i-u)\brestic\b").expect("restic marker"),
            backup_ref: Regex::new(r#"(?i)\b(snapshot|repository)[ \t]+[`"']?([0-9a-f]{8,64})\b"#)
                .expect("backup reference"),
            archive: Regex::new(concat!(
                r"\b(?:snapshot|static_[a-z][a-z0-9_]{1,40})_20[0-9]{2}-(?:0[1-9]|1[0-2])-(?:0[1-9]|[12][0-9]|3[01])",
                r"_(?:[01][0-9]|2[0-3])[0-5][0-9][0-5][0-9]\.(?:db|tar)\.gz\b"
            )).expect("timestamped backup"),
        }
    }
}

fn emit(out: &mut Vec<Candidate>, value: Match<'_>, kind: &str, source: &str) {
    out.push(
        Candidate::new(value.start(), value.end(), kind, Category::Infra, ID, 0.94)
            .with_evidence(source, 0.0),
    );
}

fn nearby_restic(text: &str, value: &Match<'_>) -> bool {
    use kaponir_core::engine::{ceil_boundary, floor_boundary};
    let start = ceil_boundary(text, value.start().saturating_sub(160));
    let end = floor_boundary(text, (value.end() + 160).min(text.len()));
    text[start..end]
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .any(|word| word.eq_ignore_ascii_case("restic"))
}

impl Recognizer for Infrastructure {
    fn id(&self) -> &str {
        ID
    }

    fn analyze(&self, input: &Input<'_>, ctx: &AnalyzeCtx<'_>, out: &mut Vec<Candidate>) {
        let text = input.text;
        self.cloud.analyze(text, ctx.lexicon, out);
        inventories::analyze(text, out);
        self.delivery.analyze(text, out);
        revisions::analyze(text, out);
        runtime::analyze(text, out);
        if text.contains("controller-uid=") {
            for cap in self.selector.captures_iter(text) {
                let value = cap.get(1).unwrap();
                if text[value.end()..]
                    .chars()
                    .next()
                    .is_none_or(|c| c.is_whitespace() || ",`'\"".contains(c))
                    && value.as_str() != NIL
                {
                    emit(out, value, "ID", "controller-uid");
                }
            }
        }
        if text.contains("uid\"") || text.contains("\"diskUUID\"") {
            for cap in self.uuid_field.captures_iter(text) {
                let value = cap.get(2).unwrap();
                if value.as_str() == NIL {
                    continue;
                }
                let source = match &cap[1] {
                    "diskUUID" => "disk-uuid",
                    "uid" if self.labels.is_match(&text[cap.get(0).unwrap().end()..]) => {
                        "labeled-object-uid"
                    }
                    "uid"
                        if {
                            let end = cap.get(0).unwrap().start();
                            let start =
                                kaponir_core::engine::ceil_boundary(text, end.saturating_sub(320));
                            self.owner.is_match(&text[start..end])
                        } =>
                    {
                        "kubernetes-owner-uid"
                    }
                    "uid" => continue,
                    _ => "controller-uid",
                };
                emit(out, value, "ID", source);
            }
        }
        if !self.restic.is_match(text) {
            return;
        }
        for cap in self.backup_ref.captures_iter(text) {
            let value = cap.get(2).unwrap();
            if !text[value.end()..].starts_with('-') && nearby_restic(text, &value) {
                emit(out, value, "ID", "backup-reference");
            }
        }
        for file in self.archive.find_iter(text) {
            if !text[file.end()..].starts_with(['.', '-', '/']) && nearby_restic(text, &file) {
                emit(out, file, "PATH", "backup-archive");
            }
        }
    }
}
