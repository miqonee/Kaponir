//! Restricted commercial terms. A price, a percentage or a capitalized
//! phrase alone remains eligible for discovery without automatic redaction.
use kaponir_core::{AnalyzeCtx, Candidate, Category, Input, Recognizer, engine::ceil_boundary};
use regex::Regex;
use std::sync::LazyLock;

const ID: &str = "business";

pub(super) struct Business {
    amount: Regex,
    restricted: Regex,
    budget: Regex,
    party: Regex,
    price_role: Regex,
    public_example: Regex,
    project: Regex,
}

impl Default for Business {
    fn default() -> Self {
        let number =
            r"(?:[1-9][0-9]{0,2}(?:[ \x{A0}\x{202F}][0-9]{3}){1,4}|[0-9]{1,12})(?:[,.][0-9]{2})?";
        let space = r"[ \t\x{A0}\x{202F}]*";
        let title = r"[A-ZА-ЯЁ][a-zа-яё]{2,30}(?:[ -][A-ZА-ЯЁ][a-zа-яё]{2,30}){1,2}";
        Self {
            amount: Regex::new(&format!(
                r"\b(?:{number}{space}(?:₽|€|USD\b|RUB\b|EUR\b|руб\b)|(?:USD|EUR|RUB){space}{number}\b)"
            )).expect("monetary value"),
            restricted: Regex::new(concat!(
                r"(?i)\b(?:непубличн[а-яё]+|конфиденциальн[а-яё]+|закрыт[а-яё]+ (?:торг[а-яё]*|коммерческ[а-яё]+|смет[а-яё]+)|",
                r"персональн[а-яё]+ цен[а-яё]+|non[- ]?public|confidential|privately negotiated)\b"
            )).expect("commercial sensitivity"),
            budget: Regex::new(r"(?i)\b(?:согласованный бюджет|negotiated budget)[ \t]*[:=]?[ \t]*\z")
                .expect("negotiated budget"),
            party: Regex::new(concat!(
                r#"(?mi)^[ \t]*(?:заказчик|клиент|контрагент|client|customer)[ \t]*:[ \t]*"#,
                r#"(?:[а-яёa-z]{2,6}[ \t]+)?["«][^"«»\r\n{}<>]{3,96}["»]"#
            )).expect("named contracting party"),
            price_role: Regex::new(concat!(
                r"(?i)\b(?:цен[аыу]|ставк[ауи]|стоимость|сумм[ау]|бюджет|budget|price|fee|rate|cost|amount)\b",
                r"(?:[ \t]+[a-zа-яё-]{1,25}){0,7}[ \t]*[:=]?[ \t]*\z"
            )).expect("price or fee"),
            public_example: Regex::new(concat!(
                r"(?i)\b(?:учебн[а-яё]+|публичн[а-яё]+|открыт[а-яё]+|общедоступн[а-яё]+|пример|",
                r"не (?:является )?конфиденциальн[а-яё]+|public|example|sample|not confidential)\b"
            )).expect("public example"),
            project: Regex::new(&format!(concat!(
                r"(?i:\b(?:секретн[а-яё]+|внутренн[а-яё]+|конфиденциальн[а-яё]+) кодовое (?:название|имя)",
                r"(?:[ \t]+[а-яё-]+){{0,6}}|\b(?:internal|confidential|secret) code ?name)",
                r"[ \t]*[:=][ \t]*[\x60\x22«]?({0})\b",
                r"|\b({0}) (?i:is (?:the )?(?:confidential |private |secret |internal )(?:internal )?code ?name of (?:our |the )?(?:unreleased |internal )?project)\b"
            ), title)).expect("project code name"),
        }
    }
}

