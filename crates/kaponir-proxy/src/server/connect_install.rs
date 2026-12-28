//! Local Chat Completions help. Never build download URLs from the request,
//! forward the command to a model or execute commands on behalf of the user.

const VERSION: &str = env!("KAPONIR_CONNECT_VERSION");
const RELEASE: &str = concat!(
    "https://github.com/miqonee/Kaponir/releases/download/connect-v",
    env!("KAPONIR_CONNECT_VERSION")
);

fn panel(app: Option<&str>, english: bool) -> String {
    let path = app.map(|id| format!("/{id}")).unwrap_or_default();
    if english {
        return format!(
            "You can also download the files in Community → Kaponir Connect (`/ui/#kaponir-connect{path}`)."
        );
    }
    format!(
        "Файлы также доступны в панели Community → «Kaponir Connect» (`/ui/#kaponir-connect{path}`)."
    )
}

pub(super) fn instructions(input: &str) -> Option<String> {
    if input.len() > 100 || input.contains(['\r', '\n']) {
        return None;
    }
    let text = input.trim().to_lowercase();
    let english = text.starts_with("kpn install ");
    let target = text
        .strip_prefix("кпн установи ")
        .or_else(|| text.strip_prefix("kpn install "))?;
    let target = target
        .strip_prefix("коннект в ")
        .or_else(|| target.strip_prefix("connect в "))
        .or_else(|| target.strip_prefix("в "))
        .unwrap_or(target);
    let id = match target {
        "коннект" | "connect" => return Some(browser(None, english)),
        "chrome" | "chromium" | "хром" => return Some(browser(Some("chromium"), english)),
        "firefox" => return Some(browser(Some("firefox"), english)),
        "claude" | "claude code" | "cc" => "claude",
        "codex" | "codex cli" => "codex",
        "copilot" | "copilot cli" => "copilot",
        "antigravity" | "antigravity cli" | "agy" => "antigravity",
        "opencode" => "opencode",
        "dsh" | "deepseek harness" => "dsh",
        _ => return None,
    };
    let panel = panel(Some(id), english);
    let archive = env!("KAPONIR_CONNECT_CLI_NAME");
    let (intro, steps) = if english {
        (
            format!(
                "Already using kpn with this service? Run `kpn install {id}`, then `kpn check`.\n\n\
             For a new setup [download Connect {VERSION}]({RELEASE}/{archive}). \
             Install Node.js 22.13 or later and run these commands from your downloads folder."
            ),
            "In the wizard, verify the Kaponir address that will receive the original text. \
            Enter your key in the hidden prompt only. Review changes and restart the app.",
        )
    } else {
        (
            format!(
                "Если kpn уже подключён к этой службе, выполните `kpn install {id}`, затем `kpn check`.\n\n\
             Для первого подключения [скачайте Connect {VERSION}]({RELEASE}/{archive}). \
             Понадобится Node.js 22.13 или новее. Выполните команды в папке загрузок."
            ),
            "В мастере сверьте адрес Kaponir, куда поступит исходный текст. \
            Введите API-ключ только в скрытом поле терминала. Проверьте изменения и перезапустите приложение.",
        )
    };
    Some(format!(
        "{intro}\n\n```sh\nnpm install -g ./{archive}\nkpn setup --client {id}\nkpn check\n```\n\n{steps}\n\n{panel}"
    ))
}

fn browser(selected: Option<&str>, english: bool) -> String {
    let mut help = String::new();
    if selected.is_none_or(|id| id == "chromium") {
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
    if selected.is_none_or(|id| id == "firefox") {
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
    help.push_str(&panel(selected, english));
    help
}

#[cfg(test)]
mod tests {
    use super::*;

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
