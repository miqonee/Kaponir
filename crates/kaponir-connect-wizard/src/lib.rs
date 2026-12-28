//! Stateless Connect dialogue. The caller validates the API envelope, applies
//! current permissions to every step and supplies only trusted menu hints.
//! History identifies a choice. It never grants access or triggers an install.
use serde_json::Value;
use std::borrow::Cow;

const MENU_RU: &str = "**Kaponir Connect**\n\nКуда установить Connect?";
const MENU_EN: &str = "**Kaponir Connect**\n\nWhere would you like to install Connect?";
const WEB_RU: &str = "**Kaponir Connect**\n\nКакой браузер подключить?";
const WEB_EN: &str = "**Kaponir Connect**\n\nWhich browser would you like to connect?";
pub const LOCAL_RU: &str = "**Kaponir Connect · настройка приложения**\n\n";
pub const LOCAL_EN: &str = "**Kaponir Connect · app setup**\n\n";

/// Serve as a same-origin ES module, alongside the panel or portal.
pub const CHROME_SETUP_JS: &str = include_str!("chrome.mjs");

pub const APPS: [(&str, &str); 8] = [
    ("codex", "Codex"),
    ("claude", "Claude Code"),
    ("opencode", "OpenCode"),
    ("copilot", "Copilot CLI"),
    ("antigravity", "Antigravity"),
    ("dsh", "DeepSeek Harness"),
    ("chromium", "Chrome / Chromium"),
    ("firefox", "Firefox"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Menu,
    Browsers,
    App(&'static str, &'static str),
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step {
    pub target: Target,
    pub english: bool,
}

pub fn is_browser(id: &str) -> bool {
    matches!(id, "chromium" | "firefox")
}

fn plain(message: &Value, role: &str) -> bool {
    message["role"] == role
        && message.get("type").is_none_or(|t| t == "message")
        && [
            "tool_calls",
            "tool_call_id",
            "function_call",
            "attachments",
            "audio",
        ]
        .iter()
        .all(|key| message.get(*key).is_none())
}

pub fn user_text(message: &Value) -> Option<&str> {
    if !plain(message, "user") {
        return None;
    }
    match &message["content"] {
        Value::String(s) => Some(s),
        Value::Array(parts)
            if parts.len() == 1
                && matches!(parts[0]["type"].as_str(), Some("text" | "input_text")) =>
        {
            parts[0]["text"].as_str()
        }
        _ => None,
    }
}

fn assistant_text(p: &Value) -> bool {
    matches!(p["type"].as_str(), Some("text" | "output_text")) && p["text"].is_string()
}

// A client can split a replayed assistant message at any character,
// including in the heading. Never concatenate an entire conversation.
fn text_prefix(parts: &[Value]) -> Cow<'_, str> {
    if let [part] = parts {
        return Cow::Borrowed(part["text"].as_str().unwrap_or_default().trim_start());
    }
    parts
        .iter()
        .filter_map(|part| part["text"].as_str())
        .flat_map(str::chars)
        .skip_while(|c| c.is_whitespace())
        .take(96)
        .collect::<String>()
        .into()
}

// Bound replay processing even if the request contains a long transcript.
fn question(turns: &[Value]) -> Option<(bool, bool, Cow<'_, str>)> {
    let [.., request, assistant, _] = turns else {
        return None;
    };
    let prior = user_text(request)?;
    if prior.len() > 100 || prior.contains(['\r', '\n']) || !plain(assistant, "assistant") {
        return None;
    }
    let reply: Cow<'_, str> = match &assistant["content"] {
        Value::Array(parts) if parts.len() <= 256 => {
            let mut s = String::new();
            for part in parts {
                let text = part["text"].as_str()?;
                if !assistant_text(part) || text.len() + s.len() > 8192 {
                    return None;
                }
                s.push_str(text);
            }
            Cow::Owned(s)
        }
        Value::String(s) if s.len() <= 8192 => Cow::Borrowed(s),
        _ => return None,
    };
    let text = reply.trim_start();
    let (english, browsers) = [
        (MENU_RU, false, false),
        (MENU_EN, true, false),
        (WEB_RU, false, true),
        (WEB_EN, true, true),
    ]
    .into_iter()
    .find(|(header, _, _)| text.starts_with(header) && text[header.len()..].starts_with("\n\n"))
    .map(|(_, en, web)| (en, web))?;
    let prior = prior.trim().to_lowercase();
    let expected = if browsers {
        Target::Browsers
    } else {
        Target::Menu
    };
    let allowed = command(&prior).is_some_and(|(_, target)| target == expected)
        || (browsers && browser_group(&prior))
        || (!browsers && matches!(prior.as_str(), "назад" | "back"));
    allowed.then_some((english, browsers, reply))
}

