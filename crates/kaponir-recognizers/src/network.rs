//! IPv4/IPv6, MAC, международные телефоны.

use kaponir_core::{AnalyzeCtx, Candidate, Category, Input, Recognizer};
use regex::Regex;
use std::net::{Ipv4Addr, Ipv6Addr};

use crate::{char_after, char_before};

const ID: &str = "network";

/// Публичные резолверы — не чувствительны.
const PUBLIC_IPS: &[&str] = &[
    "8.8.8.8",
    "8.8.4.4",
    "1.1.1.1",
    "1.0.0.1",
    "9.9.9.9",
    "77.88.8.8",
    "77.88.8.1",
];

pub struct Network {
    v4: Regex,
    v6: Regex,
    mac: Regex,
    mac_shape: Regex,
    phone: Regex,
}

impl Default for Network {
    fn default() -> Self {
        Self::new()
    }
}

impl Network {
    pub fn new() -> Self {
        Self {
            v4: Regex::new(r"(?:\d{1,3}\.){3}\d{1,3}").expect("valid regex"),
            v6: Regex::new(r"(?i)(?:[0-9a-f]{0,4}:){2,7}[0-9a-f]{0,4}(?:%[0-9a-z]+)?")
                .expect("valid regex"),
            mac: Regex::new(r"(?i)\b[0-9a-f]{2}(?:([:\-])[0-9a-f]{2})(?:[:\-][0-9a-f]{2}){4}\b")
                .expect("valid regex"),
            // A timestamp is not enough reason to scan Unicode word boundaries.
            mac_shape: Regex::new(r"(?-u)[0-9a-fA-F]{2}(?:[:-][0-9a-fA-F]{2}){5}")
                .expect("MAC address without boundaries"),
            phone: Regex::new(r"\+\d[\d \-()]{8,18}\d").expect("valid regex"),
        }
    }
}

