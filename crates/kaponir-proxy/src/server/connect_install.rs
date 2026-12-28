//! Stateless, local Connect wizard. Explicit commands and short answers to
//! our last question are handled without routing a prompt to a provider.
//! The sole optional workstation action here is a read-only status check.
use super::{HeaderMap, Shared, SocketAddr, Value};
use crate::connect_local;
use kaponir_connect_wizard::{self as wizard, LOCAL_EN, LOCAL_RU, Target};

const VERSION: &str = env!("KAPONIR_CONNECT_VERSION");
const RELEASE: &str = concat!(
    "https://github.com/miqonee/Kaponir/releases/download/connect-v",
    env!("KAPONIR_CONNECT_VERSION")
);

pub(super) struct Step(wizard::Step);

pub(super) fn parse(body: &Value, input: &str) -> Option<Step> {
    if body["model"].as_str()?.is_empty() {
        return None;
    }
    let turns = body["messages"].as_array().map_or(&[][..], Vec::as_slice);
    wizard::parse(turns, input).map(Step)
}

pub(super) fn redact_history(body: &mut Value) {
    if let Some(turns) = body.get_mut("messages").and_then(Value::as_array_mut) {
        wizard::redact_history(turns);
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
        match self.0.target {
            Target::Cancel => return self.0.cancelled().into(),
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

    fn panel(&self, id: &str, origin: Option<&str>) -> String {
        let path = format!("/ui/#kaponir-connect/{id}");
        let label = if id == "chromium" {
            self.0
                .t("Открыть мастер для Chrome", "Open the Chrome wizard")
        } else {
            self.0.t("Открыть Kaponir Connect", "Open Kaponir Connect")
        };
        match origin {
            Some(base) => format!("[{label}]({base}{path})"),
            None => format!("{label} · `{path}`"),
        }
    }

    fn menu(&self, status: Option<&Value>, origin: Option<&str>) -> String {
        let web = self.0.target == Target::Browsers;
        let intro = if web {
            String::new()
        } else if let Some(state) = status {
            self.environment(state)
        } else {
            self.0.t("Чат не видит приложения на вашем компьютере. Подскажу, что проверить для выбранного приложения.", "This chat cannot inspect your computer. I can guide you through checking the app you choose.").into()
        };
        let mut menu = self
            .0
            .menu(&intro, |id| {
                let file = match id {
                    "chromium" => Some(env!("KAPONIR_CONNECT_CHROMIUM_NAME")),
                    "firefox" => Some(env!("KAPONIR_CONNECT_FIREFOX_NAME")),
                    _ => None,
                };
                Some(match file {
                    Some(file) if id == "chromium" => format!(
                        "{} · [{}]({RELEASE}/{file})",
                        self.0.t("автоподготовка", "guided setup"),
                        self.0.t("ZIP вручную", "manual ZIP")
                    ),
                    Some(file) => format!("[ZIP]({RELEASE}/{file})"),
                    None => self.state_hint(status, id).unwrap_or_default().into(),
                })
            })
            .expect("Community offers all applications");
        if !web {
            menu.push_str("\n\n");
            menu.push_str(&self.panel("setup", origin));
        }
        menu
    }

    fn environment(&self, status: &Value) -> String {
        if status["available"] != true {
            return match status["issue"].as_str() {
                Some("busy") => self.0.t("kpn занят. Повторите `кпн проверь Коннект` через несколько секунд.", "kpn is busy. Retry `kpn check connect` in a few seconds.").into(),
                Some("version") => self.0.t("Версия kpn отличается от версии в панели. Проверьте `kpn --version`.", "kpn does not match the panel version. Check `kpn --version`.").into(),
                _ => self.0.t("Не удалось запустить kpn. Проверьте `node --version` (нужен 22.13+) и `kpn status` в терминале.", "Could not run kpn. Check `node --version` (22.13+ required) and `kpn status` in a terminal.").into()
            };
        }
        let profile = if status["configured"] != true {
            self.0.t("Профиль ещё не настроен.", "No profile yet.")
        } else if status["matched"] != true {
            self.0.t("Профиль связан с другой службой. Уточните адрес через `kpn status`. Повторная настройка изменит общий профиль.", "The profile uses another service. Inspect it with `kpn status`. Running setup again changes the shared profile.")
        } else {
            self.0.t(
                "Профиль настроен для этой службы.",
                "Profile configured for this service.",
            )
        };
        let verb = self.0.t("Проверил kpn", "Checked kpn");
        format!("{verb} {VERSION}. {profile}")
    }

    fn state_hint(&self, status: Option<&Value>, id: &str) -> Option<&'static str> {
        let state = status?;
        match state["installations"][id].as_str() {
            Some("configured") => Some(self.0.t("настроено", "configured")),
            Some("modified") => Some(self.0.t("настройки изменены", "settings modified")),
            Some("missing") => Some(self.0.t("нет файлов", "files missing")),
            Some("error") => Some(self.0.t("ошибка проверки", "check failed")),
            _ if state["detected"].as_array()?.iter().any(|v| v == id) => {
                Some(self.0.t("найдено", "detected"))
            }
            _ => None,
        }
    }

    fn after_install(&self, id: &str, name: &str) -> String {
        let mut steps = vec![if self.0.english {
            format!("Restart {name}.")
        } else {
            format!("Перезапустите {name}.")
        }];
        if id == "codex" {
            steps.push(
                self.0
                    .t(
                        "В `/hooks` подтвердите доверие к обработчикам Kaponir.",
                        "Approve the Kaponir hooks in `/hooks`.",
                    )
                    .into(),
            );
        }
        if matches!(id, "codex" | "antigravity") {
            steps.push(self.0.t("В терминале отправка чувствительного текста останавливается. Для автозамены откройте чат Kaponir в Zed с адаптером ACP.", "Terminal prompts requiring masking are stopped. For automatic masking, open a Kaponir chat in Zed with the ACP adapter.").into());
        } else {
            steps.push(
                self.0
                    .t(
                        "Проверьте защиту в новом чате на тестовом адресе qa@example.org.",
                        "Test protection in a new chat with the sample address qa@example.org.",
                    )
                    .into(),
            );
        }
        steps.join(" ")
    }

    fn render(&self, status: Option<&Value>, origin: Option<&str>) -> String {
        let Target::App(id, name) = self.0.target else {
            return self.menu(status, origin);
        };
        let panel = self.panel(id, origin);
        let mut help = vec![
            self.0.t(LOCAL_RU, LOCAL_EN).trim_end().to_owned(),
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
                        help.push(self.0.t("Повторная установка не нужна. Проверьте связь и маскирование через `kpn check`.", "Already configured. Run `kpn check` to test connectivity and masking.").into());
                        let mode = match state["modes"][id].as_str() {
                            Some("editor") => Some(self.0.t("Для автозамены откройте новый чат Kaponir в Zed.", "For automatic masking, start a new Kaponir chat in Zed.")),
                            Some("guard") => Some(self.0.t("В терминале отправка чувствительного текста останавливается. Для автозамены нужен Zed с адаптером ACP.", "Terminal prompts requiring masking are stopped. Automatic masking needs Zed and the ACP adapter.")),
                            Some("denied") => Some(self.0.t("Подключение ограничено политикой.", "This connection is restricted by policy.")),
                            _ => None,
                        };
                        if let Some(text) = mode {
                            help.push(text.into());
                        }
                        if id == "codex" {
                            help.push(
                                self.0
                                    .t(
                                        "Проверьте доверие к обработчикам в `/hooks`.",
                                        "Check hook trust in `/hooks`.",
                                    )
                                    .into(),
                            );
                        }
                    }
                    Some(_) => help.push(format!(
                        "{}\n\n`kpn repair {id} --dry-run`",
                        self.0.t(
                            "Проверьте план восстановления перед изменениями.",
                            "Review the repair plan before changing anything."
                        )
                    )),
                    None => {
                        let action = self.0.t("Нажмите «Установить» в карточке приложения. Если удобнее терминал, сначала проверьте список изменений.", "Click Install in the app card. If you prefer a terminal, review the plan first.");
                        help.push(format!("{action}\n\n```sh\nkpn install {id} --dry-run\nkpn install {id}\nkpn check\n```"));
                        help.push(self.after_install(id, name));
                    }
                }
                help.push(panel);
                return help.join("\n\n");
            }
            if self.state_hint(status, id).is_none() {
                help.push(self.0.t("kpn не нашёл приложение в этой учётной записи. Проверьте, где оно установлено, затем повторите `кпн проверь Коннект`.", "kpn did not find this app under the current account. Check where it is installed, then run `kpn check connect`.").into());
                help.push(panel);
                return help.join("\n\n");
            }
        }
        if status.is_none() {
            let archive = env!("KAPONIR_CONNECT_CLI_NAME");
            let check = self.0.t(
                "В терминале проверьте `node --version` (нужен 22.13+) и `kpn status`.",
                "Check `node --version` (22.13+ required) and `kpn status` in your terminal.",
            );
            let download = self
                .0
                .t("Если kpn ещё нет, скачайте", "If kpn is missing, download");
            help.push(format!("{check}\n\n{download} [Connect {VERSION}]({RELEASE}/{archive}).\n\n`npm install -g ./{archive}`"));
            help.push(format!(
                "{} `kpn install {id}`.",
                self.0.t(
                    "Для уже настроенного профиля этой службы используйте",
                    "For an existing profile on this service use"
                )
            ));
        }
        let first = self.0.t("При первом подключении сверьте адрес службы и введите API-ключ только в скрытом поле терминала.", "On first setup verify the service address and enter the API key only in the hidden terminal prompt.");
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
        let english = self.0.english;
        let mut help = self.0.t(LOCAL_RU, LOCAL_EN).to_owned();
        if selected == "chromium" {
            let archive = env!("KAPONIR_CONNECT_CHROMIUM_NAME");
            let panel = self.panel(selected, origin);
            let setup = self.0.chrome_setup();
            let connect = self.0.t(
                "Нажмите значок Connect → «Напрямую». Сверьте адрес, введите ключ только в расширении и разрешите нужные сайты. После перезапуска ключ нужно ввести снова. Проверьте маскирование на qa@example.org в поле Kaponir.",
                "Click Connect → Direct. Verify the address, enter your key only in the extension and allow the sites you need. Re-enter the key after restarting. Test masking with qa@example.org in the Kaponir field.",
            );
            let manual = self.0.t("Скачать ZIP вручную", "Manual ZIP download");
            return format!(
                "{help}{panel}\n\n{setup}\n\n{connect}\n\n[{manual}]({RELEASE}/{archive})"
            );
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
        Some(match step.0.target {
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
    fn chrome_preparation_uses_only_a_trusted_origin_and_keeps_the_manual_route() {
        let step = parse(
            &serde_json::json!({"model":"m"}),
            "кпн установи Коннект в Chrome",
        )
        .unwrap();
        let text = step.browser("chromium", Some("http://127.0.0.1:8787"));
        assert!(text.contains("](http://127.0.0.1:8787/ui/#kaponir-connect/chromium)"));
        assert!(text.find("Подготовить для Chrome").unwrap() < text.find("Скачать ZIP").unwrap());
        assert!(text.contains("chrome://extensions") && !text.contains("firefox"));
        let remote = instructions("kpn install connect in Google Chrome").unwrap();
        assert!(remote.contains("Prepare for Chrome") && !remote.contains("127.0.0.1"));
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
                parse(&body, input).unwrap().0.target,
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
                {"type":"text","text":"diagnostic-only\n1. Codex\n2. Claude Code"}
            ]},
            {"role":"user","content":"2"}
        ]});
        assert!(matches!(
            parse(&body, "2").unwrap().0.target,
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
