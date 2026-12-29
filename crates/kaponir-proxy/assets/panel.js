"use strict";

function icon(name) {
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  const use = document.createElementNS(svg.namespaceURI, "use");
  use.setAttribute("href", "#i-" + name);
  svg.setAttribute("aria-hidden", "true");
  svg.append(use);
  return svg;
}
const PAGE_META = {
  "kaponir-connect": ["", "Kaponir Connect", ""],
  admin: ["", "Администрирование", ""],
  overview: ["", "Обзор", ""],
  jobs: ["", "Задания", ""],
  events: ["", "Сессии", ""],
  connect: [
    "",
    "Поставщики и API",
    "Подключения и адреса API для ваших приложений.",
  ],
  analysis: ["", "Обнаружение", ""],
  documents: ["", "Обработка документов", ""],
  ocr: ["", "OCR и изображения", ""],
  "image-lab": ["", "Проверка изображения", ""],
  worker: ["", "Служба и очередь", "Установка моделей, обработка файлов и состояние локальной службы."],
  categorization: ["", "Категоризация находок", ""],
  rules: ["", "Правила", ""],
  review: ["", "Находки", ""],
  discover: ["", "Найти значения", "Выберите текст, файл или сохранённые запросы и ответы прокси."],
  lab: ["", "Лаборатория", ""],
  mask: ["", "Проверка текста", ""],
  restore: ["", "Восстановление", ""],
  dataset: ["", "Датасет", "Проверьте разметку черновиков и выгрузите проверенные примеры для обучения."],
  settings: ["", "Настройки LLM", ""],
  proxy: ["", "Доступ и конфигурация", ""],
  setup: ["", "Настройка Kaponir", ""],
  metrics: [
    "",
    "Диагностика",
    "Технические операции движка, включая лабораторию.",
  ],
};
function panelHeading(name, parent) {
  const [, title, description] = PAGE_META[name];
  $("#page-title").textContent = tr(parent === "lab" ? "Лаборатория" : title);
  $("#breadcrumb").textContent = tr(title);
  const parentLink = $("#breadcrumb-parent");
  const nested = name !== parent || name === "connect";
  parentLink.hidden = $("#breadcrumb-separator").hidden = !nested;
  if (nested) {
    parentLink.href = "#" + parent;
    parentLink.textContent = tr(parent === "connect" ? "Настройки прокси" : PAGE_META[parent][1]);
  }
  $("#page-description").textContent = tr(description);
  $("#page-description").hidden = !description;
  $("#page-actions").hidden = !["overview", "events"].includes(name);
  $("#lab-navigation").hidden = parent !== "lab";
  if (parent === "lab") syncRestoreAction();
  $("#learning-widget").hidden = name !== "worker";
  $("#llm-stage-note").hidden = !["analysis","categorization"].includes(name);
  $("#analysis-navigation").hidden = parent !== "settings";
  $("#proxy-navigation").hidden = parent !== "connect";
  $("#overview-refresh").hidden = name === "events";
  $("#updated-at").hidden = name !== "overview";
  for (const b of document.querySelectorAll("#analysis-navigation a,#proxy-navigation a,#lab-navigation a")) {
    if (b.dataset.go === name) b.setAttribute("aria-current", "page");
    else b.removeAttribute("aria-current");
  }
  document.title = tr(title) + " · Kaponir";
}
for (const b of document.querySelectorAll("[data-go]"))
  b.addEventListener("click", (event) => {
    if (!followLocalLink(event)) return;
    if(b.dataset.go==="restore" && ["#mask","#lab","#discover"].includes(location.hash)) {
      rInput.value=restoreCandidate();
      runRestore();
    }
    if (b.dataset.go === "discover" && !Discovery.busy)
      Discovery.showDiscoverView(b.closest("#tab-worker") ? "saved" : "input");
    showTab(b.dataset.go);
  });
const narrowNav = matchMedia("(max-width:900px)");
function setSidebar(open) {
  $("#sidebar").classList.toggle("open", open);
  $("#sidebar").inert = narrowNav.matches && !open;
  $("#menu-toggle").setAttribute("aria-expanded", String(open));
}
narrowNav.addEventListener("change", () => setSidebar(false));
document.addEventListener("focusin", e => {
  if ($("#sidebar").classList.contains("open") && !e.target.closest("#sidebar,#menu-toggle")) setSidebar(false);
});
$("#menu-toggle").addEventListener("click", () => {
  const open = !$("#sidebar").classList.contains("open");
  setSidebar(open);
  if (open) ($("#sidebar [aria-current]") || $("#sidebar a")).focus();
});
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape" && $("#sidebar").classList.contains("open")) {
    setSidebar(false); $("#menu-toggle").focus();
  }
});
document.addEventListener("click", (e) => {
  if (!e.target.closest("#sidebar,#menu-toggle")) {
    setSidebar(false);
  }
});
window.addEventListener("hashchange", () => {
  if (location.hash !== "#content") showTab(location.hash.slice(1) || "overview", false);
});

