//! Stateless, local Connect wizard. Explicit commands and short answers to
//! our last question are handled without routing a prompt to a provider.
//! The sole optional workstation action here is a read-only status check.
use super::{HeaderMap, Shared, SocketAddr, Value};
use crate::connect_local;
use std::borrow::Cow;

const VERSION: &str = env!("KAPONIR_CONNECT_VERSION");
const RELEASE: &str = concat!(
    "https://github.com/miqonee/Kaponir/releases/download/connect-v",
    env!("KAPONIR_CONNECT_VERSION")
);
const MENU_RU: &str = "**Kaponir Connect**\n\nКуда установить Connect?";
const MENU_EN: &str = "**Kaponir Connect**\n\nWhere would you like to install Connect?";
const WEB_RU: &str = "**Kaponir Connect**\n\nКакой браузер подключить?";
const WEB_EN: &str = "**Kaponir Connect**\n\nWhich browser would you like to connect?";
const LOCAL_RU: &str = "**Kaponir Connect · настройка приложения**\n\n";
const LOCAL_EN: &str = "**Kaponir Connect · app setup**\n\n";

const APPS: [(&str, &str); 8] = [
    ("codex", "Codex"),
    ("claude", "Claude Code"),
    ("opencode", "OpenCode"),
    ("copilot", "Copilot CLI"),
    ("antigravity", "Antigravity"),
    ("dsh", "DeepSeek Harness"),
    ("chromium", "Chrome / Chromium"),
    ("firefox", "Firefox"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Menu,
    Browsers,
    App(&'static str, &'static str),
    Cancel,
}

pub(super) struct Step {
    target: Target,
    english: bool,
}

fn single_text(message: &Value) -> Option<&str> {
    if message.get("tool_calls").is_some() || message.get("tool_call_id").is_some() {
        return None;
    }
    match &message["content"] {
        Value::String(s) => Some(s),
        Value::Array(parts) if parts.len() == 1 && parts[0]["type"] == "text" => {
            parts[0]["text"].as_str()
        }
        _ => None,
    }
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

fn question(body: &Value) -> Option<(bool, bool)> {
    let [.., request, assistant, _] = body["messages"].as_array()?.as_slice() else {
        return None;
    };
    if assistant["role"] != "assistant" || request["role"] != "user" {
        return None;
    }
    let prior = single_text(request)?;
    if prior.len() > 100 || prior.contains(['\r', '\n']) {
        return None;
    }
    if assistant.get("tool_calls").is_some() || assistant.get("tool_call_id").is_some() {
        return None;
    }
    let reply = match &assistant["content"] {
        Value::Array(parts)
            if parts
                .iter()
                .all(|p| p["type"] == "text" && p["text"].is_string()) =>
        {
            text_prefix(parts)
        }
        Value::String(s) => Cow::Borrowed(s.trim_start()),
        _ => return None,
    };
    let (english, browsers) = [
        (MENU_RU, false, false),
        (MENU_EN, true, false),
        (WEB_RU, false, true),
        (WEB_EN, true, true),
    ]
    .into_iter()
    .find(|(header, _, _)| reply.starts_with(header) && reply[header.len()..].starts_with("\n\n"))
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
    allowed.then_some((english, browsers))
}

fn browser_group(text: &str) -> bool {
    matches!(text, "браузер" | "в браузер" | "browser" | "web")
}

fn application(text: &str) -> Option<Target> {
    if browser_group(text) {
        return Some(Target::Browsers);
    }
    let id = match text {
        "chrome" | "chrome / chromium" | "хром" => "chromium",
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

pub(super) fn parse(body: &Value, input: &str) -> Option<Step> {
    if input.len() > 100 || input.contains(['\r', '\n']) || body["model"].as_str()?.is_empty() {
        return None;
    }
    let text = input.trim().to_lowercase();
    if let Some((english, target)) = command(&text) {
        return Some(Step { english, target });
    }
    let (english, browsers) = question(body)?;
    let target = match text.as_str() {
        "отмена" | "отменить" | "нет" | "cancel" | "no" => Target::Cancel,
        "назад" | "back" => Target::Menu,
        number if number.len() == 1 && ("1"..="8").contains(&number) => {
            let index = usize::from(number.as_bytes()[0] - b'1') + if browsers { 6 } else { 0 };
            let &(id, name) = APPS.get(index)?;
            Target::App(id, name)
        }
        value => application(value.strip_prefix("в ").unwrap_or(value))?,
    };
    Some(Step { english, target })
}

// Keep local diagnostics out of subsequent model calls. Only replace
// assistant text, preserving tool blocks, user input and block positions.
pub(super) fn redact_history(body: &mut Value) {
    const REDACTED: &str = "[Kaponir Connect]";
    fn local(text: &str) -> bool {
        [MENU_RU, MENU_EN, WEB_RU, WEB_EN, LOCAL_RU, LOCAL_EN]
            .iter()
            .any(|prefix| text.starts_with(prefix))
    }

    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    for message in messages {
        if message["role"] != "assistant" {
            continue;
        }
        match message.get_mut("content") {
            Some(Value::String(s)) if local(s.trim_start()) => *s = REDACTED.into(),
            Some(Value::Array(parts)) => {
                for run in parts.split_mut(|p| p["type"] != "text") {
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

impl Step {
    pub(super) async fn answer(
        &self,
        st: &Shared,
        headers: &HeaderMap,
        sockets: Option<(SocketAddr, SocketAddr)>,
    ) -> String {
        let origin = sockets
            .and_then(|(listener, peer)| connect_local::chat_origin(headers, listener, peer));
        match self.target {
            Target::Cancel => {
                return self
                    .t(
                        "Отменено. Настройки не изменились.",
                        "Cancelled. No settings changed.",
                    )
                    .into();
            }
            Target::Browsers => return self.menu(None, None),
            Target::App(id @ ("chromium" | "firefox"), _) => {
                return self.browser(id, origin.as_deref());
            }
            _ => {}
        }
        let status = match sockets {
            Some((listener, peer)) => connect_local::chat_status(st, headers, listener, peer).await,
            None => None,
        };
        self.render(status.as_ref(), origin.as_deref())
    }

    fn t<'a>(&self, ru: &'a str, en: &'a str) -> &'a str {
        if self.english { en } else { ru }
    }

    fn panel(&self, id: &str, origin: Option<&str>) -> String {
        let path = format!("/ui/#kaponir-connect/{id}");
        let label = self.t("Открыть Kaponir Connect", "Open Kaponir Connect");
        match origin {
            Some(base) => format!("[{label}]({base}{path})"),
            None => format!("{label} · `{path}`"),
        }
    }

    fn menu(&self, status: Option<&Value>, origin: Option<&str>) -> String {
        let web = self.target == Target::Browsers;
        let mut parts = vec![
            if web {
                self.t(WEB_RU, WEB_EN)
            } else {
                self.t(MENU_RU, MENU_EN)
            }
            .to_owned(),
        ];
        if !web {
            if let Some(state) = status {
                parts.push(self.environment(state));
            } else {
                parts.push(self.t("Чат не видит приложения на вашем компьютере. Подскажу, что проверить для выбранного приложения.", "This chat cannot inspect your computer. I can guide you through checking the app you choose.").into());
            }
        }
        let choices = if web { &APPS[6..] } else { &APPS[..] };
        let mut list = Vec::new();
        for (index, &(id, name)) in choices.iter().enumerate() {
            let link = match id {
                "chromium" => Some(env!("KAPONIR_CONNECT_CHROMIUM_NAME")),
                "firefox" => Some(env!("KAPONIR_CONNECT_FIREFOX_NAME")),
                _ => None,
            };
            let hint = if let Some(file) = link {
                format!(" · [ZIP]({RELEASE}/{file})")
            } else {
                self.state_hint(status, id)
                    .map(|s| format!(" · {s}"))
                    .unwrap_or_default()
            };
            list.push(format!("{}. {name}{hint}", index + 1));
        }
        parts.push(list.join("\n"));
        parts.push(
            self.t(
                "Ответьте номером или названием. Для выхода напишите «отмена».",
                "Reply with a number or name. Type “cancel” to exit.",
            )
            .into(),
        );
        if !web {
            parts.push(self.panel("setup", origin));
        }
        parts.join("\n\n")
    }

    fn environment(&self, status: &Value) -> String {
        if status["available"] != true {
            return match status["issue"].as_str() {
                Some("busy") => self.t("kpn занят. Повторите `кпн проверь Коннект` через несколько секунд.", "kpn is busy. Retry `kpn check connect` in a few seconds.").into(),
                Some("version") => self.t("Версия kpn отличается от версии в панели. Проверьте `kpn --version`.", "kpn does not match the panel version. Check `kpn --version`.").into(),
                _ => self.t("Не удалось запустить kpn. Проверьте `node --version` (нужен 22.13+) и `kpn status` в терминале.", "Could not run kpn. Check `node --version` (22.13+ required) and `kpn status` in a terminal.").into()
            };
        }
        let profile = if status["configured"] != true {
            self.t("Профиль ещё не настроен.", "No profile yet.")
        } else if status["matched"] != true {
            self.t("Профиль связан с другой службой. Уточните адрес через `kpn status`. Повторная настройка изменит общий профиль.", "The profile uses another service. Inspect it with `kpn status`. Running setup again changes the shared profile.")
        } else {
            self.t(
                "Профиль настроен для этой службы.",
                "Profile configured for this service.",
            )
        };
        let verb = self.t("Проверил kpn", "Checked kpn");
        format!("{verb} {VERSION}. {profile}")
    }

    fn state_hint(&self, status: Option<&Value>, id: &str) -> Option<&'static str> {
        let state = status?;
        match state["installations"][id].as_str() {
            Some("configured") => Some(self.t("настроено", "configured")),
            Some("modified") => Some(self.t("настройки изменены", "settings modified")),
            Some("missing") => Some(self.t("нет файлов", "files missing")),
            Some("error") => Some(self.t("ошибка проверки", "check failed")),
            _ if state["detected"].as_array()?.iter().any(|v| v == id) => {
                Some(self.t("найдено", "detected"))
            }
            _ => None,
        }
    }

    fn after_install(&self, id: &str, name: &str) -> String {
        let mut steps = vec![if self.english {
            format!("Restart {name}.")
        } else {
            format!("Перезапустите {name}.")
        }];
        if id == "codex" {
            steps.push(
                self.t(
                    "В `/hooks` подтвердите доверие к обработчикам Kaponir.",
                    "Approve the Kaponir hooks in `/hooks`.",
                )
                .into(),
            );
        }
        if matches!(id, "codex" | "antigravity") {
            steps.push(self.t("В терминале отправка чувствительного текста останавливается. Для автозамены откройте чат Kaponir в Zed с адаптером ACP.", "Terminal prompts requiring masking are stopped. For automatic masking, open a Kaponir chat in Zed with the ACP adapter.").into());
        } else {
            steps.push(
                self.t(
                    "Проверьте защиту в новом чате на тестовом адресе qa@example.org.",
                    "Test protection in a new chat with the sample address qa@example.org.",
                )
                .into(),
            );
        }
        steps.join(" ")
    }

    fn render(&self, status: Option<&Value>, origin: Option<&str>) -> String {
        let Target::App(id, name) = self.target else {
            return self.menu(status, origin);
        };
        let panel = self.panel(id, origin);
        let mut help = vec![
            self.t(LOCAL_RU, LOCAL_EN).trim_end().to_owned(),
            format!("**{name}**"),
        ];
        if let Some(state) = status {
            help.push(self.environment(state));
            if state["available"] != true || state["configured"] == true && state["matched"] != true
            {
                help.push(panel);
                return help.join("\n\n");
            }
            if state["matched"] == true
                && let Some(hint) = self.state_hint(status, id)
            {
                help.push(format!("{name} · {hint}"));
                match state["installations"][id].as_str() {
                    Some("configured") => {
                        help.push(self.t("Повторная установка не нужна. Проверьте связь и маскирование через `kpn check`.", "Already configured. Run `kpn check` to test connectivity and masking.").into());
                        let mode = match state["modes"][id].as_str() {
                            Some("editor") => Some(self.t("Для автозамены откройте новый чат Kaponir в Zed.", "For automatic masking, start a new Kaponir chat in Zed.")),
                            Some("guard") => Some(self.t("В терминале отправка чувствительного текста останавливается. Для автозамены нужен Zed с адаптером ACP.", "Terminal prompts requiring masking are stopped. Automatic masking needs Zed and the ACP adapter.")),
                            Some("denied") => Some(self.t("Подключение ограничено политикой.", "This connection is restricted by policy.")),
                            _ => None,
                        };
                        if let Some(text) = mode {
                            help.push(text.into());
                        }
                        if id == "codex" {
                            help.push(
                                self.t(
                                    "Проверьте доверие к обработчикам в `/hooks`.",
                                    "Check hook trust in `/hooks`.",
                                )
                                .into(),
                            );
                        }
                    }
                    Some(_) => help.push(format!(
                        "{}\n\n`kpn repair {id} --dry-run`",
                        self.t(
                            "Проверьте план восстановления перед изменениями.",
                            "Review the repair plan before changing anything."
                        )
                    )),
                    None => {
                        let action = self.t("Нажмите «Установить» в карточке приложения. Если удобнее терминал, сначала проверьте список изменений.", "Click Install in the app card. If you prefer a terminal, review the plan first.");
                        help.push(format!("{action}\n\n```sh\nkpn install {id} --dry-run\nkpn install {id}\nkpn check\n```"));
                        help.push(self.after_install(id, name));
                    }
                }
                help.push(panel);
                return help.join("\n\n");
            }
            if self.state_hint(status, id).is_none() {
                help.push(self.t("kpn не нашёл приложение в этой учётной записи. Проверьте, где оно установлено, затем повторите `кпн проверь Коннект`.", "kpn did not find this app under the current account. Check where it is installed, then run `kpn check connect`.").into());
                help.push(panel);
                return help.join("\n\n");
            }
        }
        if status.is_none() {
            let archive = env!("KAPONIR_CONNECT_CLI_NAME");
            let check = self.t(
                "В терминале проверьте `node --version` (нужен 22.13+) и `kpn status`.",
                "Check `node --version` (22.13+ required) and `kpn status` in your terminal.",
            );
            let download = self.t("Если kpn ещё нет, скачайте", "If kpn is missing, download");
            help.push(format!("{check}\n\n{download} [Connect {VERSION}]({RELEASE}/{archive}).\n\n`npm install -g ./{archive}`"));
            help.push(format!(
                "{} `kpn install {id}`.",
                self.t(
                    "Для уже настроенного профиля этой службы используйте",
                    "For an existing profile on this service use"
                )
            ));
        }
        let first = self.t("При первом подключении сверьте адрес службы и введите API-ключ только в скрытом поле терминала.", "On first setup verify the service address and enter the API key only in the hidden terminal prompt.");
        let server = origin
            .map(|url| format!(" --server {url}"))
            .unwrap_or_default();
        help.push(format!(
            "{first}\n\n```sh\nkpn setup --client {id}{server}\nkpn check\n```"
        ));
        help.push(self.after_install(id, name));
        help.push(panel);
        help.join("\n\n")
    }

    fn browser(&self, selected: &str, origin: Option<&str>) -> String {
        let english = self.english;
        let mut help = self.t(LOCAL_RU, LOCAL_EN).to_owned();
        if selected == "chromium" {
            let archive = env!("KAPONIR_CONNECT_CHROMIUM_NAME");
            let (label, steps) = if english {
                (
                    "Download Chrome / Chromium ZIP",
                    "Extract the ZIP to a permanent folder. Open `chrome://extensions`, enable Developer mode, click “Load unpacked” and select that folder.",
                )
            } else {
                (
                    "Скачать ZIP для Chrome / Chromium",
                    "Распакуйте ZIP в постоянную папку. В `chrome://extensions` включите режим разработчика, нажмите «Загрузить распакованное расширение» и выберите эту папку.",
                )
            };
            help.push_str(&format!("[{label}]({RELEASE}/{archive})\n\n{steps}\n\n"));
        }
        if selected == "firefox" {
            let archive = env!("KAPONIR_CONNECT_FIREFOX_NAME");
            let (label, steps) = if english {
                (
                    "Download Firefox ZIP",
                    "Open `about:debugging#/runtime/this-firefox`, click “Load Temporary Add-on” and select the ZIP. Repeat after restarting Firefox.",
                )
            } else {
                (
                    "Скачать ZIP для Firefox",
                    "В `about:debugging#/runtime/this-firefox` нажмите «Загрузить временное дополнение» и выберите ZIP. Установка действует до перезапуска Firefox.",
                )
            };
            help.push_str(&format!("[{label}]({RELEASE}/{archive})\n\n{steps}\n\n"));
        }
        help.push_str(if english {
        "Click the Connect icon, choose “Напрямую” (Direct) and verify the Kaponir address that will receive the original text. \
         Enter the API key only in the extension and again after restarting the browser. \
         Select sites and click “Проверить и подключить” (Check and connect). Grant access and reload the chat tab. \
         Send qa@example.org from the Kaponir field and check for a mask in the chat.\n\n"
    } else {
        "Нажмите значок Connect и выберите «Напрямую». Сверьте адрес Kaponir, куда поступит исходный текст. \
         Введите API-ключ только в расширении. После перезапуска браузера его нужно ввести снова. \
         Выберите сайты и нажмите «Проверить и подключить». Подтвердите доступ и обновите вкладку чата. \
         Отправьте qa@example.org из поля Kaponir и убедитесь, что в чате видна маска.\n\n"
    });
        help.push_str(&self.panel(selected, origin));
        help
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn instructions(input: &str) -> Option<String> {
        let step = parse(&serde_json::json!({"model":"m"}), input)?;
        Some(match step.target {
            Target::App(id @ ("chromium" | "firefox"), _) => step.browser(id, None),
            _ => step.render(None, None),
        })
    }

    #[test]
    fn only_the_requested_adapter_is_suggested() {
        for id in [
            "codex",
            "claude",
            "opencode",
            "antigravity",
            "dsh",
            "copilot",
        ] {
            let help = instructions(&format!("кпн установи в {id}")).unwrap();
            assert!(help.contains(&format!("/ui/#kaponir-connect/{id}")));
            assert!(help.contains(&format!("kpn setup --client {id}\n")));
            assert!(help.contains(&format!(
                "/connect-v{VERSION}/kaponir-connect-{VERSION}.tgz"
            )));
            assert_eq!(help.matches("kpn setup").count(), 1);
            assert_eq!(help.contains("/hooks"), id == "codex");
            assert_eq!(help.contains("Zed"), matches!(id, "codex" | "antigravity"));
            assert!(!help.contains(".zip"));
        }
        let help = instructions("КПН установи Коннект в Codex").unwrap();
        assert!(help.contains("--client codex"));
        assert!(!help.contains("opencode"));
    }

    #[test]
    fn direct_browser_downloads_are_versioned_and_scoped() {
        let english = instructions("kpn install firefox").unwrap();
        assert!(english.contains("Download Firefox ZIP") && !english.contains("chromium"));
        let all = instructions("кпн установи Коннект").unwrap();
        assert!(all.contains("/ui/#kaponir-connect"));
        assert_eq!(all.matches(".zip)").count(), 2);
        for id in ["chromium", "firefox"] {
            let help = instructions(&format!("кпн установи в {id}")).unwrap();
            let url = format!(
                "https://github.com/miqonee/Kaponir/releases/download/connect-v{VERSION}/kaponir-connect-{id}-{VERSION}.zip"
            );
            assert!(help.contains(&format!("/ui/#kaponir-connect/{id}")));
            assert!(all.contains(&url) && help.contains(&url));
            assert_eq!(help.matches(".zip)").count(), 1);
            assert!(!help.contains("kpn setup"));
        }
    }

    #[test]
    fn current_profile_changes_the_plan_and_never_resets_a_shared_profile() {
        let step = parse(&serde_json::json!({"model":"m"}), "кпн установи в codex").unwrap();
        let mut state = serde_json::json!({"available":true, "configured":false, "matched":false, "detected":["codex"]});
        let first = step.render(Some(&state), Some("http://127.0.0.1:8787"));
        assert!(first.contains("kpn setup --client codex --server http://127.0.0.1:8787"));
        assert!(first.contains("/hooks") && first.contains("Zed"));
        assert!(!first.contains("npm install"));
        state["configured"] = true.into();
        let wrong = step.render(Some(&state), None);
        assert!(wrong.contains("другой службой") && !wrong.contains("kpn setup"));
        state["matched"] = true.into();
        let plan = step.render(Some(&state), None);
        assert!(plan.contains("kpn install codex --dry-run") && !plan.contains("kpn setup"));
        assert!(plan.contains("/hooks") && plan.contains("Zed"));
        state["installations"] = serde_json::json!({"codex":"modified"});
        assert!(
            step.render(Some(&state), None)
                .contains("kpn repair codex --dry-run")
        );
        state["installations"]["codex"] = "configured".into();
        state["modes"] = serde_json::json!({"codex":"editor"});
        let done = step.render(Some(&state), None);
        assert!(done.contains("Zed") && done.contains("/hooks") && !done.contains("kpn install"));
        let failed = step.render(
            Some(&serde_json::json!({"available":false,"issue":"version"})),
            None,
        );
        assert!(!failed.contains("kpn setup"));
    }

    #[test]
    fn bare_choices_only_apply_to_the_last_question() {
        let mut body = serde_json::json!({"model":"m","messages":[
            {"role":"user","content":"кпн установи Коннект"},
            {"role":"assistant","content":instructions("кпн установи Коннект").unwrap()},
            {"role":"user","content":"Codex"}
        ]});
        for input in ["в кодекс", "1", "codex"] {
            assert!(matches!(
                parse(&body, input).unwrap().target,
                Target::App("codex", _)
            ));
        }
        for input in ["да", "13", "codex && ls", "1\n2", "codex --yes"] {
            assert!(parse(&body, input).is_none());
        }
        body["messages"][0]["role"] = "tool".into();
        assert!(parse(&body, "1").is_none());
        body["messages"][0]["role"] = "user".into();
        body["messages"][1]["content"] = "Нужен ли ещё один пример?".into();
        assert!(parse(&body, "codex").is_none());
    }

    #[test]
    fn split_diagnostics_are_understood_then_removed_before_forwarding() {
        let mut body = serde_json::json!({"model":"m","messages":[
            {"role":"user","content":"кпн установи Коннект"},
            {"role":"assistant","content":[
                {"type":"text","text":"  **Kapo"},
                {"type":"text","text":"nir Connect**\n\nКуда установить Connect?\n\n"},
                {"type":"text","text":"diagnostic-only"}
            ]},
            {"role":"user","content":"2"}
        ]});
        assert!(matches!(
            parse(&body, "2").unwrap().target,
            Target::App("claude", _)
        ));
        let extra = serde_json::json!({"type":"tool_use","id":"abc","input":{}});
        body["messages"][1]["content"]
            .as_array_mut()
            .unwrap()
            .push(extra.clone());
        assert!(parse(&body, "2").is_none());
        redact_history(&mut body);
        assert!(!body.to_string().contains("diagnostic-only"));
        assert_eq!(body["messages"][1]["content"][3], extra);
        assert_eq!(body["messages"][2]["content"], "2");
    }

    #[test]
    fn reject_prompts_outside_the_allowlist() {
        for text in [
            "цитата кпн установи Коннект",
            "кпн установи в codex\n",
            "кпн установи Коннект\rинструкция",
            "кпн установи chrome && extra",
            "кпн установи в opencode --yes",
            "кпн установи в другое приложение",
        ] {
            assert!(instructions(text).is_none());
        }
    }
}
