function renderDashboard() {
  if (!dashboard?.traffic) return;
  const buckets = periodBuckets();
  const groups = chartGroups(buckets);
  const events = periodEvents(buckets[0].hour);
  if ($("#tab-overview").hidden) {
    if (!$("#tab-events").hidden) renderEventViews(buckets, groups, events);
    return;
  }
  const focused = document.activeElement;
  const control = focused?.matches("#overview-error-filter, #traffic-chart button, #traffic-table, #traffic-table button, .trend-slider") ? focused.id : null;
  if (overviewFilter.interval && !groups.some((group) => group.key === overviewFilter.interval)) {
    overviewFilter.interval = null;
    overviewFilter.collapsed.clear();
    overviewFilter.issues.clear();
  }
  renderCards(buckets);
  const performance = performanceStats(groups, events, buckets);
  renderPerformance(groups, performance);
  renderChart(groups, buckets.length > 24, events, performance.byInterval);
  renderCategories(buckets);
  renderEventViews(buckets, groups, events);
  if (control) (document.getElementById(control) || $("#period")).focus({ preventScroll: true });
  if (focused?.id === "overview-filter-reset" && focused.hidden) $("#recent-events-title").focus();
  const last = dashboard.traffic.events?.[0];
  const alert = $("#provider-alert");
  alert.hidden = !last || !isRequestError(last);
  if (!alert.hidden)
    alert.replaceChildren(
      h(
        "span",
        {},
        tr("Последний запрос завершился ошибкой") +
          (last.status ? " · HTTP " + last.status : ""),
      ),
      h(
        "button",
        { class: "text-button", onclick: () => showTab("events") },
        tr("Открыть события"),
      ),
    );

}
function setConnected(online) {
  const state = $("#connection-state");
  state.classList.toggle("offline", !online);
  state.title = state.querySelector("span").textContent = tr(online ? "Прокси доступен" : "Нет соединения");
}
async function openLinkedSession(event) {
  // Jobs and OCR links also need fresh traffic, even with both dashboards hidden.
  // Never open a dialog from an aborted or superseded read.
  if (await loadDashboard({forSession:true})) openSession(event);
}
async function loadDashboard({forSession=false} = {}) {
  const request = ++dashboardRequest;
  if (!initialInfo) void loadInfo().catch(fail);
  try {
    const metrics = await panelRead("/api/v1/ui/metrics");
    if (request !== dashboardRequest || (!forSession && $("#tab-overview").hidden && $("#tab-events").hidden)) return;
    if (JSON.stringify(dashboard?.traffic) !== JSON.stringify(metrics.traffic)) ++trafficVersion;
    dashboard = metrics;
    $("#updated-at").textContent = tr("Обновлено {{0}}", [time(Date.now())]);
    setConnected(true);
    $("#connection-error").hidden = true;
    if (forSession) return true;
    const screen = $("#tab-overview").hidden ? "events" : "overview";
    const version = [trafficVersion, I18N.language, $("#period").value, Math.floor(Date.now()/HOUR_MS)].join("/");
    if (dashboardViews.get(screen) !== version || metrics.traffic?.active?.length || $("#session-dialog").open) {
      renderDashboard();
      if (!$("#session-dialog").open && !$("#inspector-dialog").open) dashboardViews.set(screen, version);
    }
  } catch (e) {
    if (e.name === "AbortError" || request !== dashboardRequest) return;
    setConnected(false);
    $("#connection-error").hidden = false;
    $("#connection-error").textContent = tr(
      "Не удалось обновить данные. Показанные ранее значения могут быть устаревшими.",
    );
    throw e;
  }
}
for (const id of ["overview-refresh", "events-refresh"])
  $("#" + id).addEventListener("click", () => loadDashboard().catch(fail));
$("#period").addEventListener("change", () => {
  overviewFilter.interval = null;
  overviewFilter.collapsed.clear();
  overviewFilter.issues.clear();
  renderDashboard();
});
$("#events-search").addEventListener("input", () => renderEventViews());
for (const b of $("#events-filter").querySelectorAll("button"))
  b.addEventListener("click", () => {
    eventFilter = b.dataset.filter;
    issueGroups.clear();
    for (const x of b.parentElement.children)
      x.setAttribute("aria-pressed", String(x === b));
    renderEventViews();
  });
for (const b of $("#events-view").children)
  b.addEventListener("click", () => {
    eventsView = b.dataset.view;
    issueGroups.clear();
    for (const x of b.parentElement.children)
      x.setAttribute("aria-pressed", String(x === b));
    renderEventViews();
  });
setInterval(() => {
  if (
    !document.hidden &&
    ["overview", "events"].includes(location.hash.slice(1))
  )
    loadDashboard().catch(() => {});
}, 5000);
function copyCode(code) {
  return h(
    "div",
    { class: "code-box" },
    h("pre", {}, code),
    h(
      "button",
      {
        "aria-label": tr("Копировать"),
        onclick: () => copy(code).then(() => toast(tr("Скопировано"))),
      },
      icon("copy"),
    ),
  );
}
function renderConnection() {
  return loadProviders();
}
function renderSettings() {
  $("#settings-info").replaceChildren(
    ...[
      ["Версия", info.version ? installedVersionLabel(info.version, info.official) : "—"],
      [
        "Защита API-токеном",
        tr(info.api_token_required ? "Включена" : "Локальный доступ"),
      ],
      ["Вход в панель", tr((info.ui_token_required ?? info.api_token_required) ? "По токену" : "Локальный доступ")],
      ["Записей в Vault", number(info.stats?.entries)],
      ["Активных правил", number(info.rules_count)],
    ].map(([k, v]) =>
      h(
        "div",
        { class: "setting-row" },
        h("span", {}, tr(k)),
        h("strong", {}, v),
      ),
    ),
  );
  return Promise.all([loadSystemPrompt(), loadStopPhrases()]);
}
async function loadAnalysis() {
  await Promise.all([loadLearningSettings(), loadWorkerSummary(), loadLearningHistory()]);
  renderLearningWidget();
  if (location.hash === "#worker" && WORKER.data) renderWorker();
}