const dashboardViews = new Map();
let trafficVersion = 0;
let dashboard = null,
  dashboardRequest = 0,
  eventFilter = "all",
  eventsView = "sessions";
const HOUR_MS = 3600000;
const overviewFilter = { interval: null, errorsOnly: false, collapsed: new Set(), issues: new Set() };
Charts.setupNavigation();
let trafficView = "line";
$("#traffic-view").addEventListener("click", event => {
  const button = event.target.closest("button");
  if (!button || button.dataset.view === trafficView) return;
  trafficView = button.dataset.view;
  $(".chart-data").open = false;
  renderDashboard();
});
$(".chart-data").addEventListener("keydown", event => {
  if (event.key === "Escape" && event.currentTarget.open) {
    event.currentTarget.open = false;
    $("#traffic-table-label").focus();
  }
});
$("#traffic-chart").addEventListener("focusin", () => { $(".chart-data").open = false; });
const expandedSessions = new Set();
const CATEGORY_LABELS = [
  "Пароли и ключи",
  "Персональные данные",
  "Инфраструктура",
  "Финансовые данные",
  "Контакты",
  "Другие значения",
];
const numberFormats = new Map();
function number(v) {
  const lang = I18N.language;
  if (!numberFormats.has(lang)) numberFormats.set(lang, new Intl.NumberFormat(lang));
  return numberFormats.get(lang).format(v || 0);
}
function time(v, options) {
  return new Date(v).toLocaleString(
    I18N.language,
    options || { hour: "2-digit", minute: "2-digit", second: "2-digit" },
  );
}
function periodBuckets() {
  const count = Number($("#period").value),
    current = Math.floor(Date.now() / HOUR_MS);
  const saved = new Map(
    (dashboard?.traffic?.hours || []).map((b) => [b.hour, b]),
  );
  return Array.from(
    { length: count },
    (_, i) =>
      saved.get(current - count + 1 + i) || {
        hour: current - count + 1 + i,
        requests: 0,
        errors: 0,
        usage: { categories: [0, 0, 0, 0, 0, 0] },
      },
  );
}
function chartGroups(buckets) {
  const byDay = buckets.length > 24;
  const groups = [];
  for (const bucket of buckets) {
    const date = new Date(bucket.hour * HOUR_MS);
    const key = byDay
      ? `day-${date.getFullYear()}-${date.getMonth() + 1}-${date.getDate()}`
      : `hour-${bucket.hour}`;
    if (groups.at(-1)?.key !== key) {
      groups.push({ key, start: bucket.hour, end: bucket.hour, requests: 0, errors: 0 });
    }
    const group = groups.at(-1);
    group.end = bucket.hour + 1;
    group.requests += bucket.requests;
    group.errors += bucket.errors || 0;
  }
  return groups;
}
function intervalLabel({ start, end }) {
  return new Intl.DateTimeFormat(I18N.language, {
    month: "short", day: "numeric", hour: "2-digit", minute: "2-digit",
  }).formatRange(start * HOUR_MS, end * HOUR_MS);
}
function sessionTitle(id) {
  const title = dashboard?.traffic?.session_titles?.[id];
  return typeof title === "string" ? title : "";
}
function sessionRelation(id) {
  return dashboard?.traffic?.session_relations?.[id];
}
function sessionName(event) {
  const id = event.session_id;
  if (!id) return tr("Запрос {{0}}", [event.id]);
  const kind = sessionRelation(id)?.kind;
  const title = sessionTitle(id);
  if (!kind) return title || tr("Сессия {{0}}", [id.slice(0,8)]);
  const label = {subagent:"Субагент", child:"Дочерняя сессия", possible_subagent:"Возможный субагент"}[kind];
  return tr(label) + " · " + (title || id.slice(0,8));
}
function sessionParentLabel(relation) {
  if (!relation) return "";
  const parent = relation.parent_id;
  if (parent) return tr("Родительская сессия · {{0}}", [sessionTitle(parent) || parent.slice(0,8)]);
  if (relation.pending_parent_id) return tr("Родитель пока не найден по ID · {{0}}", [relation.pending_parent_id.slice(0,8)]);
  return tr("Родительская сессия не подтверждена");
}
function periodEvents(startHour) {
  return [
    ...(dashboard?.traffic?.active || []),
    ...(dashboard?.traffic?.events || []),
  ].filter((event) => event.time_ms >= startHour * HOUR_MS);
}
function matchesEventSearch(event, query) {
  return [sessionName(event), sessionParentLabel(sessionRelation(event.session_id)),
    event.model, event.session_id, event.connection_id, event.provider, event.id]
    .join(" ").toLowerCase().includes(query);
}
function isRequestError(event) {
  return event.outcome === "error" || event.outcome === "restore_error";
}
const reviewReasonLabels = {
  detector_uncertain: "Спорное решение детектора", legacy_uncertain: "Спорные решения без сохранённой связи",
  unknown_restore_token: "Неизвестный токен восстановления", restore_access_denied: "Нет доступа к восстановлению",
};
function isStopPhraseBlock(event) {
  return event.stop_phrase?.action === "deny" || event.error?.kind === "policy_blocked";
}
function requestNotes(event) {
  const notes = new Set();
  if (isStopPhraseBlock(event) || ["error", "restore_error", "cancelled"].includes(event.outcome))
    notes.add(outcomeLabel(event));
  if (Array.isArray(event.review_reasons)) {
    for (const reason of event.review_reasons) {
      if (reason.state !== "resolved") notes.add(tr(reviewReasonLabels[reason.code] || "Требует проверки"));
    }
  } else {
    for (const [key, label] of [["unknown", "Неизвестный токен восстановления"], ["denied", "Нет доступа к восстановлению"], ["uncertain", "Спорное решение детектора"]])
      if (event.usage?.[key]) notes.add(tr(label));
  }
  return [...notes];
}
function hasIssue(event) { return requestNotes(event).length > 0; }
function proxyUs(e) {
  return (
    (e.timings?.mask_us || 0) +
    (e.timings?.classifier_us || 0) +
    (e.timings?.restore_us || 0)
  );
}
function percentile(values, p) {
  if (!values.length) return null;
  const sorted = [...values].sort((a, b) => a - b);
  return sorted[Math.max(0, Math.ceil(sorted.length * p) - 1)];
}
function renderCards(buckets) {
  const sum = (k) => buckets.reduce((n, b) => n + (b[k] || 0), 0),
    usage = (k) => buckets.reduce((n, b) => n + (b.usage?.[k] || 0), 0);
  const cards = [
    [
      "Запросы",
      sum("requests"),
      tr("В обработке: {{0}}", [number(dashboard.traffic.in_flight)]),
      "activity",
    ],
    [
      "Замены",
      usage("replacements"),
      tr("Повторно из истории: {{0}}", [number(usage("cached_replacements"))]),
      "shield",
    ],
    [
      "Ошибки",
      sum("errors"),
      tr("Прервано: {{0}}", [number(sum("cancelled"))]),
      "error",
      true,
    ],
    [
      "Токены LLM",
      usage("total_tokens"),
      tr("Вход: {{0}} · Выход: {{1}}", [
        number(usage("prompt_tokens")),
        number(usage("completion_tokens")),
      ]),
      "layers",
    ],
  ];
  $("#summary-cards").replaceChildren(
    ...cards.map(([title, value, caption, symbol, filtersErrors]) =>
      h(
        filtersErrors ? "button" : "article",
        filtersErrors ? {
          type: "button", class: "metric-card metric-filter", id: "overview-error-filter", dataset: { series: value ? "errors" : "idle" },
          "aria-pressed": String(overviewFilter.errorsOnly), "aria-controls": "recent-events",
          onclick: () => applyOverviewFilter(overviewFilter.interval, !overviewFilter.errorsOnly),
        } : { class: "metric-card", dataset: { series: symbol } },
        h("span", { class: "metric-top" }, h("span", { class: "metric-icon" }, icon(symbol)),
          tr(title), filtersErrors ? icon("filter") : null),
        h("strong", { class: "metric-value" }, number(value)),
        h("span", { class: "metric-caption" }, caption),
      ),
    ),
  );
  $("#summary-cards").setAttribute("aria-busy", "false");
  $("#welcome-banner").hidden = !info.version || info.provider_configured === true || SetupWizard.complete;
}
// server.rs partitions the input masking timer into mask_us and classifier_us.
// Older events serialize default-zero timings, so zero alone isn't a sample.
function performanceStats(groups, events, hours) {
  const buckets = groups.map(() => []);
  const byHour = new Map();
  for (const [index, group] of groups.entries())
    for (let hour = group.start; hour < group.end; hour++) byHour.set(hour, index);

  const sample = [];
  for (const event of events) {
    const index = byHour.get(Math.floor(event.time_ms / HOUR_MS));
    if (index === undefined || event.outcome === "in_progress") continue;
    const us = (event.timings?.mask_us ?? 0) + (event.timings?.classifier_us ?? 0);
    if (Number.isFinite(us) && us > 0) {
      buckets[index].push(us);
      sample.push(us);
    }
  }
  const summarize = (values) => ({
    n: values.length, p50: percentile(values, 0.5), p95: percentile(values, 0.95),
  });
  const emptyCache = () => ({ hits: 0, misses: 0, bypassed: 0, measured: 0 });
  const cache = emptyCache(), cacheIntervals = groups.map(emptyCache);
  for (const hour of hours) {
    const index = byHour.get(hour.hour);
    const stats = hour.usage?.mask_cache;
    if (index === undefined || !stats?.measured_requests) continue;
    for (const counter of [cache, cacheIntervals[index]]) {
      counter.hits += stats.hits;
      counter.misses += stats.misses;
      counter.bypassed += stats.bypassed;
      counter.measured += stats.measured_requests;
    }
  }
  return {
    total: { ...summarize(sample), cache },
    byInterval: buckets.map((values, index) => ({ ...summarize(values), cache: cacheIntervals[index] })),
  };
}
function formatMaskTime(us) {
  return us === null ? "—" : number(us / 1000) + " " + tr("мс");
}
function cacheRate({ hits, misses }) {
  const attempts = hits + misses;
  return attempts ? hits / attempts : null;
}
const percentFormats = new Map();
function formatShare(rate) {
  if (rate === null) return "—";
  const lang = I18N.language;
  if (!percentFormats.has(lang)) percentFormats.set(lang,
    new Intl.NumberFormat(lang, { style: "percent", maximumFractionDigits: 1 }));
  return percentFormats.get(lang).format(rate);
}
function renderPerformance(groups, { total, byInterval }) {
  const metric = (key, value) => h("div", { class: "performance-metric", dataset: { series: key } },
    h("span", {}, key), h("strong", {}, formatMaskTime(value)));
  const foot = text => h("p", { class: "hint" }, text);
  const finished = groups.reduce((sum, group) => sum + group.requests, 0);
  const { cache, p50, p95 } = total;
  const rate = cacheRate(cache);
  const median = byInterval.map(b => b.p50);
  const tail = byInterval.map(b => b.p95);
  const rates = byInterval.map(b => cacheRate(b.cache));
  const timeline = Charts.hasTrend(median);
  const cacheTimeline = Charts.hasTrend(rates);
  const max = Math.max(...tail);
  $("#performance-cards").replaceChildren(
    h("article", { class: "performance-card masking-times" },
      h("h3", {}, tr("Маскирование входа")),
      h("div", { class: "performance-percentiles" }, metric("p50", p50), metric("p95", p95)),
      !total.n ? foot(tr("Нет замеров за выбранный период"))
        : timeline ? Charts.trend(groups, { p50: median, p95: tail }, Charts.scale(max, 3, true),
            formatMaskTime, tr("Маскирование входа"))
        : h("div", { class: "timing-comparison" },
            ...[["p50", p50], ["p95", p95]].map(([key, value]) =>
              h("div", {}, h("span", {}, key), Charts.track(value / p95, key))),
            foot(tr("Недостаточно замеров для графика по времени. Показано сравнение за период."))),
      timeline ? foot(tr("p50 — медиана. Время маскирования у 95 % запросов не превышает p95.")) : null),
    h("article", { class: "performance-card timing-sample" },
      h("h3", {}, tr("Запросы с замером")), h("strong", {}, number(total.n)),
      foot(tr("из {{0}} завершённых", [number(finished)]))),
    h("article", { class: "performance-card cache-times" },
      h("h3", {}, tr("Кеш маскирования")),
      h("div", { class: "cache-summary" }, h("strong", {}, formatShare(rate)), tr("Доля попаданий")),
      rate === null ? foot(tr(cache.measured ? "Нет обращений к кешу" : "Нет данных"))
        : cacheTimeline ? Charts.trend(groups, { cache: rates }, { top: 1, steps: 2 },
            formatShare, tr("Кеш маскирования"))
        : Charts.track(rate, "cache"),
      rate === null ? null : foot(tr("Попадания: {{0}} · промахи: {{1}}", [number(cache.hits), number(cache.misses)])),
      cache.measured ? h("div", { class: "cache-sample" },
        foot(tr("Измерено запросов: {{0}} из {{1}}", [number(cache.measured), number(finished)])),
        foot(tr("В обход: {{0}}", [number(cache.bypassed)]))) : null),
  );
}
function chartFilterAttrs(group, source) {
  return {
    type: "button", id: `traffic-${source}-${group.key}`,
    "aria-controls": "recent-events", "aria-pressed": String(overviewFilter.interval === group.key),
    onclick: () => {
      if (source === "table") $(".chart-data").open = false;
      applyOverviewFilter(overviewFilter.interval === group.key ? null : group.key, overviewFilter.errorsOnly);
    },
  };
}
function renderCacheCell(cache) {
  return h("td", { class: "num traffic-cache-cell" },
    h("span", { class: "cache-rate" }, formatShare(cacheRate(cache))),
    cache.measured ? h("small", {}, tr("Измерено: {{0}}", [number(cache.measured)])) : null,
    cache.measured ? h("small", {}, tr("В обход: {{0}}", [number(cache.bypassed)])) : null,
    cache.measured ? null : h("small", {}, tr("Нет данных")),
  );
}
function renderChart(groups, byDay, events, performance) {
  const chart = $("#traffic-chart");
  const timelineOffset = chart.querySelector(".chart-timeline")?.scrollLeft || 0;
  $("#traffic-chart-description").textContent = tr(byDay
    ? "Выберите день, чтобы увидеть его запросы."
    : "Выберите час, чтобы увидеть его запросы.");
  const hasRequests = groups.some((b) => b.requests);
  const switcher = $("#traffic-view");
  switcher.hidden = !hasRequests || groups.length < 2;
  const view = switcher.hidden ? "bars" : trafficView;
  for (const button of switcher.children)
    button.setAttribute("aria-pressed", String(button.dataset.view === view));
  chart.dataset.view = view;
  const selected = groups.findIndex(b => b.key === overviewFilter.interval);
  const readout = h("div", { class: "chart-readout", "aria-hidden": "true" });
  function describe(index) {
    const i = index ?? selected;
    if (i < 0) {
      readout.replaceChildren(
        h("span", { class: "legend-key", dataset: { series: "activity" } }, tr("Запросы")),
        h("span", { class: "legend-key", dataset: { series: "errors" } }, tr("Из них с ошибкой")));
      return;
    }
    const b = groups[i];
    readout.replaceChildren(h("strong", {}, intervalLabel(b)),
      h("span", {}, tr("Запросов: {{0}}", [number(b.requests)])),
      h("span", { class: b.errors ? "err" : "" }, tr("Ошибок: {{0}}", [number(b.errors)])));
  }
  if (hasRequests) {
    describe(null);
    chart.replaceChildren(readout, Charts.traffic(groups, byDay, chartFilterAttrs, describe, view));
    chart.querySelector(".chart-timeline").scrollLeft = timelineOffset;
  } else {
    $("#traffic-chart-description").textContent = "";
    chart.replaceChildren(h("div", { class: "empty-state" }, icon("activity"),
      h("strong", {}, tr("Пока нет запросов")), h("p", {}, tr("За выбранный период запросов нет."))));
  }
  Charts.syncNavigation();
  const table = $("#traffic-table");
  const { scrollLeft, scrollTop } = table;
  table.replaceChildren(
    h(
      "table",
      {},
      h(
        "thead",
        {},
        h("tr", {}, ...[tr("Время"), tr("Запросы"), tr("Ошибки"), tr("С замером"), "p50", "p95", tr("Кеш: доля попаданий")]
          .map((label) => h("th", { scope: "col" }, label))),
      ),
      h(
        "tbody",
        {},
        ...groups.map((b, i) =>
          h(
            "tr",
            {},
            h(
              "th",
              { scope: "row" },
              h("button", { ...chartFilterAttrs(b, "table"), class: "text-button" }, intervalLabel(b)),
            ),
            h("td", { class: "num" }, number(b.requests)),
            h("td", { class: "num" }, number(b.errors)),
            h("td", { class: "num" }, number(performance[i].n)),
            h("td", { class: "num" }, formatMaskTime(performance[i].p50)),
            h("td", { class: "num" }, formatMaskTime(performance[i].p95)),
            renderCacheCell(performance[i].cache),
          ),
        ),
      ),
    ),
  );
  table.scrollLeft = scrollLeft;
  table.scrollTop = scrollTop;
  const requests = groups.reduce((n, b) => n + b.requests, 0);
  const errors = groups.reduce((n, b) => n + b.errors, 0);
  $("#traffic-period-note").textContent = tr("Доля ошибок: {{0}}", [
    formatShare(requests ? errors / requests : null),
  ]);
  const latencies = events
    .filter((e) => e.outcome !== "in_progress")
    .map((e) => e.duration_ms).filter(Number.isFinite);
  $("#latency-note").textContent = latencies.length
    ? tr("Полное время запроса, p95: {{0}} мс", [number(percentile(latencies, 0.95))])
    : tr("Задержка появится после первого запроса");
}
function renderCategories(buckets) {
  const counts = CATEGORY_LABELS.map((_, i) =>
    buckets.reduce((n, b) => n + b.usage.categories[i], 0),
  );
  if (!counts.some(Boolean)) {
    $("#category-breakdown").replaceChildren(
      h(
        "div",
        { class: "empty-state compact-empty" },
        icon("shield"),
        h("strong", {}, tr("Пока нечего скрывать")),
        h("p", {}, tr("Здесь появятся типы замен после первого запроса.")),
      ),
    );
    return;
  }
  const total = counts.reduce((n, count) => n + count, 0);
  $("#category-breakdown").replaceChildren(
    ...CATEGORY_LABELS.map((label, i) => {
      const share = counts[i] / total;
      return h("div", { class: "category-row" },
        h("div", { class: "category-line" },
          h("span", {}, tr(label)), h("strong", {}, number(counts[i])),
          h("span", { class: "category-share" }, formatShare(share))),
        Charts.track(share, "category-" + i));
    }),
  );
}

