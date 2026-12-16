//! Roles that can be recovered from an intact record in a log or a tool excerpt.
//! Only mask the value, never a neighbouring environment, PID or command.
use super::emit;
use kaponir_core::Candidate;
use regex::Regex;
use std::sync::LazyLock;

static SYSLOG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?m)^[ \t]*(?:<[0-9]{1,3}>)?(?:Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)",
        r"[ ]{1,2}(?:0?[1-9]|[12][0-9]|3[01]) (?:[01][0-9]|2[0-3]):[0-5][0-9]:[0-5][0-9][ \t]+",
        r"([a-z0-9][a-z0-9-]{1,61}[a-z0-9])[ \t]+[a-zA-Z_][a-zA-Z0-9._-]*",
        r"(?:[ \t]+\[KNOWN\][ \t]*)?\[[1-9][0-9]{0,7}\]:"
    ))
    .expect("host in traditional syslog")
});

static PROJECT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?:\A|\r?\n|\\n)[ \t]*spec:[ \t]*(?:\r?\n|\\n)[ \t]+project:[ \t]+",
        r"((?:dev|prod|prd|stage|staging|stg|qa|uat)-[a-z0-9]+(?:-[a-z0-9]+)+)",
        r"[ \t]*(?:#[^\r\n\\]{0,96})?(?:\r?\n|\\n)[ \t]+sources?:"
    ))
    .expect("scoped deployment project")
});
static DESTINATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?:\A|\r?\n|\\n)[ \t]*destination:[ \t]*(?:\r?\n|\\n)[ \t]+name:[ \t]+",
        r"([a-z0-9]+(?:-[a-z0-9]+)+)[ \t]*(?:#[^\r\n\\]{0,96})?",
        r"(?:\r?\n|\\n)[ \t]+namespace:[ \t]+(?:dev|prod|prd|stage|staging|stg|qa|uat)-[a-z0-9-]+"
    ))
    .expect("scoped cluster target")
});

static COPY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?m)\baws[ \t]+(?:--endpoint-url[ \t]+[^\r\n;|&]{1,168}[ \t]+)?",
        r"s3[ \t]+(?:cp|mv|sync)[ \t]+(?:[^\s;|&]+[ \t]+)?s3://([a-z0-9][a-z0-9-]{1,61}[a-z0-9])/"
    ))
    .expect("S3 transfer")
});
static ACCESS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?m)^[ \t]*access_log[ \t]+(/var/log/nginx/([A-Za-z][A-Za-z0-9_-]{1,62})\.log)",
        r"[ \t]+([A-Za-z][A-Za-z0-9_-]{1,62});"
    ))
    .expect("named custom access log")
});

fn named_resource(s: &str) -> bool {
    s.len() <= 63
        && !s.split('-').any(|x| {
            matches!(
                x,
                "example"
                    | "sample"
                    | "demo"
                    | "dummy"
                    | "placeholder"
                    | "localhost"
                    | "your"
                    | "default"
                    | "foo"
                    | "bar"
            )
        })
}
// The backticked deployment must have corroboration in the same short
// excerpt. Ordinary hyphenated words, environment names, and directory
// fragments by themselves give no new evidence.
fn deployment_notes(text: &str, out: &mut Vec<Candidate>) {
    use kaponir_core::engine::{ceil_boundary, floor_boundary};
    static NAME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"\x60(([a-z0-9]{2,24})-(dev|prod|prd|stg|stage|staging|qa|uat)-([a-z0-9]{2,24}))\x60",
        )
        .expect("quoted deployment name")
    });
    if !text.contains('\x60') || !text.contains(".yaml") {
        return;
    }
    for row in NAME.captures_iter(text) {
        let token = row.get(1).unwrap();
        if !named_resource(token.as_str()) {
            continue;
        }
        let lo = ceil_boundary(text, token.start().saturating_sub(720));
        let hi = floor_boundary(text, (token.end() + 720).min(text.len()));
        let vicinity = &text[lo..hi];
        let context = vicinity.to_ascii_lowercase();
        let mut application = false;
        let mut chart = false;
        for word in context.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
            application |= word == "application";
            chart |= word == "chart" || word == "helm";
        }
        if application
            && chart
            && context.contains(".yaml")
            && (context.contains(&format!("\x60{}-{}\x60", &row[2], &row[3]))
                || context.contains(&format!("\x60{}-{}\x60", &row[3], &row[4])))
        {
            emit(out, token, "PROJ", "deployment-in-notes");
        }
    }
}

pub(super) fn analyze(text: &str, out: &mut Vec<Candidate>) {
    deployment_notes(text, out);
    if text.contains("]:") {
        for row in SYSLOG.captures_iter(text) {
            let host = row.get(1).unwrap();
            if named_resource(host.as_str())
                && host.as_str().contains('-')
                && host.as_str().bytes().any(|b| b.is_ascii_digit())
            {
                emit(out, host, "HOST", "syslog-host");
            }
        }
    }
    if text.contains("project:") && text.contains("spec:") {
        for row in PROJECT.captures_iter(text) {
            let name = row.get(1).unwrap();
            if named_resource(name.as_str()) {
                emit(out, name, "PROJ", "deployment-spec");
            }
        }
    }
    if text.contains("destination:") && text.contains("namespace:") {
        for row in DESTINATION.captures_iter(text) {
            let target = row.get(1).unwrap();
            if named_resource(target.as_str()) && target.as_str() != "in-cluster" {
                emit(out, target, "HOST", "deployment-destination");
            }
        }
    }
    if text.contains("s3://") && text.contains("aws") {
        for row in COPY.captures_iter(text) {
            let bucket = row.get(1).unwrap();
            if named_resource(bucket.as_str()) && bucket.as_str().contains('-') {
                emit(out, bucket, "BUCKET", "s3-transfer");
            }
        }
    }
    if text.contains("access_log") && text.contains("/var/log/nginx/") {
        for row in ACCESS.captures_iter(text) {
            let tag = &row[2];
            if tag == &row[3] && tag.contains('_') && tag.bytes().any(|b| b.is_ascii_digit()) {
                emit(out, row.get(1).unwrap(), "PATH", "named-access-log");
            }
        }
    }
}