// Certificate subject policies often specify accepted organizations as a list.
// A company suffix in a book title or ordinary prose is not sufficient.
fn subject_organizations(text: &str, out: &mut Vec<Candidate>) {
    static SUBJECT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r#"(?i)["'](?:[a-z][a-z0-9_]{0,48}_o|organizationname)["'][ \t]*"#,
            r#"(?:=>|:|\][ \t]*\?\?)[ \t]*\[[^\]\r\n]{0,160}$"#
        ))
        .expect("subject organization list")
    });
    static COMPANY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r#"["']([A-ZА-ЯЁ][a-zA-ZА-Яа-яЁё0-9& .-]{2,62},[ \t]*"#,
            r#"(?:LLC|PLC|LTD|INC|JSC|CORP|ООО|ПАО|АО))["']"#
        ))
        .expect("company with a legal form")
    });
    if !text.contains(',') || !text.contains('[') {
        return;
    }
    for row in COMPANY.captures_iter(text) {
        let start = row.get(0).unwrap().start();
        let from = ceil_boundary(text, start.saturating_sub(480));
        let context = &text[from..start];
        if (context.contains("_ou'")
            || context.contains("_ou\"")
            || context.contains("subject['o']")
            || context.contains("subject[\"o\"]"))
            && SUBJECT.is_match(context)
            && !crate::example_heading(text, start)
            && !["Example ", "Sample ", "Demo "]
                .iter()
                .any(|prefix| row[1].starts_with(prefix))
        {
            let name = row.get(1).unwrap();
            out.push(
                Candidate::new(name.start(), name.end(), "ORG", Category::Custom, ID, 0.93)
                    .with_evidence("subject-organization-policy", 0.0),
            );
        }
    }
}

impl Recognizer for Business {
    fn id(&self) -> &str {
        ID
    }

    fn analyze(&self, input: &Input<'_>, _: &AnalyzeCtx<'_>, out: &mut Vec<Candidate>) {
        let text = input.text;
        if text.contains("_o'") || text.contains("_o\"") || text.contains("organizationName") {
            subject_organizations(text, out);
        }
        if text.contains(['₽', '€'])
            || ["USD", "RUB", "EUR", "руб"]
                .iter()
                .any(|s| text.contains(s))
        {
            for m in self.amount.find_iter(text) {
                let left = ceil_boundary(text, m.start().saturating_sub(320));
                let context = text[left..m.start()]
                    .rsplit(['\n', ';'])
                    .next()
                    .unwrap_or_default();
                let tail = &text[m.end()..];
                // An agreed budget may be public. Require a named contracting
                // party in the same paragraph and exclude public examples.
                let contract = self.budget.is_match(context) && {
                    let left = ceil_boundary(text, m.start().saturating_sub(1536));
                    let paragraph = text[left..m.start()]
                        .rsplit("\n\n")
                        .next()
                        .unwrap_or_default()
                        .rsplit("\r\n\r\n")
                        .next()
                        .unwrap_or_default();
                    self.party.is_match(paragraph) && !self.public_example.is_match(paragraph)
                };
                if (contract || self.restricted.is_match(context))
                    && self.price_role.is_match(context)
                    && !self.public_example.is_match(context)
                    && !tail.starts_with(char::is_alphanumeric)
                    && !tail
                        .strip_prefix(['.', ','])
                        .is_some_and(|p| p.starts_with(|c: char| c.is_ascii_digit()))
                {
                    out.push(
                        Candidate::new(m.start(), m.end(), "AMOUNT", Category::Financial, ID, 0.94)
                            .with_evidence("restricted-price", 0.0),
                    );
                }
            }
        }
        if [
            "кодовое",
            "Кодовое",
            "code name",
            "codename",
            "Code Name",
            "Codename",
        ]
        .iter()
        .any(|s| text.contains(s))
        {
            for cap in self.project.captures_iter(text) {
                let name = cap.get(1).or_else(|| cap.get(2)).unwrap();
                let end = &text[name.end()..];
                if end
                    .chars()
                    .next()
                    .is_none_or(|c| c.is_whitespace() || ".,!?»\x22\x60".contains(c))
                    && !end
                        .strip_prefix(' ')
                        .is_some_and(|p| p.starts_with(char::is_uppercase))
                {
                    out.push(
                        Candidate::new(name.start(), name.end(), "PROJ", Category::Infra, ID, 0.93)
                            .with_evidence("project-code-name", 0.0),
                    );
                }
            }
        }
    }
}
