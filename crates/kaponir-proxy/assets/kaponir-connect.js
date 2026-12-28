"use strict";

(() => {
  const apps = {
    chromium: "Chrome / Chromium", firefox: "Firefox",
    codex: "Codex", claude: "Claude Code", opencode: "OpenCode",
    copilot: "Copilot CLI", antigravity: "Antigravity", dsh: "DeepSeek Harness"
  };
  const ids = Object.keys(apps);
  const browser = id => id === "chromium" || id === "firefox";
  const editor = id => id === "codex" || id === "antigravity";
  const example = "qa@example.org";
  const panel = $("#tab-kaponir-connect");
  const dialog = $("#connect-dialog");
  const picker = $("#connect-example");
  const guide = $("#connect-guide");
  let chromeTask, chromeReady = false;
  let selected;
  let packages, loadingPackages, local, snapshot, busy, problem, lastInstall;
  const isLocal = ["localhost", "127.0.0.1", "[::1]"].includes(location.hostname);

  // Only include an address in a shell command if it is valid for Connect and
  // contains no shell syntax. Never copy credentials, URL parameters or hashes.
  function serverAddress() {
    const url = new URL("../", location.href);
    if (url.protocol !== "https:" && !isLocal) return null;
    if (!/^(?:[a-zA-Z0-9.-]+|\[::1\])(:[0-9]+)?$/.test(url.host) ||
        !/^\/(?:[a-zA-Z0-9_-]+\/)*$/.test(url.pathname)) return null;
    return url.origin + url.pathname.slice(0, -1);
  }
  const server = serverAddress();
  const button = (text, onclick, attrs = {}, glyph) =>
    h("button", {type:"button", onclick, ...attrs}, glyph && icon(glyph), text);
  const display = (target, ...nodes) => target.replaceChildren(...nodes.filter(node => node instanceof Node));
  const note = text => h("p", {class:"connect-note"}, text);
  const warning = text => h("p", {class:"connect-warning", role:"status"}, text);
  const details = (label, ...children) => h("details", {}, h("summary", {}, label), ...children);

  function snippet(value, id) {
    const label = tr("Скопировать");
    const action = button(null, async () => {
      const ok = await copy(value);
      action.replaceChildren(icon(ok ? "check" : "error"));
      action.setAttribute("aria-label", ok ? tr("Скопировано") :
        tr("Не удалось скопировать. Выделите текст вручную."));
      setTimeout(() => {
        action.replaceChildren(icon("copy"));
        action.setAttribute("aria-label", label);
      }, 2000);
    }, {class:"icon-button small", title:label, "aria-label":label}, "copy");
    return h("div", {class:"connect-snippet"}, h("code", {id}, value), action);
  }

  function choose(id) {
    const fromMenu = !selected || dialog.open;
    if (dialog.open) dialog.close();
    showTab("kaponir-connect/" + id);
    if (fromMenu) {
      window.scrollTo(0, 0);
      $("#connect-title").focus({preventScroll:true});
    }
  }

  function renderChooser() {
    const menu = $("#connect-apps");
    const focus = menu.contains(document.activeElement);
    menu.replaceChildren();
    picker.replaceChildren();
    for (const web of [true, false]) {
      const label = web ? tr("Браузеры") : tr("Приложения и агенты");
      const group = h("optgroup", {label});
      menu.append(h("h3", {}, label));
      for (const id of ids.filter(key => browser(key) === web)) {
        const active = selected === id;
        const row = button(apps[id], () => choose(id),
          {dataset:{client:id}, "aria-pressed":String(active)}, web ? "browser" : "terminal");
        if (active) row.append(icon("check"));
        menu.append(row);
        group.append(h("option", {value:id, selected:active}, apps[id]));
      }
      picker.append(group);
    }
    if (focus) menu.querySelector('[aria-pressed="true"]').focus({preventScroll:true});
  }
  picker.addEventListener("change", () => choose(picker.value));

  function step(label, ...children) {
    return h("li", {}, h("div", {}, h("h3", {}, label), ...children));
  }

  function serverHint() {
    return server ? snippet(server, "connect-server") :
      warning(tr("Укажите HTTPS-адрес службы. HTTP доступен только на этом компьютере через localhost."));
  }

  function browserSteps(id) {
    const firefox = id === "firefox";
    const steps = [
      step(firefox ? tr("Добавьте расширение в {{0}}", [apps[id]]) : tr("Установка вручную из ZIP"),
        note(firefox ?
          tr("Скопируйте адрес ниже в новую вкладку. Нажмите «Загрузить временное дополнение» и выберите скачанный ZIP. Повторите после перезапуска Firefox.") :
          tr("Распакуйте ZIP в постоянную папку. Откройте адрес ниже, включите режим разработчика и нажмите «Загрузить распакованное расширение». Выберите папку с manifest.json.")),
        snippet(firefox ? "about:debugging#/runtime/this-firefox" : "chrome://extensions", "connect-browser-url")),
      step(tr("Подключите расширение к Kaponir"),
        note(tr("Нажмите значок Connect и выберите «Напрямую». Укажите адрес службы, которой доверяете исходный текст.")),
        serverHint(),
        note(tr("Введите API-ключ, выберите сайты и нажмите «Проверить и подключить». Подтвердите доступ. После перезапуска браузера введите ключ заново."))),
      step(tr("Проверьте в чате"),
        note(tr("Обновите вкладку чата и отправьте qa@example.org из поля Kaponir. В чате должна появиться маска. Обычное поле сайта расширение не защищает.")))
    ];
    return !firefox && chromeReady ? steps.slice(1) : steps;
  }

  function restart(id) {
    const tips = [tr("Перезапустите {{0}}.", [apps[id]])];
    if (id === "codex") tips.push(tr("В /hooks подтвердите доверие к обработчикам Kaponir."));
    if (editor(id)) tips.push(tr("Для отправки с заменами откройте чат Kaponir в Zed с адаптером ACP. В терминале запрос с заменами останавливается."));
    else tips.push(tr("Проверьте защиту на тестовом адресе qa@example.org в новом чате."));
    return tips.join(" ");
  }

  function installationNote(id) {
    const text = tr("Connect добавит настройки в {{0}} для текущего пользователя.", [apps[id]]);
    if (editor(id)) return text + " " + tr("При наличии Zed и адаптера ACP изменятся и настройки Zed.");
    if (id === "dsh") return text + " " + tr("Изменения затронут профили DeepSeek Harness.");
    return text;
  }

  function cliSteps(id, file, status) {
    const known = current();
    const matched = known?.matched;
    if (known?.configured && !matched) {
      return [step(tr("Уточните адрес профиля"),
        note(tr("Команда покажет текущий адрес. Повторный запуск kpn setup изменит профиль для всех приложений.")),
        snippet("kpn status"))];
    }
    const setup = matched ? "kpn install " + id :
      "kpn setup --client " + id + (server ? " --server " + server : "");
    const steps = [];
    if (!known) {
      steps.push(step(tr("Установите kpn"),
        note(tr("Нужен Node.js 22.13 или новее. Откройте терминал в папке загрузок. Если kpn уже установлен, пропустите этот шаг.")),
        file && snippet("npm install -g ./" + file.filename, "connect-npm")));
    }
    if (status === "configured") {
      steps.push(step(tr("Настройки {{0}} найдены", [apps[id]]), note(restart(id))));
    } else if (status) {
      steps.push(step(tr("Проверьте настройки {{0}}", [apps[id]]),
        note(tr("Сначала проверьте список изменений в терминале. Сохраните собственные правки перед восстановлением.")),
        snippet("kpn repair " + id + " --dry-run", "connect-setup")));
    } else {
      steps.push(step(tr("Подключите {{0}}", [apps[id]]),
        !matched && !server && serverHint(),
        note(matched ? installationNote(id) :
          tr("При первом подключении сверьте адрес Kaponir в мастере. Служба получит исходный текст. Введите API-ключ в скрытом поле терминала и подтвердите изменения.")),
        !known && details(tr("Уже подключали kpn к этой службе?"),
          note(tr("Добавьте приложение этой командой. Повторный kpn setup заменит общий профиль.")),
          snippet("kpn install " + id)),
        snippet(setup, "connect-setup")));
    }
    steps.push(step(tr("Проверьте подключение"),
      note(status ? tr("Команда проверит связь и маскирование на тестовом адресе.") : restart(id)),
      snippet("kpn check")));
    return steps;
  }

  function current() {
    return local?.available ? local : snapshot;
  }

  function canInstall(id) {
    return !browser(id) && local?.available && local.matched &&
      local.detected.includes(id) && !Object.hasOwn(local.installations, id);
  }

  function stateText(id, status) {
    if (status === "configured") return browser(id) ?
      tr("Файлы подготовлены") : tr("Настроено");
    if (status === "modified") return tr("Настройки изменены");
    if (status === "missing") return tr("Файлы отсутствуют");
    if (status === "error") return tr("Ошибка проверки");
    return tr("Обнаружено приложение");
  }

  function installButton(id, main) {
    return button(tr("Установить в {{0}}", [apps[id]]),
      () => run("install", id),
      {id:main ? "connect-install" : null, class:main ? "primary" : "secondary small", disabled:!!busy}, "download");
  }

  function addressWarning() {
    if (current()?.configured && !current().matched) {
      return warning(tr("Профиль kpn связан с другим адресом. Откройте панель по адресу профиля или проверьте его перед повторной настройкой."));
    }
  }

  // Keep the command and its focus independent of package downloads and local status.
  function renderAgent(id) {
    chromeTask?.close();
    chromeTask = undefined;
    chromeReady = false;
    const chrome = id === "chromium";
    const name = id === "chromium" ? "Chrome" : apps[id];
    const prompt = id ? tr("кпн установи Коннект в {{0}}", [name]) : tr("кпн установи Коннект");
    const action = button(tr("Скопировать команду"), async () => {
      const ok = await copy(prompt).catch(() => false);
      toast(ok ? tr("Скопировано. Вставьте команду в чат с агентом.") :
        tr("Не удалось скопировать. Выделите текст вручную."), !ok);
    }, {class:chrome ? "secondary" : "primary"}, "copy");
    display($("#connect-agent"),
      h("h2", {id:"connect-agent-title"}, icon("chat"), tr("Установка через агента")),
      chrome && h("div", {id:"connect-chrome"}),
      !chrome && h("p", {}, tr("Отправьте команду отдельным сообщением в чат, подключённый к Kaponir."),
        " ", id ? tr("Мастер покажет шаги для {{0}}.", [name]) : tr("Мастер спросит, куда установить Connect.")),
      chrome && note(tr("Команда для чата через Kaponir")),
      h("div", {class:"connect-command"},
        h("code", {id:id ? "connect-prompt" : "connect-wizard-prompt"}, prompt), action),
      note(tr("Подтвердите установку на своём устройстве. Не отправляйте в чат ключи и коды.")));
    if (chrome) loadChrome();
  }

  async function loadChrome() {
    const host = $("#connect-chrome");
    if (!host || !packages?.chromium || host.dataset.state) return;
    host.dataset.state = "loading";
    const message = h("p", {role:"status"});
    const start = button(tr("Подготовить для Chrome"), () => chromeTask.start(),
      {class:"primary", disabled:true}, "download");
    display(host, message, start);
    try {
      const {chromeSetup} = await import("./connect-chrome.js");
      if (!host.isConnected || panel.hidden) return;
      chromeTask = chromeSetup({locale:I18N.language, version:packages.version,
        url:"connect/download/chromium", sha256:packages.chromium.sha256}, state => {
        host.dataset.state = state.state;
        message.textContent = state.message;
        start.disabled = state.busy;
        start.hidden = state.done || state.state === "unsupported";
        if (state.done) {
          chromeReady = true;
          host.append(snippet("chrome://extensions", "connect-browser-url"));
          display($("#connect-agent"),
            h("h2", {id:"connect-agent-title"}, icon("check"), tr("Файлы подготовлены")), host);
          renderGuide();
        }
      });
    } catch {
      start.hidden = true;
      message.textContent = tr("Мастер недоступен. Скачайте ZIP ниже.");
    }
  }

  function localChatHelp() {
    return isLocal && details(tr("Как разрешить проверку компьютера из чата?"),
      note(tr("Для прямого локального подключения перезапустите службу с обязательным токеном и установленным kpn. Пример для Linux и macOS")),
      snippet('KAPONIR_LOCAL_CONNECT_CHAT=1 KAPONIR_LOCAL_CONNECT_CLI="$(command -v kpn)" kaponir serve --listen 127.0.0.1:8787'),
      note(tr("Локальные клиенты с токеном смогут запросить состояние kpn и увидеть найденные приложения в истории чата. Установка подтверждается в панели или терминале.")));
  }

  function renderSetup() {
    const profile = current();
    const found = id => !!profile && (profile.detected.includes(id) || !!profile.installations[id]);
    const choices = [...ids].sort((a, b) => Number(found(b)) - Number(found(a)));
    const info = busy ? tr("Подождите, kpn выполняет команду…") :
      local?.available ? tr("Локальная проверка") + " · kpn " + local.version :
      snapshot ? tr("Снимок из kpn") : null;
    display(guide,
      h("div", {class:"connect-head"}, h("h2", {id:"connect-title"}, tr("Выбрать приложение вручную")),
        info && h("span", {class:"connect-note", role:"status"}, info)),
      addressWarning(), problem && warning(problem),
      h("ul", {class:"connect-list connect-targets"}, choices.map(id => h("li", {},
        button([icon(browser(id) ? "browser" : "terminal"), h("strong", {}, apps[id]),
          h("span", {class:"connect-note"}, found(id) ? stateText(id, profile.installations[id]) :
            id === "chromium" ? tr("Мастер установки или ZIP") :
            browser(id) ? tr("Расширение из ZIP") : tr("Команды для терминала")), icon("chevron")],
          () => choose(id), {dataset:{client:id}})))),
      localChatHelp());
  }

  function renderGuide() {
    if (panel.classList.contains("connect-wizard")) return renderSetup();
    const id = selected;
    const web = browser(id);
    const key = web ? id : "cli";
    const file = packages?.[key];
    const profile = current();
    const status = profile?.matched && profile.installations[id];
    const target = web ? tr("Веб-чат") : tr("Модель");
    const start = web ? tr("Поле Kaponir") : editor(id) ? apps[id] + " · Zed" : apps[id];
    const chrome = id === "chromium";
    const download = h("a", {id:"connect-download", class:chrome ? "secondary" : "primary", href:"connect/download/" + key, download:true},
      icon("download"), chrome ? tr("Скачать ZIP вручную") : web ? tr("Скачать ZIP") : tr("Скачать kpn"));
    let action = download;
    if (!web && local?.available) {
      if (canInstall(id)) action = installButton(id, true);
      else if (status) action = button(tr("Проверить связь через kpn"), () => run("check"),
        {class:"primary", disabled:!!busy}, "activity");
      else action = button(tr("Обновить статус"), () => run("status"),
        {id:"connect-refresh", class:"secondary", disabled:!!busy}, "refresh");
    }
    const manual = h("ol", {class:"connect-steps"},
      web ? browserSteps(id) : cliSteps(id, file, status));
    const showManual = !web && (canInstall(id) || status);
    const feedback = h("span", {role:"status"});
    const test = button(tr("Проверить маскирование"), async () => {
      test.disabled = true;
      try {
        const res = await api("/api/v1/ui/mask", {method:"POST", body:{text:example, commit:false}});
        feedback.textContent = res.text && !res.text.includes(example) && res.replacements?.length ?
          tr("Служба заменила тестовый адрес на {{0}}. Приложение проверяется отдельно.", [res.text]) :
          tr("Адрес остался открытым. Проверьте правила маскирования.");
      } catch {
        feedback.textContent = tr("Служба не ответила. Проверьте подключение и ключ.");
      } finally { test.disabled = false; }
    }, {class:"text-button", id:"connect-test"}, "shield");

    display(guide,
      h("div", {class:"connect-head"},
        h("div", {}, h("h2", {id:"connect-title", tabindex:"-1"}, apps[id]),
          note(web ? tr("Расширение браузера · без kpn") :
            local?.available && !local.configured ? tr("kpn {{0}} уже установлен. Настройте профиль в терминале и обновите статус.", [local.version]) :
            tr("Установка через kpn · Node.js 22.13+"))),
        action),
      h("div", {class:"connect-route"}, h("span", {}, start), "→", h("strong", {}, icon("shield"), "Kaponir"), "→", h("span", {}, target)),
      !web && addressWarning(),
      (id === "opencode" || id === "dsh") && note(tr("Если все запросы уже идут через API Kaponir, достаточно адреса и ключа шлюза. Подключите адаптер для работы с другими поставщиками.")),
      !web && problem && warning(problem),
      busy === "install" && note(tr("Применяем настройки…")),
      canInstall(id) && note(installationNote(id) + " " + restart(id)),
      status && h("div", {class:"connect-result"},
        h("strong", {}, stateText(id, status)), " · ",
        snapshot && !local?.available ? tr("Снимок из kpn") : tr("Локальная проверка")),
      !web && local?.matched && local.probe === "ok" && note(tr("kpn подтвердил связь и маскирование.")),
      showManual ? details(tr("Команды для терминала"), manual) : manual,
      showManual && status === "configured" && note(restart(id)),
      showManual && status && status !== "configured" && note(tr("Проверьте изменения перед восстановлением через терминал.")),
      h("div", {class:"connect-help"},
        details(tr("Где взять API-ключ?"),
          note(tr("Используйте токен входа в панель. Если ключа ещё нет, задайте KAPONIR_API_TOKEN в окружении службы или serve.api_token в config.toml и перезапустите Kaponir. Не отправляйте ключ в чат."))),
        localChatHelp(),
        file && details("Connect " + packages.version + " · SHA-256",
          note(file.filename), snippet(file.sha256),
          action !== download && download,
          h("a", {href:"connect/download/checksums", download:true}, tr("Скачать контрольные суммы"))),
        !packages && !loadingPackages && button(tr("Загрузить данные пакета повторно"), loadPackages)),
      h("div", {class:"connect-test"}, test, feedback));
  }

  function importForm() {
    const label = tr("Результат команды в JSON");
    const area = h("textarea", {rows:3, maxlength:65536, spellcheck:"false", autocomplete:"off", "aria-label":label, placeholder:label});
    const message = h("span", {role:"alert"});
    const submit = button(tr("Показать подключения"), () => {
      try {
        const input = JSON.parse(area.value);
        if (!input?.installations || Array.isArray(input.installations) || typeof input.installations !== "object" ||
            (typeof input.configured !== "boolean" && input.probe !== "ok")) throw Error();
        const configured = input.configured ?? true;
        if (configured && typeof input.server !== "string") throw Error();
        const installations = {};
        for (const id of ids) {
          const value = input.installations[id];
          if (["configured", "missing", "modified", "error"].includes(value)) installations[id] = value;
        }
        // Never send, persist or render raw CLI output. A snapshot cannot grant
        // access to actions, even if it happens to contain "available":true.
        snapshot = {configured, matched:configured && input.server === server, installations,
          detected:ids.filter(id => Array.isArray(input.detected) && input.detected.includes(id)),
          probe:input.probe === "ok" ? "ok" : null};
        area.value = "";
        render();
      } catch {
        message.textContent = tr("Вставьте полный результат kpn status --json или kpn check --json.");
      }
    }, {class:"secondary", id:"connect-import"});
    return h("div", {class:"connect-import"},
      note(tr("Выполните команду на компьютере с kpn и вставьте результат ниже. Снимок останется в этой вкладке до перезагрузки.")),
      snippet("kpn status --json"), area, message, submit);
  }

  function renderDialog() {
    const profile = current();
    const live = local?.available;
    const rows = profile ? ids.filter(id => profile.installations[id] || profile.detected.includes(id)) : [];
    display(dialog,
      h("div", {class:"connect-head"}, h("h2", {id:"connect-dialog-title"}, tr("Мои подключения")),
        button(null, () => dialog.close(), {class:"small icon-button", "aria-label":tr("Закрыть")}, "close")),
      problem && warning(problem),
      profile && h("div", {class:"connect-head"}, h("strong", {}, live ?
        tr("На этом компьютере") : tr("Снимок из kpn")),
        live ? button(tr("Обновить"), () => run("status"), {class:"small", disabled:!!busy}, "refresh") :
          button(tr("Убрать снимок"), () => { snapshot = null; render(); }, {class:"small"})),
      addressWarning(),
      profile && !profile.configured && note(tr("Сначала подключите kpn к службе через мастер настройки.")),
      profile && profile.matched && !rows.length && note(tr("В этом профиле нет доступных подключений.")),
      rows.length > 0 && h("ul", {class:"connect-list"}, rows.map(id => {
        const status = profile.installations[id];
        return h("li", {},
          h("div", {class:"connect-head"},
            h("div", {}, h("strong", {}, apps[id]), note(stateText(id, status))),
            canInstall(id) ? installButton(id, false) : button(tr("Открыть"), () => choose(id), {class:"small"})),
          canInstall(id) && note(installationNote(id)),
          id === lastInstall && status === "configured" && note(restart(id)));
      })),
      profile?.probe === "ok" && profile.matched &&
        h("div", {class:"connect-result", role:"status"}, tr("kpn подтвердил связь и маскирование.")),
      live && profile.matched && button(tr("Проверить связь через kpn"), () => run("check"),
        {id:"connect-check", disabled:!!busy, class:"secondary"}, "activity"),
      busy && note(tr("Подождите, kpn выполняет команду…")),
      !live && !busy && !snapshot && note(tr("Автоматическое определение приложений выключено. Можно посмотреть подключения с компьютера, где установлен kpn.")),
      !live && !busy && (snapshot ? details(tr("Обновить снимок"), importForm()) : importForm()),
      note(tr("Настройки показывают, куда добавлен Connect. Работу защиты проверьте в самом приложении.")),
      details(tr("Как проверить расширение из ZIP?"),
        note(tr("Откройте в браузере один из адресов ниже. Найдите Kaponir Connect, убедитесь, что он включён, и проверьте адрес службы по значку расширения.")),
        snippet("chrome://extensions"), snippet("about:addons")),
      !live && details(tr("Как включить установку в один клик?"),
        note(tr("Установите kpn из этой панели и настройте профиль для локальной службы. На Linux или macOS перезапустите её под тем же пользователем с обязательным токеном панели. Пример для порта 8787")),
        snippet('KAPONIR_LOCAL_CONNECT_CLI="$(command -v kpn)" kaponir serve --listen 127.0.0.1:8787'),
        note(tr("Откройте http://127.0.0.1:8787/ui/ напрямую. Панель сможет читать состояние kpn и по вашей команде добавлять настройки в найденные приложения."))));
  }

  function render() {
    if (panel.hidden) return;
    const count = $("#connect-count");
    const profile = current();
    count.hidden = !profile;
    count.textContent = profile ? String(Object.keys(profile.installations).length) : "";
    renderGuide();
    if (dialog.open) renderDialog();
  }

  async function run(action, client) {
    if (busy) return;
    busy = action;
    problem = null;
    render();
    try {
      local = await api("/api/v1/ui/connect/local", {method:"POST", body:{action, client}, timeoutMs:75000});
      if (local.available) snapshot = null;
      if (action === "install") lastInstall = client;
    } catch (e) {
      if (local?.available && action !== "status") {
        local = {...local, probe:null, detected:[]};
      } else {
        local = null;
      }
      const errors = {
        connect_cli_version: tr("Версия kpn отличается. Установите пакет из этой панели."),
        connect_cli_busy: tr("kpn занят. Обновите список через несколько секунд."),
        connect_install_unavailable: tr("Установка не подтверждена. Проверьте настройки через kpn status."),
        connect_check_failed: tr("Проверка не прошла. Выполните kpn check в терминале.")
      };
      problem = errors[e.messageKey] || tr("Не удалось получить ответ от kpn. Проверьте kpn status в терминале.");
    } finally {
      busy = null;
      render();
    }
  }

  async function loadPackages() {
    if (loadingPackages) return;
    loadingPackages = true;
    try {
      const result = await fetch("connect/packages.json", {credentials:"omit"});
      if (!result.ok) return;
      const info = await result.json();
      if (/^\d+\.\d+\.\d+$/.test(info.version) && info.cli?.filename === "kaponir-connect-" + info.version + ".tgz") packages = info;
    } catch { /* The download routes remain available independently. */ }
    finally {
      loadingPackages = false;
      if (!panel.hidden && selected) {
        if (selected === "chromium") loadChrome();
        renderGuide();
      }
    }
  }

  $("#connect-connections").addEventListener("click", () => {
    renderDialog();
    dialog.showModal();
    if (isLocal && local?.available !== false && !busy) run("status");
  });
  dialog.addEventListener("close", () => dialog.replaceChildren());
  new MutationObserver(() => {
    if (panel.hidden) chromeTask?.close();
  }).observe(panel, {attributes:true, attributeFilter:["hidden"]});
  TABS["kaponir-connect"] = () => {
    const id = location.hash.split("/")[1];
    selected = Object.hasOwn(apps, id) ? id : null;
    panel.classList.toggle("connect-wizard", !selected);
    renderAgent(selected);
    if (selected) renderChooser();
    if (!packages) loadPackages();
    if (isLocal && local === undefined && !busy) run("status");
    else render();
  };
})();