function outcomeLabel(e) {
  if (isStopPhraseBlock(e)) return tr("Заблокирован стоп-фразой");
  if (e.outcome === "cancelled" && e.streaming) return tr("Завершение не подтверждено");
  const label = {ok:"Ответ получен", error:"Ошибка запроса", restore_error:"Сбой восстановления ответа",
    cancelled:"Прерван до завершения", in_progress:"Выполняется", needs_review:"Требует проверки"};
  return tr(label[e.outcome] || "Состояние неизвестно") + (e.status >= 400 ? " · HTTP " + e.status : "");
}
function activityDot(running, outcome) {
  const title = outcome || tr(running ? "Есть активные запросы" : "Нет активных запросов");
  // Individual requests already have their outcome in the status column.
  return h("span", {class:"activity-dot", "data-active":String(running), title,
    ...(outcome ? {"aria-hidden":"true"} : {role:"img", "aria-label":title})});
}
const collapsedRequestGroups = new Set(), issueGroups = new Set();
function toggleGroup(key, expanded, collapsed, selectedIssues) {
  if (collapsed) {
    if (expanded) collapsed.delete(key); else collapsed.add(key);
  } else if (expanded) expandedSessions.add(key); else expandedSessions.delete(key);
  if (!expanded) selectedIssues.delete(key);
  renderEventViews();
}
function requestRow(event, prefix) {
  const notes = requestNotes(event), outcome = outcomeLabel(event);
  const format = event.request_kind === "count_tokens" ? tr("Подсчёт токенов") : event.streaming ? tr("Потоковый ответ (SSE)") : "";
  const open = () => openInspector(event.id, isStopPhraseBlock(event) || ["error","restore_error","cancelled"].includes(event.outcome) ? "diagnostics" :
    notes.length ? "review" : "request");
  const state = h("td", {class:"traffic-status"}, h("span", {class:"event-status " + event.outcome}, outcome));
  const reasons = notes.filter(note => note !== outcome);
  if (reasons.length) state.append(h("button", {type:"button", class:"text-button request-reasons",
    "data-request-review":event.id, onclick:()=>openInspector(event.id,"review")}, reasons.join(" · ")));
  const details = tr("Подробности");
  const action = h("button", {class:"text-button", "data-request-detail":event.id, onclick:open,
    title:details, "aria-label":details}, h("span", {}, details), icon("arrow"));
  return h("tr", {class:"session-children", id:prefix + "-request-" + event.id},
    h("th", {scope:"row"}, h("button", {class:"request-leaf", "data-request-id":event.id, onclick:open},
      activityDot(event.outcome==="in_progress",outcome), tr("Запрос {{0}}", [event.id]))),
    h("td", {class:"traffic-time"}, time(event.started_at_ms || event.time_ms)),
    h("td", {class:"traffic-model"}, event.model || event.provider, format ? h("small", {class:"request-format"}, format) : null),
    h("td", {class:"num traffic-count"}, "—"),
    h("td", {class:"num traffic-masks"}, number(event.usage?.replacements)),
    state, h("td", {class:"traffic-action"}, action));
}
// Display each family at its most recent activity. A filtered-out parent
// leaves its child visible with the parent label from the full snapshot.
function sessionFamilyRows(entries) {
  const byId = new Map(entries.map(entry => [entry.key, entry]));
  const children = new Map();
  const parentOf = entry => byId.get(sessionRelation(entry.key)?.parent_id);
  for (const entry of entries) {
    const parent = parentOf(entry);
    if (parent) {
      if (!children.has(parent)) children.set(parent, []);
      children.get(parent).push(entry);
    }
  }
  const rows = [], seen = new Set();
  function append(entry, depth) {
    seen.add(entry);
    rows.push({...entry, depth});
    for (const child of children.get(entry) || []) append(child, depth + 1);
  }
  for (const entry of entries) {
    if (seen.has(entry)) continue;
    let root = entry;
    while (parentOf(root)) root = parentOf(root);
    append(root, 0);
  }
  return rows;
}
function sessionModels(rows, key, prefix) {
  const counts = new Map();
  for (const row of rows) {
    const model = row.model || row.provider;
    if (model) counts.set(model, (counts.get(model) || 0) + 1);
  }
  // Rows are newest first, so a stable sort breaks ties by last use.
  const models = [...counts].sort((a, b) => b[1] - a[1]);
  const label = model => h("span", {class:"session-model-name", title:model}, model);
  if (!models.length) return {preview:"—"};
  if (models.length === 1) return {preview:label(models[0][0])};

  const id = prefix + "-models-" + rows[0].id;
  const title = tr("Модели · {{0}}", [number(models.length)]);
  const list = h("dialog", {id, class:"session-model-list", popover:"auto", title:"", "aria-label":title,
    onkeydown:event => { if (event.key === "Tab") list.hidePopover?.(); }});
  function showModels() {
    if (!list.hasChildNodes()) {
      list.append(h("div", {class:"session-model-heading"}, h("strong", {}, title), tr("Запросы")),
        h("ol", {tabindex:"0", autofocus:true}, models.map(([model, count]) =>
          h("li", {}, h("span", {}, model), h("span", {class:"num"}, number(count))))));
      if (!list.showPopover)
        list.append(h("button", {type:"button", onclick:() => list.close()}, tr("Закрыть")));
    }
    if (!list.showPopover) list.showModal();
  }
  const toggle = {type:"button", "data-session-models":key, "aria-haspopup":"dialog", popovertarget:id, onclick:showModels};
  const badge = text => h("span", {class:"session-model-more"}, text, icon("chevron"));
  return {
    preview:h("button", {...toggle, class:"session-model-toggle"}, label(models[0][0]),
      models.length === 2 ? label(models[1][0]) : badge(tr("и ещё {{0}}", [number(models.length - 1)]))),
    mobile:h("button", {...toggle, class:"session-model-toggle mobile-models"}, badge(title)),
    list,
  };
}
function sessionsTable(events, { compact = false, filtered = false, emptyLabel } = {}) {
  // A search or historical interval can hide the running request in a live session.
  const liveSessions = new Set((dashboard?.traffic?.active || [])
    .filter(e=>e.session_id && e.request_kind!=="session_title").map(e=>e.session_id));
  const groups = new Map();
  for (const e of events) {
    if (e.request_kind === "session_title" && !isStopPhraseBlock(e)) continue;
    const key = e.session_id || "request-" + e.id;
    if (!groups.has(key)) groups.set(key, []);
    groups.get(key).push(e);
  }
  const requests = !compact && eventsView === "requests";
  const collapsed = filtered ? overviewFilter.collapsed : requests ? collapsedRequestGroups : null;
  const selectedIssues = filtered ? overviewFilter.issues : issueGroups;
  const onlyIssues = !compact && eventFilter === "issues";
  let entries = [...groups].map(([key, rows]) => {
    rows.sort((a,b) => b.time_ms - a.time_ms || b.id - a.id);
    return {key, rows, issues:rows.filter(hasIssue)};
  }).filter(group => !onlyIssues || group.issues.length).sort((a,b) => b.rows[0].time_ms - a.rows[0].time_ms);
  if (compact && !filtered) entries = entries.slice(0,5);
  if (!entries.length) {
    const searching = !compact && $("#events-search").value.trim();
    return h("div", {class:"empty-state"}, icon("chat"),
      h("strong", {}, tr(emptyLabel || (onlyIssues ? "Запросов, требующих внимания, нет" : searching ? "Совпадений в сессиях нет" : "Сессий за период нет"))),
      searching ? workButton("Очистить поиск", () => { $("#events-search").value=""; renderEventViews(); $("#events-search").focus(); }) :
        onlyIssues ? workButton("Все запросы", () => $("#events-filter [data-filter=all]").click()) : null);
  }
  const prefix = compact ? "recent" : "traffic";
  return h("table", {class:"console-table sessions-table"}, h("thead", {}, h("tr", {},
    ["Сессия / запрос","Последняя активность","Модель","Запросы","Замены","Состояние","Действия"].map(title => h("th", {scope:"col"}, tr(title))))),
    sessionFamilyRows(entries).map(({key,rows,issues,depth}) => {
      const latest = rows[0], active = rows.filter(e=>e.outcome === "in_progress").length;
      const messages = conversationTurns([...rows].sort((a,b)=>a.id-b.id)).filter(g=>g.linked).length;
      const expanded = collapsed ? !collapsed.has(key) : expandedSessions.has(key);
      const issueOnly = onlyIssues || selectedIssues.has(key);
      const title = sessionTitle(latest.session_id);
      const name = sessionName(latest);
      const models = sessionModels(rows, key, prefix);
      const context = sessionParentLabel(sessionRelation(key)) || (title ? "ID · " + key.slice(0,8) : "");
      const trigger = h("button", {class:"session-toggle", "data-session-key":key, "aria-expanded":String(expanded),
        onclick:()=>toggleGroup(key,!expanded,collapsed,selectedIssues), onkeydown:e=>{
          if (e.key === "ArrowRight" || e.key === "ArrowLeft") { e.preventDefault(); toggleGroup(key,e.key === "ArrowRight",collapsed,selectedIssues); }
        }}, icon("chevron"), activityDot(active>0 || liveSessions.has(latest.session_id)),
        h("span", {class:"session-label"}, name, context ? h("small", {}, context) : null));
      const summary = h("td", {class:"traffic-status"});
      if (active) summary.append(h("span", {class:"event-status in_progress"}, tr("Выполняется · {{0}}", [active])));
      if (issues.length) {
        const counts = new Map();
        for (const e of issues) for (const note of requestNotes(e)) counts.set(note,(counts.get(note)||0)+1);
        const label = tr("Требуют внимания · {{0}} из {{1}}", [issues.length,rows.length]);
        summary.append(h("button", {class:"issue-button", "data-session-issues":key, "aria-expanded":String(expanded && issueOnly),
          title:[...counts].map(([note,n])=>note+" · "+n).join("\n"), onclick:()=>{
            if (expanded && issueOnly) { toggleGroup(key,false,collapsed,selectedIssues); return; }
            selectedIssues.add(key); toggleGroup(key,true,collapsed,selectedIssues);
          }}, label, icon("chevron")));
      } else if (!active) summary.append(h("span", {class:"event-status ok"}, tr("Без замечаний")));
      const open = h("button", {class:"session-open", "data-session-open":key, title:tr("Открыть переписку"),
        "aria-label":tr("Открыть переписку") + " · " + name, onclick:()=>openSession(latest)}, icon("chat"), h("span", {},tr("Переписка")));
      return h("tbody", depth ? {class:"session-branch", style:"--session-depth:" + Math.min(depth, 5)} : {}, h("tr", {class:"session-row"},
        h("th", {scope:"row", title:latest.session_source==="inferred" ? tr("Сгруппировано автоматически по началу переписки") : name},
          trigger, models.mobile, models.list),
        h("td", {class:"traffic-time"}, sessionTime(latest.time_ms)),
        h("td", {class:"traffic-model"}, models.preview),
        h("td", {class:"num traffic-count"}, number(rows.length),
          messages ? h("small",{class:"request-format"},tr("Сообщений пользователя · {{0}}",[messages])) : null), h("td", {class:"num traffic-masks"},
          number(rows.reduce((n,e)=>n+(e.usage?.replacements||0),0))), summary, h("td", {class:"traffic-action"}, open)),
        expanded ? (issueOnly ? issues : rows).map(e=>requestRow(e,prefix)) : []);
    }));
}
function applyOverviewFilter(interval, errorsOnly) {
  overviewFilter.interval = interval;
  overviewFilter.errorsOnly = errorsOnly;
  overviewFilter.collapsed.clear();
  overviewFilter.issues.clear();
  renderDashboard();
  $("#recent-events-title").focus();
}
$("#overview-filter-reset").addEventListener("click", () => applyOverviewFilter(null, false));

