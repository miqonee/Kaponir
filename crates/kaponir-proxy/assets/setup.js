const SetupWizard = (() => {
  const wizard = { step: 0, plan: null, busy: false, complete: false };
  try { wizard.complete = localStorage.getItem("kaponir-setup-complete") === "true"; } catch {}

  async function openWizard() {
    renderWizard();
    const example = $("#wizard-example");
    const pending = h("p", {}, tr("Проверяем пример…"));
    example.replaceChildren(pending);
    try {
      const { source, masked, restored } = await api("/api/v1/ui/setup/example");
      if (!pending.isConnected) return;
      example.replaceChildren(
        h("p", {}, tr("Исходный текст")),
        h("code", {id:"wizard-source"}, source),
        h("p", {}, tr("Что увидит модель")),
        h("code", {id:"wizard-masked"}, masked),
        masked === source ? h("p", {class:"err"}, tr("Текущие правила оставили пример без изменений.")) :
          h("details", {}, h("summary", {}, tr("Показать восстановленный текст")),
            h("code", {id:"wizard-restored"}, restored),
            restored !== source ? h("p", {class:"err"}, tr("Исходная строка восстановлена не полностью.")) : null),
      );
    } catch {
      if (pending.isConnected) pending.textContent = tr("Не удалось проверить пример. Настройку можно продолжить.");
    }
  }

  function setupAnswers() {
    return {
      domains: $("#setup-domains").value.split(/[\s,;]+/).filter(Boolean),
      projects: $("#setup-projects").value.split(/\n/).map(x => x.trim()).filter(Boolean),
    };
  }

  function hasSetupRules() {
    return !!(wizard.plan?.domains.length || wizard.plan?.rules.length);
  }

  function wizardControls() {
    $("#wizard-body").inert = wizard.busy;
    $("#wizard-skip").disabled = $("#wizard-back").disabled = wizard.busy;
    $("#wizard-next").disabled = wizard.busy || (wizard.step === 2 && hasSetupRules() && !info.editable);
  }

  function clearWizardError() {
    $("#wizard-error").textContent = "";
    for (const el of document.querySelectorAll("#setup-form [aria-invalid]")) el.removeAttribute("aria-invalid");
  }

  function renderWizard(focus = false) {
    const {step, plan} = wizard;
    clearWizardError();
    $("#wizard-progress").replaceChildren(
      ...["Как использовать", "Свои правила", "Проверка"].map((label, i) =>
        h("li", {class:"wizard-step" + (i <= step ? " active" : ""), "aria-current":i === step ? "step" : null},
          "0" + (i + 1) + " · " + tr(label))),
    );
    const heading = $("#wizard-heading");
    heading.textContent = tr(["Как вы будете использовать Kaponir?", "Что важно скрывать у вас?", "Проверьте настройки"][step]);
    $("#wizard-mode").hidden = step !== 0;
    $("#wizard-rules").hidden = step !== 1;
    $("#wizard-review").hidden = step !== 2;
    const preview = $("#wizard-review .wizard-preview");
    preview.replaceChildren();
    $("#wizard-back").hidden = step === 0;
    let next = "Продолжить";
    if (step === 2) {
      const manual = $("#setup-manual").checked;
      const changes = hasSetupRules();
      $("#wizard-summary").textContent = tr(changes
        ? "Добавим только личные MASK-правила. Существующие настройки сохранятся, внешние модели не подключаются."
        : "Базовая защита уже работает. Правила останутся без изменений.");
      if (plan.domains.length) preview.append(h("strong", {}, tr("Домены: {{0}}", [plan.domains.length])),
        h("p", {}, plan.domains.join(", ")));
      if (plan.rules.length) preview.append(h("strong", {}, tr("Проекты: {{0}}", [plan.rules.length])),
        h("p", {}, plan.rules.map(rule => rule.value).join(", ")));
      if (!changes) preview.append(h("strong", {}, tr("Новых правил нет")));
      $("#wizard-destination").textContent = tr(manual
        ? "В лаборатории вы сможете проверить свой текст перед отправкой в чат."
        : "В разделе поставщиков вы сможете подключить API и скопировать адрес прокси.");
      if (changes && !info.editable) $("#wizard-error").textContent = tr("Этот сервер не управляет правилами (запущен без каталога правил).");
      next = changes ? "Применить настройки" : manual ? "Открыть лабораторию" : "Перейти к поставщикам";
    }
    $("#wizard-next").textContent = tr(next);
    wizardControls();
    if (focus) heading.focus();
  }

  function resetWizard() {
    wizard.step = 0;
    wizard.plan = null;
    $("#setup-form").reset();
    renderWizard();
  }

  $("#setup-form").addEventListener("input", clearWizardError);
  $("#wizard-back").addEventListener("click", () => {
    wizard.plan = null;
    wizard.step = Math.max(0, wizard.step - 1);
    renderWizard(true);
  });
  $("#wizard-skip").addEventListener("click", () => {
    resetWizard();
    showTab("overview");
  });
  $("#setup-form").addEventListener("submit", async event => {
    event.preventDefault();
    if (wizard.busy) return;
    if (wizard.step === 0) {
      wizard.step = 1;
      renderWizard(true);
      return;
    }
    clearWizardError();
    wizard.busy = true;
    wizardControls();
    try {
      if (wizard.step === 1) {
        const answers = setupAnswers();
        wizard.plan = answers.domains.length || answers.projects.length
          ? (await api("/api/v1/ui/setup", {method:"POST", body:answers})).plan
          : {domains:[], rules:[]};
        wizard.step = 2;
      } else {
        const destination = $("#setup-manual").checked ? "mask" : "connect";
        const changes = hasSetupRules();
        if (changes) {
          const { domains, rules } = wizard.plan;
          await api("/api/v1/ui/setup", {method:"POST", body:{domains, projects:rules.map(rule => rule.value), apply:true}});
          toast(tr("Настройки применены"));
          await loadInfo().catch(fail);
        }
        wizard.complete = true;
        try { localStorage.setItem("kaponir-setup-complete", "true"); } catch {}
        resetWizard();
        if (!$("#tab-setup").hidden) showTab(destination);
        return;
      }
    } catch (error) {
      const field = {"setup.invalid_domain":"#setup-domains", "setup.invalid_project":"#setup-projects"}[error.messageKey];
      const target = field && wizard.step === 1 ? $(field) : $("#wizard-error");
      $("#wizard-error").textContent = error.message;
      if (target !== $("#wizard-error")) target.setAttribute("aria-invalid", "true");
      $("#wizard-body").inert = false;
      target.focus();
      return;
    } finally {
      wizard.busy = false;
      wizardControls();
    }
    renderWizard(true);
  });

  return Object.freeze({
    get complete() { return wizard.complete; },
    openWizard,
  });
})();