// A 20-octet X.509 extension can look like three consecutive MACs.
// Require the complete labelled field, and never skip an adjacent address.
fn x509_key_identifier(text: &str, start: usize, end: usize) -> bool {
    use kaponir_core::engine::{ceil_boundary, floor_boundary};
    let left = ceil_boundary(text, start.saturating_sub(144));
    let right = floor_boundary(text, (end + 64).min(text.len()));
    let line = text[left..right].split_at(start - left);
    let mut lines = line.0.rsplit('\n');
    let current = lines
        .next()
        .unwrap_or_default()
        .trim_start_matches([' ', '\t']);
    // OpenSSL emits both a single line and an indented continuation.
    // An unrelated preceding line may never provide the label.
    let previous = lines.next().map(|v| v.trim_matches([' ', '\t', '\r']));
    let label = |v: &str| {
        matches!(
            v,
            "X509v3 Authority Key Identifier" | "X509v3 Subject Key Identifier"
        )
    };
    let value = if let Some((field, part)) = current.split_once(':')
        && label(field)
    {
        part.trim_start_matches([' ', '\t'])
    } else if line
        .0
        .rsplit('\n')
        .next()
        .is_some_and(|v| v.starts_with([' ', '\t']))
        && previous
            .and_then(|v| v.strip_suffix(':'))
            .is_some_and(label)
    {
        current
    } else {
        return false;
    };
    let rest = line
        .1
        .split(['\r', '\n'])
        .next()
        .unwrap_or_default()
        .trim_end();
    let head = value.strip_prefix("keyid:").unwrap_or(value);
    head.len() + rest.len() == 59
        && head.bytes().chain(rest.bytes()).enumerate().all(|(i, b)| {
            if i % 3 == 2 {
                b == b':'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

fn is_netmask(ip: Ipv4Addr) -> bool {
    let v = u32::from(ip);
    v != 0 && v.leading_ones() + v.trailing_zeros() == 32 && ip.octets()[0] == 255
}

impl Recognizer for Network {
    fn id(&self) -> &str {
        ID
    }

    fn analyze(&self, input: &Input<'_>, _ctx: &AnalyzeCtx<'_>, out: &mut Vec<Candidate>) {
        let text = input.text;
        for m in self.v4.find_iter(text) {
            let before = char_before(text, m.start());
            let after = char_after(text, m.end());
            if before.is_some_and(|c| c.is_alphanumeric() || c == '.')
                || after.is_some_and(|c| c.is_alphanumeric())
                || (after == Some('.')
                    && text[m.end() + 1..].starts_with(|c: char| c.is_ascii_digit()))
            {
                continue;
            }
            let Ok(ip) = m.as_str().parse::<Ipv4Addr>() else {
                continue;
            };
            if ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_broadcast()
                || is_netmask(ip)
                || PUBLIC_IPS.contains(&m.as_str())
            {
                continue;
            }
            let prior = if ip.is_private() || ip.is_link_local() || ip.octets()[0] == 100 {
                0.92
            } else {
                0.85
            };
            out.push(Candidate::new(
                m.start(),
                m.end(),
                "IP",
                Category::Network,
                ID,
                prior,
            ));
        }
        for m in self.v6.find_iter(text) {
            let before = char_before(text, m.start());
            let after = char_after(text, m.end());
            if before.is_some_and(|c| c.is_alphanumeric() || matches!(c, ':' | '.' | '_'))
                || after.is_some_and(|c| c.is_alphanumeric() || matches!(c, ':' | '.' | '_'))
            {
                continue;
            }
            let addr = m.as_str().split('%').next().unwrap_or_default();
            let Ok(ip) = addr.parse::<Ipv6Addr>() else {
                continue;
            };
            if ip.is_loopback() || ip.is_unspecified() || addr.matches(':').count() < 2 {
                continue;
            }
            // `12:30:45` и подобное не парсится как IPv6, но `::1`-подобные короткие формы — да.
            if !addr.contains("::") && addr.split(':').count() < 8 {
                continue;
            }
            if addr.split(':').filter(|p| !p.is_empty()).count() <= 1 {
                let prefix = text[..m.start()].trim_end().to_lowercase();
                let address_context = before == Some('[')
                    || prefix.ends_with("ip=")
                    || prefix.ends_with("ip:")
                    || ["ip", "ipv6", "address", "адрес"]
                        .iter()
                        .any(|word| prefix.ends_with(word));
                if !address_context {
                    continue;
                }
            }
            out.push(Candidate::new(
                m.start(),
                m.start() + addr.len(),
                "IP",
                Category::Network,
                ID,
                0.85,
            ));
        }
        let mac_text = if self.mac_shape.is_match(text) {
            text
        } else {
            ""
        };
        for m in self.mac.find_iter(mac_text) {
            if x509_key_identifier(text, m.start(), m.end()) {
                continue;
            }
            out.push(Candidate::new(
                m.start(),
                m.end(),
                "MAC",
                Category::Network,
                ID,
                0.8,
            ));
        }
        for m in self.phone.find_iter(text) {
            if char_before(text, m.start()).is_some_and(|c| c.is_alphanumeric()) {
                continue;
            }
            let digits = m.as_str().chars().filter(char::is_ascii_digit).count();
            if (10..=15).contains(&digits) {
                out.push(Candidate::new(
                    m.start(),
                    m.end(),
                    "PHONE",
                    Category::Contact,
                    ID,
                    0.85,
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str) -> Vec<(String, String)> {
        let l = kaponir_core::Lexicon::default();
        let mut out = Vec::new();
        Network::new().analyze(&Input::text(text), &AnalyzeCtx::new(&l), &mut out);
        out.into_iter()
            .map(|c| (c.kind.clone(), text[c.start..c.end].to_string()))
            .collect()
    }

    #[test]
    fn ips() {
        let f = found(
            "host 10.50.12.15/24 dns 8.8.8.8 lo 127.0.0.1 mask 255.255.255.0 v1.2.3.4 at 12:30:45 ip fe80::1%eth0 2001:db8:0:0:0:0:0:1",
        );
        let ips: Vec<&str> = f.iter().map(|(_, v)| v.as_str()).collect();
        assert_eq!(ips, vec!["10.50.12.15", "fe80::1", "2001:db8:0:0:0:0:0:1"]);
    }

    #[test]
    fn ipv6_does_not_match_inside_code_identifiers() {
        let f = found("Type::Call Some::from_value module::f ::fmt e:: namespace::C");
        assert!(f.is_empty(), "{f:?}");
        let f = found("ip=::c; [::f] fe80::abcd%eth0");
        assert_eq!(
            f.iter().map(|(_, v)| v.as_str()).collect::<Vec<_>>(),
            ["::c", "::f", "fe80::abcd"]
        );
    }

    #[test]
    fn mac_and_phone() {
        let f = found("mac 00:1A:2b:3c:4D:5e call +7 (912) 345-67-89");
        assert_eq!(f[0].0, "MAC");
        assert_eq!(
            f[1],
            ("PHONE".to_string(), "+7 (912) 345-67-89".to_string())
        );
    }
}