function renderOverviewEvents(events, groups) {
  const selected = groups.find((group) => group.key === overviewFilter.interval);
  const { errorsOnly } = overviewFilter;
  const filtered = Boolean(selected || errorsOnly);
  const recent = $("#recent-events");
  const summary = $("#overview-filter-summary");
  $("#overview-filter-reset").hidden = !filtered;
  recent.classList.toggle("overview-filtered", filtered);
  if (!filtered) {
    if (summary.textContent) summary.textContent = "";
    recent.replaceChildren(sessionsTable(events, { compact: true }));
    return;
  }

  const matching = events.filter((event) =>
    (!selected || (event.time_ms >= selected.start * HOUR_MS && event.time_ms < selected.end * HOUR_MS)) &&
    (!errorsOnly || isRequestError(event)));
  const chosen = selected ? [selected] : groups;
  const total = chosen.reduce((sum, group) => sum + (errorsOnly ? group.errors : group.requests), 0);
  const retained = matching.filter((event) => event.outcome !== "in_progress").length;
  const service = matching.filter((event) => event.request_kind === "session_title" && !isStopPhraseBlock(event)).length;

  const period = selected ? intervalLabel(selected) : $("#period").selectedOptions[0].textContent;
  const description = [period];
  if (errorsOnly) description.unshift(tr("Только ошибки"));
  if (total > retained) description.push(tr("Детали доступны для {{0}} из {{1}} завершённых запросов. Хранятся последние 200 записей.", [number(retained), number(total)]));
  if (service) description.push(tr("Служебные запросы вне списка: {{0}}", [number(service)]));
  const message = description.join(" · ");
  if (summary.textContent !== message) summary.textContent = message;

  let emptyLabel;
  if (total > 0 && retained === 0) emptyLabel = "Детали за этот интервал недоступны";
  else if (service && matching.length === service) emptyLabel = "В этом интервале только служебные запросы";
  else if (errorsOnly) emptyLabel = "Ошибок за этот интервал нет";
  recent.replaceChildren(sessionsTable(matching, { compact: true, filtered: true, emptyLabel }));
}

