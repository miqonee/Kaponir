//! Explicit OpenShift routes, cluster API endpoints and certificate
//! subjects. Recognize the visible label even in a partially hidden FQDN.
use super::storage::emit;
use kaponir_core::Candidate;
use regex::Regex;
use std::net::Ipv4Addr;
use std::sync::LazyLock;

fn instance(s: &str) -> bool {
    (5..=63).contains(&s.len())
        && s.bytes().any(|b| b.is_ascii_alphabetic())
        && s.bytes().any(|b| b.is_ascii_digit())
        && !s.starts_with('-')
        && !s.ends_with('-')
        && !["example", "demo", "sample", "public", "localhost", "test"]
            .iter()
            .any(|p| s.starts_with(p))
}

pub(super) fn analyze(text: &str, out: &mut Vec<Candidate>) {
    static ROUTE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\broute\.route\.openshift\.io/([a-z0-9-]+)[ \t]+([a-z0-9-]+\.apps)\.").unwrap()
    });
    static ACCOUNT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\bmc alias: [a-z0-9-]+ https [^\r\n]{1,128}?\.apps\.([a-z0-9-]+)\.").unwrap()
    });
    static SERVER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"\bserver:[ \t]*['"]https://api\.([a-z0-9-]+)\.[a-zA-Z0-9.\[\]-]+:(?:6443|8443)['"]"#,
        )
        .unwrap()
    });
    static CONTEXT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"(?m)^[ \t]*(?:\[[A-Z]+\][ \t]*-)?([a-z0-9-]+-(?:prod|uat|stage|dev))/api-[a-zA-Z0-9\[\] -]+:(?:6443|8443)/"
    ).unwrap()
    });
    static HOSTS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?m)(?:^([0-9.]+)[ \t]+|Peer certificate:[^\r\n]{0,100}\bCN=)",
            r"([a-z0-9-]+)\.([a-z0-9-]+)\.([a-z0-9-]+)\.[a-z]{2,8}(?:[ \t]*\r?$|,)"
        ))
        .unwrap()
    });
    static SAN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"(?:\bDNS:|\bbucket[ \t]+)([a-z0-9-]+)\.[ \t]*(?:\[(?:KNOWN|DOM|ORG|HOST)\][ \t]*\.[ \t]*){1,3}[a-z]{2,8}\b"
    ).unwrap()
    });
    static APPS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?m)^[ \t]*([0-9.]+)[ \t]+[a-z0-9-]+\.apps\.([a-z0-9-]+)",
            r"\.(?:[a-z0-9-]+\.)+[a-z]{2,8}[ \t]*\r?$"
        ))
        .expect("route in a hosts file")
    });
    static INGRESS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?m)^[ \t]*(nginx-[a-z0-9-]+)[ \t]+(k8s\.io/ingress-nginx-[a-z0-9-]+)",
            r"[ \t]+<none>[ \t]+(?:[0-9]+[smhdy])+[ \t]*\r?$"
        ))
        .expect("custom IngressClass")
    });
    static ROUTES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^([a-z0-9-]+)\t([a-z0-9-]+\.[a-z0-9-]+\.)[ \t]*\[(?:KNOWN|DOM|ORG|HOST)\]")
            .unwrap()
    });
    if text.contains("route.route.openshift.io/") {
        for row in ROUTE.captures_iter(text) {
            if row[2].starts_with(&row[1]) && row[2].contains("-openshift-") {
                emit(out, row.get(2).unwrap(), "HOST", "openshift-route");
            }
        }
    }
    if text.contains(".apps.") && text.contains("mc alias:") {
        for row in ACCOUNT.captures_iter(text) {
            if instance(&row[1]) {
                emit(out, row.get(1).unwrap(), "HOST", "s3-cluster-alias");
            }
        }
    }
    if text.contains(".apps.") {
        for row in APPS.captures_iter(text) {
            if instance(&row[2])
                && row[1].parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_private())
                && !row[0].contains(".example.")
                && !row[0].trim_end().ends_with(".example")
            {
                emit(out, row.get(2).unwrap(), "HOST", "cluster-route-record");
            }
        }
    }
    if text.contains("k8s.io/ingress-nginx-") {
        for row in INGRESS.captures_iter(text) {
            if row[2].strip_prefix("k8s.io/ingress-") == Some(&row[1])
                && !row[1].ends_with('-')
                && !matches!(
                    &row[1],
                    "nginx-public" | "nginx-default" | "nginx-example" | "nginx-demo"
                )
            {
                emit(out, row.get(2).unwrap(), "SVC", "custom-ingress-controller");
            }
        }
    }
    if text.contains("https://api.") && text.contains("server:") {
        for row in SERVER.captures_iter(text) {
            if instance(&row[1]) {
                emit(out, row.get(1).unwrap(), "HOST", "cluster-api-name");
            }
        }
    }
    if text.contains("/api-") {
        for row in CONTEXT.captures_iter(text) {
            if row[1].matches('-').count() >= 2 {
                emit(out, row.get(1).unwrap(), "HOST", "cluster-project");
            }
        }
    }
    if text.contains("Peer certificate:") || text.contains("/oc\n") {
        for row in HOSTS.captures_iter(text) {
            if instance(&row[2])
                && instance(&row[4])
                && row.get(1).is_none_or(|ip| {
                    ip.as_str()
                        .parse::<Ipv4Addr>()
                        .is_ok_and(|v| v.is_private())
                })
            {
                emit(out, row.get(2).unwrap(), "HOST", "cluster-host-record");
            }
        }
    }
    if text.contains("] .") || text.contains("].") {
        if text.contains("DNS:") || text.contains("bucket ") {
            for row in SAN.captures_iter(text) {
                if instance(&row[1]) {
                    emit(out, row.get(1).unwrap(), "HOST", "visible-dns-label");
                }
            }
        }
        if text.contains('\t') {
            for row in ROUTES.captures_iter(text) {
                if row[2].contains(&row[1]) && row[2].contains('-') {
                    emit(out, row.get(2).unwrap(), "HOST", "service-host-table");
                }
            }
        }
    }
}
