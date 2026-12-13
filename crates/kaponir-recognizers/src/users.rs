//! Account handles in prose; dotted words without account context are not sufficient evidence.
use kaponir_core::{AnalyzeCtx, Candidate, Category, Input, Recognizer};
use regex::Regex;

pub struct Users {
    pattern: Regex,
    role: Regex,
    initial: Regex,
    assignments: Regex,
    owner: Regex,
    subject: Regex,
    slice: Regex,
}
impl Default for Users {
    fn default() -> Self {
        Self::new()
    }
}
impl Users {
    pub fn new() -> Self {
        Self {
            pattern: Regex::new(r"(?i)\b(?:user(?:name)?|login|author|пользовател[ьяюем]{1,3}|автор(?:а|ом)?|логин(?:а|ом)?)\s*[:=]?\s+([a-z][a-z0-9_-]{0,31}\.[a-z][a-z0-9_.-]{2,63})\b").expect("account regex"),
            role: Regex::new(concat!(
                r"(?i)\b(?:уч[её]тная запись|account)(?:[ \t]+[a-zа-яё,-]+){0,8}",
                r"(?:[ \t]+is|:)[ \t]+([a-z][a-z0-9_-]{0,31}\.[a-z][a-z0-9_-]{1,62}[0-9])\b"
            )).expect("assigned account"),
            initial: Regex::new(concat!(
                r"(?i)\b(?:(?:login|username|логин)[ \t]*[:=][ \t]*|",
                r"(?:уч[её]тная запись|user account)[ \t]+)([a-z]\.[a-z][a-z0-9_-]{2,30})\b"
            )).expect("dotted account in prose"),
            assignments: Regex::new(concat!(
                r#"(?mi)^[ \t]*(?:[0-9]+:[ \t]*)?["']?(?:username|login)["']?[ \t]*=>?[ \t]*"#,
                r#"["']([a-z][a-z0-9._-]{2,63})["'][,;]?[ \t]*\r?$"#
            )).expect("user assignment in numbered listings"),
            owner: Regex::new(concat!(
                r"(?m)(?:^[dl-][rwxstST-]{9}[.+]?[ \t]+[0-9]+[ \t]+|\buser@[0-9]+\.service[ \t]+)",
                r"([a-z]\.[a-z][a-z0-9_-]{2,31}\+?)[ \t]+"
            )).expect("POSIX account column"),
            subject: Regex::new(
                r"(?m)^[ \t]*User[ \t]{2,}([a-z][a-z0-9._-]{2,62})[ \t]*\r?\n(?:[ \t]*\r?\n)?[ \t]*ServiceAccount[ \t]+"
            ).expect("Kubernetes role binding subjects"),
            slice: Regex::new(r"/user\.slice/(user-([0-9]+)\.slice)/user@([0-9]+)\.service/")
                .expect("user control group"),
        }
    }
}
impl Recognizer for Users {
    fn id(&self) -> &str {
        "users"
    }
    fn analyze(&self, input: &Input<'_>, ctx: &AnalyzeCtx<'_>, out: &mut Vec<Candidate>) {
        for captures in self
            .pattern
            .captures_iter(input.text)
            .chain(self.initial.captures_iter(input.text))
            .chain(self.role.captures_iter(input.text))
            .chain(self.owner.captures_iter(input.text))
            .chain(self.subject.captures_iter(input.text))
            .chain(self.assignments.captures_iter(input.text))
        {
            let value = captures.get(1).expect("handle");
            let suffix = value.as_str().rsplit('.').next().unwrap_or_default();
            let tail = &input.text[value.end()..];
            if crate::is_placeholder(value.as_str())
                || ctx.lexicon.tlds.contains(suffix)
                || matches!(
                    suffix,
                    "json" | "yaml" | "yml" | "md" | "py" | "rs" | "txt" | "toml"
                )
                || tail.starts_with(['@', '/', '-'])
                || tail
                    .strip_prefix('.')
                    .is_some_and(|s| s.starts_with(char::is_alphanumeric))
            {
                continue;
            }
            out.push(
                Candidate::new(
                    value.start(),
                    value.end(),
                    "USER",
                    Category::Identity,
                    "users",
                    0.9,
                )
                .with_evidence("account-context", 1.5),
            );
        }
        if input.text.contains("/user.slice/") {
            for cap in self.slice.captures_iter(input.text) {
                let uid = cap.get(2).unwrap();
                if cap[2] == cap[3] && uid.as_str().parse::<u32>().is_ok_and(|v| v >= 1000) {
                    let slice = cap.get(1).unwrap();
                    for m in [slice, cap.get(3).unwrap()] {
                        out.push(
                            Candidate::new(
                                m.start(),
                                m.end(),
                                "ID",
                                Category::Identity,
                                "users",
                                0.93,
                            )
                            .with_evidence("systemd-user", 0.0),
                        );
                    }
                }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accounts_need_context_and_are_not_domains_or_files() {
        let lex = kaponir_core::Lexicon::default();
        let mut values = Vec::new();
        let text = "Сообщение от пользователя m.goloshanov; Author: a.petrov. user config.json; m.goloshanov";
        Users::new().analyze(&Input::text(text), &AnalyzeCtx::new(&lex), &mut values);
        assert_eq!(
            values.iter().map(|v| v.surface(text)).collect::<Vec<_>>(),
            vec!["m.goloshanov", "a.petrov"]
        );
    }
}