fn browser_group(text: &str) -> bool {
    matches!(text, "браузер" | "в браузер" | "browser" | "web")
}

fn application(text: &str) -> Option<Target> {
    if browser_group(text) {
        return Some(Target::Browsers);
    }
    let id = match text {
        "chrome" | "google chrome" | "chrome / chromium" | "хром" | "гугл хром" => {
            "chromium"
        }
        "файрфокс" => "firefox",
        "claude code" | "cc" | "клод" => "claude",
        "codex cli" | "кодекс" => "codex",
        "copilot cli" => "copilot",
        "antigravity cli" | "agy" => "antigravity",
        "deepseek harness" => "dsh",
        other => other,
    };
    APPS.into_iter()
        .find(|(key, _)| *key == id)
        .map(|(key, name)| Target::App(key, name))
}

fn command(text: &str) -> Option<(bool, Target)> {
    if matches!(
        text,
        "кпн проверь коннект" | "кпн проверь connect" | "kpn check connect"
    ) {
        return Some((text.starts_with("kpn "), Target::Menu));
    }
    let target = text
        .strip_prefix("кпн установи ")
        .or_else(|| text.strip_prefix("kpn install "))?;
    let target = target
        .strip_prefix("коннект в ")
        .or_else(|| target.strip_prefix("connect в "))
        .or_else(|| target.strip_prefix("connect in "))
        .or_else(|| target.strip_prefix("в "))
        .unwrap_or(target);
    let choice = match target {
        "коннект" | "connect" => Target::Menu,
        value => application(value)?,
    };
    Some((text.starts_with("kpn "), choice))
}

// Resolve a number against the actual menu, never against a new policy
// snapshot. If the administrator changes the list, "1" still means the app
// the employee chose. The caller must reauthorize that app.
fn numbered(reply: &str, number: &str, browsers: bool) -> Option<Target> {
    let prefix = format!("{number}. ");
    let mut rows = reply.lines().filter_map(|line| line.strip_prefix(&prefix));
    let name = rows.next()?.split(" · ").next()?;
    if rows.next().is_some() {
        return None;
    }
    APPS.into_iter()
        .find(|(id, title)| *title == name && (!browsers || is_browser(id)))
        .map(|(id, title)| Target::App(id, title))
}

pub fn parse(turns: &[Value], input: &str) -> Option<Step> {
    if input.len() > 100 || input.contains(['\r', '\n']) {
        return None;
    }
    let text = input.trim().to_lowercase();
    if let Some((english, target)) = command(&text) {
        return Some(Step { english, target });
    }
    let (english, browsers, reply) = question(turns)?;
    let target = match text.as_str() {
        "отмена" | "отменить" | "нет" | "cancel" | "no" => Target::Cancel,
        "назад" | "back" => Target::Menu,
        n if n.len() == 1 && ("1"..="8").contains(&n) => numbered(&reply, n, browsers)?,
        value => application(value.strip_prefix("в ").unwrap_or(value))?,
    };
    Some(Step { english, target })
}

impl Step {
    /// Only after the caller has authorized Chromium and selected a trusted package.
    pub fn chrome_setup(&self) -> &'static str {
        self.t(
            "В настольном Chrome откройте мастер, нажмите **«Подготовить для Chrome»** и выберите, где хранить расширение. Connect сам скачает, проверит и распакует пакет.\n\nВ `chrome://extensions` включите режим разработчика и нажмите **«Загрузить распакованное расширение»**. Выберите папку, которую покажет мастер.",
            "Open the wizard in desktop Chrome, click **Prepare for Chrome** and choose where to keep the extension. Connect will download, verify and unpack it.\n\nIn `chrome://extensions`, enable Developer mode, click **Load unpacked** and select the folder shown by the wizard.",
        )
    }

    pub fn t<'a>(&self, ru: &'a str, en: &'a str) -> &'a str {
        if self.english { en } else { ru }
    }

    pub fn cancelled(&self) -> &'static str {
        self.t(
            "Отменено. Настройки не изменились.",
            "Cancelled. No settings changed.",
        )
    }

    /// Return None for an empty selection. A missing hint suppresses that app.
    pub fn menu(
        &self,
        intro: &str,
        mut hint: impl FnMut(&str) -> Option<String>,
    ) -> Option<String> {
        let web = self.target == Target::Browsers;
        let mut parts = vec![if web {
            self.t(WEB_RU, WEB_EN)
        } else {
            self.t(MENU_RU, MENU_EN)
        }];
        if !intro.is_empty() {
            parts.push(intro);
        }
        let mut list = Vec::new();
        for (id, name) in APPS {
            if web && !is_browser(id) {
                continue;
            }
            if let Some(hint) = hint(id) {
                let suffix = if hint.is_empty() {
                    hint
                } else {
                    format!(" · {hint}")
                };
                list.push(format!("{}. {name}{suffix}", list.len() + 1));
            }
        }
        if list.is_empty() {
            return None;
        }
        let rows = list.join("\n");
        parts.push(&rows);
        parts.push(self.t(
            "Ответьте номером или названием. Для выхода напишите «отмена».",
            "Reply with a number or name. Type “cancel” to exit.",
        ));
        Some(parts.join("\n\n"))
    }
}