function renderEventViews(buckets = periodBuckets(), groups = chartGroups(buckets), events = periodEvents(buckets[0].hour)) {
  if ($("#inspector-dialog").open) return;
  if ($("#session-dialog").open) { refreshOpenSession?.(); return; }
  // Keep the list and its scroll position intact during dashboard polling.
  if ($(".session-model-list:is(:popover-open, [open])")) return;
  const focused = document.activeElement;
  const origin = focused?.closest("#recent-events,#events-table");
  const attribute = ["data-request-id", "data-request-detail", "data-request-review", "data-session-open", "data-session-issues", "data-session-key", "data-session-models"]
    .find(attr => focused?.hasAttribute(attr));
  const value = attribute && focused.getAttribute(attribute);
  $("#events-filter-note").hidden = eventFilter !== "issues";
  if (!$("#tab-overview").hidden) renderOverviewEvents(events, groups);
  if (!$("#tab-events").hidden) {
    const query = $("#events-search").value.toLowerCase();
    $("#events-table").replaceChildren(
      sessionsTable(query ? events.filter((event) => matchesEventSearch(event, query)) : events),
    );
  }
  if (origin && value) {
    const target = [
      ...origin.querySelectorAll("[" + attribute + "]"),
    ].find((el) => el.getAttribute(attribute) === value && el.getClientRects().length);
    (target || (origin.id === "recent-events" ? $("#recent-events-title") : $("#events-refresh"))).focus({ preventScroll: true });
  }
}
