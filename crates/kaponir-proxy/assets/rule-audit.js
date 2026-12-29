const RuleAudit = (() => {
  let rulesView = sessionStorage.getItem("kaponir-rules-view") || (sessionStorage.getItem("kaponir-rules-section") === "public-packs" ? "packs" : "list");
  function showRulesView(view, refresh = true) {
    rulesView = view === "packs" || (view === "audit" && info.editable) ? view : "list";
    sessionStorage.setItem("kaponir-rules-view", rulesView);
    for (const button of $("#rules-view").querySelectorAll("[data-rules-view]")) {
      button.setAttribute("aria-pressed", String(button.dataset.rulesView === rulesView));
      button.disabled = button.dataset.rulesView === "audit" && !info.editable;
    }
    $("#rules-catalog").hidden = rulesView !== "list";
    $("#rules-packs").hidden = rulesView !== "packs";
    $("#rules-audit").hidden = rulesView !== "audit";
    if (!refresh || $("#tab-rules").hidden) return;
    if (rulesView !== "list") cancelPanelRead("/api/v1/ui/rules");
    if (rulesView !== "packs") cancelPanelRead("/api/v1/ui/rule-packs");
    if (rulesView !== "audit") cancelPanelRead("/api/v1/ui/rules/audit");
    if (rulesView === "list") return RuleCatalog.loadRules().catch(fail);
    if (rulesView === "packs") return RuleCatalog.loadPackCatalog();
    if (rulesView === "audit") {
      const list = $("#audit-list");
      const block = !list.childElementCount && skeleton();
      if (block) list.append(block);
      list.setAttribute("aria-busy","true");
      return loadAudit().catch(fail).finally(() => {
        if (block) block.remove();
        list.setAttribute("aria-busy","false");
      });
    }
  }
  const auditSelection = new Map();
  let auditBusy = false;
  function updateAuditSelection() {
    $("#audit-selection").hidden = !auditSelection.size;
    $("#audit-selected-count").textContent = tr("Выбрано: {{0}}", [
      auditSelection.size,
    ]);
    const selected = [...auditSelection.values()];
    $("#audit-disable").hidden = !selected.some(i => !i.rule.disabled);
    $("#audit-enable").hidden = !selected.some(i => i.rule.disabled);
    $("#audit-disable").disabled = $("#audit-enable").disabled = auditBusy;
  }
  async function changeAudit(items, disabled) {
    if (auditBusy) return;
    auditBusy = true;
    updateAuditSelection();
    try {
      const scopes = new Map();
      for (const item of items.filter(
        (i) => Boolean(i.rule.disabled) !== disabled,
      )) {
        if (!scopes.has(item.scope)) scopes.set(item.scope, []);
        scopes.get(item.scope).push(item);
      }
      for (const [scope, selected] of scopes)
        await api(
          scope === "memory"
            ? "/api/v1/ui/rules/audit/memory"
            : "/api/v1/ui/rules/audit",
          {
            method: "PUT",
            body:
              scope === "memory"
                ? {
                    ids: selected.map((i) => i.index),
                    revision: selected[0].revision,
                    disabled,
                  }
                : {
                    scope,
                    indices: selected.map((i) => i.index),
                    revision: selected[0].revision,
                    disabled,
                  },
          },
        );
      await afterRulesChanged();
      toast(tr(disabled ? "Выбранные записи отключены" : "Выбранные записи снова включены"));
    } catch (e) {
      fail(e);
      await loadAudit().catch(() => {});
    } finally {
      auditBusy = false;
      updateAuditSelection();
    }
  }
  let auditLoad = 0;
  async function loadAudit() {
    const request = ++auditLoad;
    const data = await panelRead("/api/v1/ui/rules/audit");
    if ($("#tab-rules").hidden || rulesView !== "audit") return;
    if (request !== auditLoad) return;
    const focusedRow = document.activeElement.closest("#audit-list tr");
    const focusedKey = focusedRow?.dataset.auditEntry;
    const focusedControl = document.activeElement.matches("input") ? "input" : document.activeElement.matches(".rule-edit") ? ".rule-edit" : ".audit-buttons button";
    const wasBulkAction = $("#audit-selection").contains(document.activeElement);
    auditSelection.clear();
    updateAuditSelection();
    const reasons = {
      disabled: "Ранее отключено",
      weak_value: "Общее слово или публичное обозначение",
      invalid_ip: "Не похоже на полный IP-адрес",
      short_domain: "Слишком короткое значение для домена",
      generated_rule: "Создано из найденного кандидата",
      type_format_conflict: "Тип правила противоречит формату значения",
      ambiguous_calendar_name: "Возможное имя из календарной даты",
      unconfirmed_path_project: "Часть пути была сохранена как проект",
      session_memory: "Значение из памяти сессии",
    };
    const selectAll = h("input", {
      type: "checkbox",
      "aria-label": tr("Выбрать все"),
      disabled: !info.editable,
      onchange: (e) => {
        for (const item of data.items) {
          const key = item.scope + ":" + item.index;
          if (e.target.checked) auditSelection.set(key, item);
          else auditSelection.delete(key);
        }
        for (const cb of $("#audit-list").querySelectorAll("tbody input"))
          cb.checked = e.target.checked;
        updateAuditSelection();
      },
    });
    const rows = data.items.map((item) => {
      const checkbox = h("input", {
        type: "checkbox",
        "aria-label": tr("Выбрать ") + RuleCatalog.rulePattern(item.rule)[1],
        disabled: !info.editable,
        onchange: (e) => {
          const key = item.scope + ":" + item.index;
          if (e.target.checked) auditSelection.set(key, item);
          else auditSelection.delete(key);
          selectAll.checked = auditSelection.size === data.items.length;
          selectAll.indeterminate = auditSelection.size > 0 && !selectAll.checked;
          updateAuditSelection();
        },
      });
      const value = RuleCatalog.rulePattern(item.rule)[1];
      const editableRule = item.scope !== "memory" && info.editable;
      return h(
        "tr",
        {dataset:{auditEntry:item.scope + ":" + item.index}, onclick:editableRule ? RuleCatalog.editRuleOnRowClick : null},
        h("td", {}, checkbox),
        h(
          "td",
          { class: "mono" },
          editableRule ? RuleCatalog.ruleEditButton(value, () => RuleCatalog.openRuleEditor(item.scope, {...item, fromAudit:true}), value) : value,
        ),
        h("td", {}, kindBadge(item.rule.kind)),
        h("td", {}, tr(reasons[item.detail_reason || item.reason] || item.reason)),
        h(
          "td",
          {},
          item.scope === "memory" ? tr("Память сессии") : scopeLabel(item.scope),
          h(
            "small",
            { class: "hint" },
            item.rule.note === "Память сессии · источник не сохранён"
              ? tr("Исходный запрос неизвестен")
              : item.rule.note || tr("Источник не сохранён"),
          ),
        ),
        h("td", {}, h("span", {class:"audit-state " + (item.rule.disabled ? "off" : "on")},
          tr(item.rule.disabled ? "Отключено" : "Включено"))),
        h("td", {class:"audit-action"}, h("div", {class:"audit-buttons"}, h("button", {
          type:"button", class:"small secondary", disabled:!info.editable,
          onclick:() => changeAudit([item], !item.rule.disabled),
        }, tr(item.rule.disabled ? "Включить снова" : "Отключить")), h("button", {
          type:"button", class:"small danger", disabled:!info.editable,
          onclick:() => RuleCatalog.confirmRuleDelete(item, item.index, RuleCatalog.rulePattern(item.rule)[1], true),
        }, tr(item.scope === "memory" ? "Удалить из памяти" : "Удалить правило")))),
      );
    });
    $("#audit-list").replaceChildren(
      rows.length
        ? h(
            "table",
            {},
            h(
              "thead",
              {},
              h(
                "tr",
                {},
                h("th", {}, selectAll),
                ...["Значение", "Тип", "Причина проверки", "Источник", "Состояние", "Действие"].map(
                  (t) => h("th", {}, tr(t)),
                ),
              ),
            ),
            h("tbody", {}, ...rows),
          )
        : h(
            "div",
            { class: "empty-state" },
            icon("check"),
            h("strong", {}, tr("Записей для проверки нет")),
          ),
    );
    if (focusedKey) {
      const row = $("#audit-list").querySelector('[data-audit-entry="' + CSS.escape(focusedKey) + '"]');
      (row?.querySelector(focusedControl) || $("#audit-refresh")).focus({preventScroll:true});
    } else if (wasBulkAction) {
      $("#audit-refresh").focus({preventScroll:true});
    }
  }
  $("#audit-disable").addEventListener("click", () =>
    changeAudit([...auditSelection.values()], true),
  );
  $("#audit-enable").addEventListener("click", () =>
    changeAudit([...auditSelection.values()], false),
  );
  for (const b of $("#rules-view").querySelectorAll("[data-rules-view]"))
    b.addEventListener("click", () => showRulesView(b.dataset.rulesView));
  $("#audit-refresh").addEventListener("click", () => loadAudit().catch(fail));

  return Object.freeze({
    get view() { return rulesView; },
    showRulesView, loadAudit,
  });
})();
