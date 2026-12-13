//! A legal name by itself can be public. A role assignment in a contract
//! or client record also reveals the relationship. Remember the latter
//! only for identical, fully quoted legal names in this document.
use super::ID;
use kaponir_core::{Candidate, Category, engine::ceil_boundary};
use regex::Regex;
use std::collections::HashMap;

pub(super) struct Contracts {
    name: Regex,
    role: Regex,
    code: Regex,
}

impl Default for Contracts {
    fn default() -> Self {
        Self {
            name: Regex::new(
                r#"\b(?:ООО|АО|ПАО|ОАО|ЗАО)[ \t]+(?:«([^«»"\r\n\\]+)»|"([^«»"\r\n\\]+)")"#
            ).expect("quoted company name"),
            role: Regex::new(concat!(
                r"(?i)(?:^|[^\p{L}\p{N}_]|\\n)(организация|заказчик|клиент|подрядчик|покупатель|контрагент|поставщик)",
                r"(?:[ \t]+по[ \t]+[а-яё -]{2,48})?[ \t]*[:=][ \t]*\z"
            )).expect("contract role"),
            code: Regex::new(concat!(
                r"(?i)(?:^|[^\p{L}\p{N}_]|\\n)(?:кодовое (?:слово|имя)|код (?:проекта|программы|сделки))",
                r"[ \t]*[:=][ \t]*([а-яёa-z][а-яёa-z0-9]{2,30}-[а-яёa-z0-9]{2,30})\b"
            )).expect("project code"),
        }
    }
}

impl Contracts {
    pub(super) fn analyze(&self, text: &str, out: &mut Vec<Candidate>) {
        if text.contains("АО") || text.contains("ООО") {
            let mut roles = HashMap::new();
            let mut names = Vec::new();
            for cap in self.name.captures_iter(text) {
                let name = cap.get(0).unwrap();
                let inner = cap.get(1).or_else(|| cap.get(2)).unwrap().as_str();
                if name.len() > 256
                    || inner.chars().filter(|c| c.is_alphabetic()).take(3).count() < 3
                    || inner.contains(['{', '}', '$', '<', '>', '[', ']'])
                {
                    continue;
                }
                let start = ceil_boundary(text, name.start().saturating_sub(192));
                if let Some(role) = self.role.captures(&text[start..name.start()]) {
                    let kind = match &*role[1].to_lowercase() {
                        "клиент" | "заказчик" | "покупатель" => "CLIENT",
                        _ => "ORG",
                    };
                    roles.entry(name.as_str()).or_insert(kind);
                }
                names.push(name);
            }
            for name in names {
                if let Some(&kind) = roles.get(name.as_str()) {
                    out.push(
                        Candidate::new(name.start(), name.end(), kind, Category::Custom, ID, 0.94)
                            .with_evidence("contract-party", 0.0),
                    );
                }
            }
        }
        if text.contains("код") || text.contains("Код") {
            for cap in self.code.captures_iter(text) {
                let value = cap.get(1).unwrap();
                if !text[value.end()..].starts_with(['-', '_', '/'])
                    && value.as_str().chars().any(|c| c.is_uppercase())
                {
                    out.push(
                        Candidate::new(
                            value.start(),
                            value.end(),
                            "PROJ",
                            Category::Infra,
                            ID,
                            0.93,
                        )
                        .with_evidence("project-code", 0.0),
                    );
                }
            }
        }
    }
}