// Keep local diagnostics out of subsequent model calls. Only replace
// assistant text, preserving tool blocks, user input and block positions.
pub fn redact_history(messages: &mut [Value]) {
    const REDACTED: &str = "[Kaponir Connect]";
    fn local(text: &str) -> bool {
        [MENU_RU, MENU_EN, WEB_RU, WEB_EN, LOCAL_RU, LOCAL_EN]
            .iter()
            .any(|prefix| text.starts_with(prefix))
    }

    for message in messages {
        if message["role"] != "assistant" {
            continue;
        }
        match message.get_mut("content") {
            Some(Value::String(s)) if local(s.trim_start()) => *s = REDACTED.into(),
            Some(Value::Array(parts)) => {
                for run in parts.split_mut(|p| !assistant_text(p)) {
                    if !run.is_empty() && local(&text_prefix(run)) {
                        for part in run {
                            part["text"] = REDACTED.into();
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn chrome_uses_the_same_guide_for_direct_commands_and_browser_choices() {
        let target = Target::App("chromium", "Chrome / Chromium");
        for (command, label) in [
            ("кпн установи Коннект в Гугл Хром", "Подготовить для Chrome"),
            ("kpn install connect in Google Chrome", "Prepare for Chrome"),
        ] {
            let step = parse(&[], command).unwrap();
            assert_eq!(step.target, target);
            assert!(step.chrome_setup().contains(label));
            assert!(step.chrome_setup().contains("chrome://extensions"));
        }
        let question = "кпн установи Коннект в браузер";
        let menu = parse(&[], question)
            .unwrap()
            .menu("", |_| Some(String::new()))
            .unwrap();
        let turns = [
            json!({"role":"user","content":question}),
            json!({"role":"assistant","content":menu}),
            Value::Null,
        ];
        for reply in ["1", "Chrome", "Хром"] {
            assert_eq!(parse(&turns, reply).unwrap().target, target);
        }
    }

    #[test]
    fn numbers_follow_the_visible_menu_even_after_a_policy_change() {
        let start = "кпн установи Коннект";
        let step = parse(&[], start).unwrap();
        let reply = step
            .menu("", |id| {
                matches!(id, "claude" | "firefox").then(|| "ok".into())
            })
            .unwrap();
        assert!(!reply.contains("Codex"));
        let mut turns = [
            json!({"role":"user","content":[{"type":"input_text","text":start}]}),
            json!({"role":"assistant","content":[{"type":"output_text","text":reply}]}),
            json!({"role":"user","content":"1"}),
        ];
        assert_eq!(
            parse(&turns, "1").unwrap().target,
            Target::App("claude", "Claude Code")
        );
        assert_eq!(
            parse(&turns, "2").unwrap().target,
            Target::App("firefox", "Firefox")
        );
        assert_eq!(parse(&turns, "3"), None);
        assert!(step.menu("", |_| None).is_none());
        assert_eq!(parse(&turns, "отмена").unwrap().target, Target::Cancel);
        assert_eq!(parse(&turns, "браузер").unwrap().target, Target::Browsers);
        redact_history(&mut turns);
        assert_eq!(turns[1]["content"][0]["text"], "[Kaponir Connect]");
        assert_eq!(parse(&turns, "1"), None);
    }

    #[test]
    fn only_a_plain_choice_immediately_after_a_question() {
        let start = "kpn install browser";
        let step = parse(&[], start).unwrap();
        let menu = step.menu("", |_| Some(String::new())).unwrap();
        assert!(menu.contains("1. Chrome") && !menu.contains("Codex"));
        let mut turns = [
            json!({"role":"user","content":start}),
            json!({"role":"assistant","content":menu}),
            json!({"role":"user","content":"2"}),
        ];
        assert!(parse(&turns, "2").unwrap().english);
        assert_eq!(parse(&turns, "back").unwrap().target, Target::Menu);
        for bad in ["2\n", "ok", "1. Chrome", "1 && x"] {
            assert!(parse(&turns, bad).is_none());
        }
        for kind in ["tool_result", "image", "output_text"] {
            assert!(
                user_text(&json!({"role":"user","content":[{"type":kind,"text":start}]})).is_none()
            );
        }
        turns[1]["tool_calls"] = json!([]);
        assert_eq!(parse(&turns, "2"), None);
        assert_eq!(parse(&[], "firefox"), None);
    }
}
