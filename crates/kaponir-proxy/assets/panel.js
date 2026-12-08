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
  setup: ["", "Настройка правил", ""],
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
    if (b.dataset.go === "discover" && !D.busy)
      showDiscoverView(b.closest("#tab-worker") ? "saved" : "input");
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

let dashboard = null,
  dashboardPending = false,
  eventFilter = "all",
  eventsView = "sessions";
const HOUR_MS = 3600000;
const overviewFilter = { interval: null, errorsOnly: false, collapsed: new Set(), issues: new Set() };
const expandedSessions = new Set();
const CATEGORY_LABELS = [
  "Пароли и ключи",
  "Персональные данные",
  "Инфраструктура",
  "Финансовые данные",
  "Контакты",
  "Другие значения",
];
function categoryColors() {
  return getComputedStyle(document.documentElement)
    .getPropertyValue("--category-colors")
    .split(",")
    .map((c) => c.trim());
}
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
      "list",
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
      "arrow",
      true,
    ],
    [
      "Токены LLM",
      usage("total_tokens"),
      tr("Вход: {{0}} · Выход: {{1}}", [
        number(usage("prompt_tokens")),
        number(usage("completion_tokens")),
      ]),
      "grid",
    ],
  ];
  $("#summary-cards").replaceChildren(
    ...cards.map(([title, value, caption, symbol, filtersErrors]) =>
      h(
        filtersErrors ? "button" : "article",
        filtersErrors ? {
          type: "button", class: "metric-card metric-filter", id: "overview-error-filter",
          "aria-pressed": String(overviewFilter.errorsOnly), "aria-controls": "recent-events",
          onclick: () => applyOverviewFilter(overviewFilter.interval, !overviewFilter.errorsOnly),
        } : { class: "metric-card" },
        h("span", { class: "metric-top" }, h("span", {}, tr(title)), icon(symbol)),
        h("strong", { class: "metric-value" }, number(value)),
        h("span", { class: "metric-caption" }, caption),
      ),
    ),
  );
  $("#summary-cards").setAttribute("aria-busy", "false");
  $("#welcome-banner").hidden = info.provider_configured === true;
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
const cachePercentFormats = new Map();
function formatCacheRate(rate) {
  if (rate === null) return "—";
  const lang = I18N.language;
  if (!cachePercentFormats.has(lang)) cachePercentFormats.set(lang,
    new Intl.NumberFormat(lang, { style: "percent", maximumFractionDigits: 1 }));
  return cachePercentFormats.get(lang).format(rate);
}
function performanceTrend(values, fixedMax) {
  const svg = (tag, attrs) => {
    const node = document.createElementNS("http://www.w3.org/2000/svg", tag);
    for (const [name, value] of Object.entries(attrs)) node.setAttribute(name, value);
    return node;
  };
  const plot = svg("svg", { viewBox: "0 0 210 36", preserveAspectRatio: "none",
    class: "performance-trend", "aria-hidden": "true", focusable: "false" });
  const max = fixedMax ?? Math.max(1, ...values.filter((value) => value !== null));
  let path = "";
  for (const [i, value] of values.entries()) {
    if (value === null) continue;
    const x = values.length === 1 ? 105 : 4 + 202 * i / (values.length - 1);
    const y = 32 - (28 * value / max);
    const previous = values[i - 1] != null, next = values[i + 1] != null;
    if (previous || next) path += `${previous ? "L" : "M"}${x.toFixed(2)},${y.toFixed(2)}`;
    else plot.append(svg("circle", { cx: x, cy: y, r: 2.5 }));
  }
  if (path) plot.prepend(svg("path", { d: path }));
  return plot;
}
function renderPerformance(groups, { total, byInterval }) {
  const card = (title, ...children) =>
    h("article", { class: "performance-card" }, h("h3", {}, tr(title)), ...children);
  const metric = (label, value) => h("div", { class: "performance-metric" },
    h("span", {}, label), h("strong", {}, value));
  const foot = (caption) => h("p", { class: "hint" }, caption);
  const finished = groups.reduce((sum, group) => sum + group.requests, 0);
  const cache = total.cache;
  const rate = cacheRate(cache);
  $("#performance-cards").replaceChildren(
    card("Маскирование входа",
      h("div", { class: "performance-percentiles" },
        metric("p50", formatMaskTime(total.p50)), metric("p95", formatMaskTime(total.p95))),
      total.n ? performanceTrend(byInterval.map((bucket) => bucket.p50)) : null,
      foot(total.n ? tr("График показывает p50 по интервалам") : tr("Нет замеров за выбранный период"))),
    card("Выборка",
      metric(tr("Запросы с замером"), number(total.n)),
      foot(tr("Из {{0}} завершённых запросов", [number(finished)])),
      foot(tr("Только сохранённые замеры; разбивка в таблице активности"))),
    card("Кеш маскирования",
      h("strong", { class: "performance-value" }, formatCacheRate(rate)),
      cache.measured ? foot(tr("Измерено запросов: {{0}} из {{1}}", [number(cache.measured), number(finished)])) : null,
      cache.measured ? foot(tr("В обход: {{0}}", [number(cache.bypassed)])) : null,
      rate === null
        ? foot(tr(cache.measured ? "Нет обращений к кешу" : "Нет данных"))
        : foot(tr("Попадания: {{0}} · промахи: {{1}}", [number(cache.hits), number(cache.misses)])),
      rate === null ? null : performanceTrend(byInterval.map((bucket) => cacheRate(bucket.cache)), 1),
      rate === null ? null : foot(tr("Доля попаданий по интервалам"))),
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
    h("span", { class: "cache-rate" }, formatCacheRate(cacheRate(cache))),
    cache.measured ? h("small", {}, tr("Измерено: {{0}}", [number(cache.measured)])) : null,
    cache.measured ? h("small", {}, tr("В обход: {{0}}", [number(cache.bypassed)])) : null,
    cache.measured ? null : h("small", {}, tr("Нет данных")),
  );
}
function renderChart(groups, byDay, events, performance) {
  const chart = $("#traffic-chart");
  const previousTimeline = chart.querySelector(".chart-timeline");
  const followLatest = !previousTimeline ||
    previousTimeline.scrollLeft + previousTimeline.clientWidth >= previousTimeline.scrollWidth - 1;
  $("#traffic-chart-description").textContent = tr(byDay
    ? "Выберите день, чтобы увидеть его запросы."
    : "Выберите час, чтобы увидеть его запросы.");
  const hasRequests = groups.some((b) => b.requests);
  const max = Math.max(1, ...groups.map((b) => b.requests));
  const top = max <= 5 ? max : Math.ceil(max / 5) * 5;
  const bars = h("div", {
    class: "chart-bars",
    role: "group",
    "aria-label": tr("График реальных запросов"),
  });
  const tooltip = h("div", {
    class: "chart-tooltip",
    "aria-hidden": "true",
    hidden: true,
  });
  for (const bucket of groups) {
    const period = intervalLabel(bucket);
    const value = tr("Запросов: {{0}}", [number(bucket.requests)]);
    const label = period + " · " + value;
    const showTip = () => {
      tooltip.replaceChildren(
        h("strong", {}, number(bucket.requests)),
        h("span", {}, period),
      );
      tooltip.hidden = false;
    };
    bars.append(
      h(
        "button",
        {
          ...chartFilterAttrs(bucket, "bar"),
          class: "chart-bar",
          "aria-label": label,
          "aria-describedby": "traffic-chart-description",
          onmouseenter: showTip,
          onfocus: showTip,
          onmouseleave: () => {
            tooltip.hidden = true;
          },
          onblur: () => {
            tooltip.hidden = true;
          },
        },
        h("span", {
          class: "chart-bar-fill",
          style: `height:${bucket.requests ? Math.max(3, (bucket.requests / top) * 100) : 0}%`,
        }),
      ),
    );
  }
  const axis = h(
    "div",
    { class: "chart-y-axis", "aria-hidden": "true" },
    h("span", {}, number(top)),
    h("span", {}, number(top / 2)),
    h("span", {}, "0"),
  );
  const ticks = new Set([groups[0], groups[Math.floor((groups.length - 1) / 2)], groups.at(-1)]);
  const labels = h(
    "div",
    { class: "chart-labels" },
    ...[...ticks].map((b) =>
      h(
        "span",
        {},
        time(
          b.start * HOUR_MS,
          byDay
            ? { day: "numeric", month: "short" }
            : { hour: "2-digit", minute: "2-digit" },
        ),
      ),
    ),
  );
  const timeline = h("div", { class: "chart-timeline", style: `--chart-columns:${groups.length}` }, bars, labels);
  chart.replaceChildren(h("div", { class: "chart-plot" }, axis, timeline), tooltip);
  timeline.scrollLeft = followLatest ? timeline.scrollWidth : previousTimeline.scrollLeft;
  if (!hasRequests)
    chart.append(
      h(
        "div",
        { class: "chart-empty" },
        icon("plug"),
        h("strong", {}, tr("Пока нет запросов")),
        h("span", {}, tr("За выбранный период запросов нет.")),
      ),
    );
  $("#traffic-table").replaceChildren(
    h(
      "table",
      {},
      h(
        "thead",
        {},
        h("tr", {}, ...[tr("Время"), tr("Запросы"), tr("С замером"), "p50", "p95", tr("Кеш: доля попаданий")]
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
            h("td", { class: "num" }, number(performance[i].n)),
            h("td", { class: "num" }, formatMaskTime(performance[i].p50)),
            h("td", { class: "num" }, formatMaskTime(performance[i].p95)),
            renderCacheCell(performance[i].cache),
          ),
        ),
      ),
    ),
  );
  $("#traffic-period-note").textContent = tr("В обработке: {{0}}", [
    number(dashboard.traffic.in_flight),
  ]);
  const latencies = events
    .filter((e) => e.outcome !== "in_progress")
    .map((e) => e.duration_ms)
    .sort((a, b) => a - b);
  $("#latency-note").textContent = latencies.length
    ? tr("p95 последних событий: {{0}} мс", [
        number(latencies[Math.ceil(latencies.length * 0.95) - 1]),
      ])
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
  const max = Math.max(1, ...counts);
  const colors = categoryColors();
  $("#category-breakdown").replaceChildren(
    ...CATEGORY_LABELS.map((label, i) =>
      h(
        "div",
        { style: `--category-color:${colors[i]}` },
        h(
          "div",
          { class: "category-line" },
          h(
            "span",
            {},
            h("i", { class: "category-dot", "aria-hidden": "true" }),
            tr(label),
          ),
          h("strong", {}, number(counts[i])),
        ),
        h(
          "div",
          { class: "category-track", "aria-hidden": "true" },
          h("div", {
            class: "category-fill",
            style: `width:${(counts[i] / max) * 100}%`,
          }),
        ),
      ),
    ),
  );
}
window.addEventListener("kaponir-themechange", () => {
  if (dashboard) renderCategories(periodBuckets());
});

function outcomeLabel(e) {
  if (isStopPhraseBlock(e)) return tr("Заблокирован стоп-фразой");
  const label = {ok:"Ответ получен", error:"Ошибка запроса", restore_error:"Сбой восстановления ответа",
    cancelled:"Прерван до завершения", in_progress:"Выполняется", needs_review:"Требует проверки"};
  return tr(label[e.outcome] || "Состояние неизвестно") + (e.status >= 400 ? " · HTTP " + e.status : "");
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
  const format = event.request_kind === "count_tokens" ? tr("Подсчёт токенов") : event.streaming ? "SSE" : "";
  const open = () => openInspector(event.id, isStopPhraseBlock(event) || ["error","restore_error","cancelled"].includes(event.outcome) ? "diagnostics" :
    notes.length ? "review" : "request");
  const state = h("td", {class:"traffic-status"}, h("span", {class:"event-status " + event.outcome}, outcome));
  const reasons = notes.filter(note => note !== outcome);
  if (reasons.length) state.append(h("small", {class:"request-reasons"}, reasons.join(" · ")));
  const action = h("button", {class:"text-button", "data-request-detail":event.id, onclick:open}, tr("Подробности"));
  return h("tr", {class:"session-children", id:prefix + "-request-" + event.id},
    h("th", {scope:"row"}, h("button", {class:"request-leaf", "data-request-id":event.id, onclick:open},
      tr("Запрос {{0}}", [event.id]))),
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
function sessionsTable(events, { compact = false, filtered = false, emptyLabel } = {}) {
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
      const context = sessionParentLabel(sessionRelation(key)) || (title ? "ID · " + key.slice(0,8) : "");
      const trigger = h("button", {class:"session-toggle", "data-session-key":key, "aria-expanded":String(expanded),
        onclick:()=>toggleGroup(key,!expanded,collapsed,selectedIssues), onkeydown:e=>{
          if (e.key === "ArrowRight" || e.key === "ArrowLeft") { e.preventDefault(); toggleGroup(key,e.key === "ArrowRight",collapsed,selectedIssues); }
        }}, icon("chevron"), h("span", {class:"session-label"}, name, context ? h("small", {}, context) : null));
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
        h("th", {scope:"row", title:latest.session_source==="inferred" ? tr("Сгруппировано автоматически по началу переписки") : name},trigger),
        h("td", {class:"traffic-time"}, sessionTime(latest.time_ms)),
        h("td", {class:"traffic-model"}, [...new Set(rows.map(e=>e.model||e.provider))].join(", ")),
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
  const focused = document.activeElement;
  const origin = focused?.closest("#recent-events,#events-table");
  const attribute = ["data-request-id", "data-request-detail", "data-session-open", "data-session-issues", "data-session-key"]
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
    ].find((el) => el.getAttribute(attribute) === value);
    (target || (origin.id === "recent-events" ? $("#recent-events-title") : $("#events-refresh"))).focus({ preventScroll: true });
  }
}
// The server records the real user header/body offsets before clipping the
// diagnostic transcript. Use them only when nothing between the initial
// system header and that user header could be a different rendered role.
function inspectorStoredSystemEnd(text, span, lastUserOffset) {
  const systemHeader="[system]\n", userHeader="[user]\n", separator="\n\n";
  if (!text?.startsWith(systemHeader)) return 0;
  const offset=span ? span[0]-userHeader.length : lastUserOffset;
  if (!Number.isSafeInteger(offset) || offset<=systemHeader.length) return 0;
  const user=byteMap(text)(offset);
  if (new TextEncoder().encode(text.slice(0,user)).length!==offset || !text.startsWith(userHeader,user)) return 0;
  const end=user-separator.length;
  if (text.slice(end,user)!==separator || end<=systemHeader.length ||
      text.slice(systemHeader.length,end).includes(separator+"[")) return 0;
  return end;
}

function inspectorSingleSystem(end) {
  return end ? [{start:0,body:"[system]\n".length,end}] : [];
}

// Saved provider JSON, when complete, is an independent source of the wire
// boundary. A role-looking line inside a prompt is not evidence of a role.
function inspectorSystemPrefix(insp) {
  const wire=insp.masked_request;
  if (!wire) return null;
  let payload;
  try { payload=JSON.parse(insp.masked_payload_json); }
  catch {
    const end=inspectorStoredSystemEnd(wire,insp.masked_user_span,insp.masked_last_user_offset);
    return end ? {end,blocks:inspectorSingleSystem(end)} : null;
  }
  if (!Array.isArray(payload?.messages)) return null;
  function blocks(value) {
    if (typeof value==="string") return [value];
    if (Array.isArray(value) && value.every(b=>b?.type==="text" && typeof b.text==="string")) return value.map(b=>b.text);
    return null;
  }
  const system=[];
  if (payload.system!=null) {
    const parts=blocks(payload.system);
    if (!parts) return null;
    system.push(...parts.filter(Boolean));
  }
  let sawOther=false;
  for (const message of payload.messages) {
    if (message?.role!=="system") { sawOther=true; continue; }
    if (sawOther) return null;
    const parts=blocks(message.content);
    if (!parts || message.tool_calls?.length) return null;
    if (parts.length) system.push(parts.join("\n"));
  }
  if (!system.some(Boolean)) return null;
  let leading="";
  const rows=system.map(value=>{
    if (leading) leading+="\n\n";
    const start=leading.length;
    leading+="[system]\n";
    const body=leading.length;
    leading+=value;
    return {start,body,end:leading.length};
  });
  return wire===leading || wire.startsWith(leading+"\n\n[") ? {end:leading.length,blocks:rows} : null;
}

// Project the verified wire boundary onto the original only if every
// difference in the complete transcripts is a recorded masking pair.
function inspectorOriginalSystemEnd(insp, wireEnd, items) {
  const text=insp.original_request, wire=insp.masked_request;
  const saved=inspectorStoredSystemEnd(text,insp.user_span,insp.last_user_offset);
  if (saved) return saved;
  if (!wireEnd || !text?.startsWith("[system]\n") || text.endsWith("… [truncated]") || wire.endsWith("… [truncated]")) return 0;
  const pairs=sessionMaskRanges(text,wire,items?.filter(item=>item.original));
  let source=0, target=0, delta=0;
  for (const pair of pairs) {
    if (text.slice(source,pair.start)!==wire.slice(target,pair.otherStart)) return 0;
    if (pair.otherStart < wireEnd && pair.otherEnd > wireEnd) return 0;
    if (pair.otherEnd <= wireEnd) delta+=(pair.end-pair.start)-(pair.otherEnd-pair.otherStart);
    source=pair.end;
    target=pair.otherEnd;
  }
  return text.slice(source)===wire.slice(target) ? wireEnd+delta : 0;
}

function inspectorPreviousRequest(event, traffic) {
  const linked=["explicit","opencode"].includes(event.session_source);
  // A hash of the first user message alone is not a chat identity. Headerless
  // tool continuations also need the previous reply's actual tool-call ID.
  const toolContinuation=event.session_source==="inferred" && event.turn?.step==="tool" && event.turn.id;
  if (!event.session_id || (!linked && !toolContinuation) || event.request_kind!=="completion") return;
  const present=new Map([...(traffic?.events || []),...(traffic?.active || [])].map(e=>[e.id,e]));
  // Start-order IDs are consecutive. When there is a gap the retained
  // snapshots do not prove that this was the immediate predecessor.
  for (let id=event.id-1; present.has(id); id--) {
    const entry=present.get(id);
    if (!entry.session_id && entry.outcome==="in_progress") return;
    if (entry.session_id!==event.session_id) continue;
    if (entry.session_source!==event.session_source) return;
    if (entry.request_kind==="count_tokens" || entry.request_kind==="session_title") continue;
    if (entry.request_kind==="completion" && entry.outcome!=="in_progress" &&
        (linked || entry.turn?.id===event.turn.id)) return entry;
    return;
  }
}

function inspectorRepeatedSystem(current, previous) {
  const a=current.inspector || {}, b=previous.inspector || {};
  if (current.session_source==="inferred") {
    const calls=new Set((b.reply?.parts || []).filter(part=>part.kind==="call" && part.id).map(part=>part.id));
    if (current.turn?.step!=="tool" || !current.turn.id || current.turn.id!==previous.turn?.id ||
        !(a.tool_results || []).some(r=>r.id && !r.id.startsWith("legacy:") &&
          !r.id.endsWith("… [truncated]") && calls.has(r.id))) return {};
  }
  const ap=inspectorSystemProof(a,current.usage?.masked_items),
    bp=inspectorSystemProof(b,previous.usage?.masked_items);
  // Equal flattened text is not enough: an actual second system block and
  // a literal "[system]" line inside the first block can look identical.
  function repeated(side,key) {
    const x=ap[side], y=bp[side];
    return x.length && x.length===y.length && x.every((r,i)=>
      r.start===y[i].start && r.body===y[i].body && r.end===y[i].end &&
      a[key].slice(r.start,r.end)===b[key].slice(y[i].start,y[i].end)) ? x.at(-1).end : 0;
  }
  return {original:repeated("original","original_request"),wire:repeated("wire","masked_request")};
}

// These boundaries come from Transcript::push, not role-looking strings in a
// user's text. Offsets use the original Unicode byte representation.
function inspectorBlocks(text, offsets) {
  if (!Array.isArray(offsets) || !offsets.length || offsets.length>256 || !text) return [];
  const map=byteMap(text), bytes=new TextEncoder().encode(text).length;
  const at=n=>Number.isSafeInteger(n) && n>=0 && n<=bytes && (!n || map(n)!==map(n-1)) ? map(n) : -1;
  const rows=[];
  let start=0;
  for (const pair of offsets) {
    if (!Array.isArray(pair) || pair.length!==2) return [];
    const [b,e]=pair, body=at(b), clipped=e===32769 && text.endsWith("… [truncated]"),
      end=clipped ? text.length-"… [truncated]".length : at(e);
    if (body<=start || end<body || (rows.length && text.slice(start-2,start)!=="\n\n")) return [];
    const header=text.slice(start,body);
    if (!/^\[(system|developer|assistant|user|tool|function)\]\n$/.test(header)) return [];
    rows.push({start,body,end,header,clipped});
    if (clipped) break;
    start=end+2;
  }
  return rows;
}

// Old rows have no block map. Reconstruct only simple text messages if the
// complete structured wire payload reproduces the saved transcript verbatim.
function inspectorLegacyBlocks(insp, text) {
  if (!text || text!==insp.masked_request || text.endsWith("… [truncated]")) return [];
  let p;
  try { p=JSON.parse(insp.masked_payload_json); } catch { return []; }
  if (!p || typeof p!=="object") return [];
  const rows=[];
  let end=0;
  function add(role,str) {
    if (rows.length>=256 || typeof str!=="string" || !["system","developer","assistant","user","tool","function"].includes(role)) return false;
    const start=rows.length ? end+2 : 0, header="["+role+"]\n", body=start+header.length;
    if ((start && text.slice(end,start)!=="\n\n") || !text.startsWith(header,start) || !text.startsWith(str,body)) return false;
    end=body+str.length; rows.push({start,body,end,header}); return true;
  }
  function parts(v) {
    if (typeof v==="string") return [v];
    if (!Array.isArray(v) || !v.every(x=>["text","input_text","output_text"].includes(x?.type) && typeof x.text==="string")) return null;
    return v.map(x=>x.text);
  }
  const system=parts(p.system ?? p.instructions ?? []);
  if (!system || !system.filter(Boolean).every(x=>add("system",x))) return [];
  const messages=p.messages ?? (typeof p.input==="string" ? [{role:"user",content:p.input}] : p.input);
  if (!Array.isArray(messages)) return [];
  for (const m of messages) {
    if (!m || m.tool_calls || (m.type && m.type!=="message")) return [];
    const body=parts(m.content);
    if (!body || (body.length && !add(m.role,body.join("\n")))) return [];
  }
  return end===text.length ? rows : [];
}

function inspectorLeadingSystem(text, rows) {
  const next=rows.findIndex(block=>block.header!=="[system]\n");
  const system=next<0 ? rows : rows.slice(0,next);
  if (!system.length || system.some(block=>block.clipped) || !system.some(block=>block.end>block.body)) return [];
  // Never infer the end of the system prompt from arbitrary rendered text.
  // A clipped tail of another known role is safe; a clipped system is not.
  if (next>=0 && rows.slice(next).some(block=>block.header==="[system]\n")) return [];
  if (next<0 && (system.at(-1).end!==text.length || text.endsWith("… [truncated]"))) return [];
  return system;
}

function inspectorSystemProof(insp, items) {
  function rows(text, offsets) {
    if (offsets?.length) return inspectorLeadingSystem(text,inspectorBlocks(text,offsets));
    const legacy=inspectorLegacyBlocks(insp,text);
    return legacy.length ? inspectorLeadingSystem(text,legacy) : undefined;
  }
  const wire=rows(insp.masked_request,insp.masked_blocks) ?? inspectorSystemPrefix(insp)?.blocks ?? [];
  const original=rows(insp.original_request,insp.original_blocks) ??
    inspectorSingleSystem(wire.length===1 ? inspectorOriginalSystemEnd(insp,wire[0].end,items) :
      inspectorStoredSystemEnd(insp.original_request,insp.user_span,insp.last_user_offset));
  return {original,wire};
}

function inspectorRequestFolds(current,previous) {
  if (!current.session_id || current.session_id!==previous.session_id || current.session_source!==previous.session_source ||
      !["explicit","opencode","inferred"].includes(current.session_source) ||
      current.request_kind!=="completion" || previous.request_kind!=="completion" ||
      previous.outcome==="in_progress" || !(previous.id<current.id)) return {};
  const repeated=inspectorRepeatedSystem(current,previous);
  // Missing keys means the inferred-session linkage itself was not verified.
  if (!Object.hasOwn(repeated,"original")) return {};
  const system=end=>end ? [{start:0,end}] : [];
  return {original:system(repeated.original),wire:system(repeated.wire)};
}

// The two snapshots have separate byte limits. A suffix that the client typed
// is not a clipping notice if the stored bounds prove it is part of the text.
function inspectorPreviewClipped(text, blocks) {
  const marker="… [truncated]";
  if (!text?.endsWith(marker)) return false;
  const bytes=new TextEncoder().encode(text.slice(0,-marker.length)).length;
  return bytes>=32765 && bytes<=32768 && blocks?.at(-1)?.[1]!==bytes+new TextEncoder().encode(marker).length;
}

function inspectorFoldPairs(insp, original, wire, items) {
  if (original.length!==1 || wire.length!==1) return [];
  const [left]=original, [right]=wire, a=insp.original_request, b=insp.masked_request;
  if (!a || !b || left.start!==0 || right.start!==0) return [];
  const {original:aa,wire:bb}=inspectorSystemProof(insp,items);
  if (!aa.length || aa.length!==bb.length || aa.at(-1).end!==left.end || bb.at(-1).end!==right.end) return [];
  const known=new Map(), ambiguous=new Set();
  for (const item of items || []) {
    if (typeof item?.original!=="string" || !item.original || typeof item.token!=="string" || !item.token) continue;
    if (known.has(item.token) && known.get(item.token)!==item.original) ambiguous.add(item.token);
    known.set(item.token,item.original);
  }
  // Compare complete corresponding blocks using only known, unambiguous replacements.
  const substitutions=[...known].filter(([token])=>!ambiguous.has(token)).map(([token,original])=>({token,original}));
  const same=aa.every((x,i)=>{
    const y=bb[i], clear=a.slice(x.body,x.end), sent=b.slice(y.body,y.end);
    if (clear===sent) return true;
    let o=0,w=0;
    for (const r of sessionMaskRanges(clear,sent,substitutions)) {
      if (clear.slice(o,r.start)!==sent.slice(w,r.otherStart)) return false;
      o=r.end; w=r.otherEnd;
    }
    return clear.slice(o)===sent.slice(w);
  });
  return same ? [[left,right]] : [];
}

function inspectorComparison(insp,usage,response) {
  let repeated={}, raw=false, links=[];
  const savedOpen=new Map();
  const peerLink=span=>links.find(pair=>pair.includes(span));
  // Keep all highlights intact if a saved mark crosses a fold boundary.
  const renderable=({start,end},marks)=>!marks.some(r=>
    (r.start<start && r.end>start) || (r.start<end && r.end>end));
  const pairs=response ? sessionReplyRanges(insp,usage) : sessionRequestRanges(insp,usage.masked_items);
  const original=pairs.map(r=>({...r,label:response ? "Восстановлено для клиента" : "Скрыто при передаче"}));
  const tokens=pairs.map(r=>({start:r.otherStart,end:r.otherEnd,masked:true,label:"Токен поставщика"}));
  function pane(title,value,ranges,blocks) {
    const pre=h("div",{class:"inspector-pane-content",tabindex:0,"aria-label":tr(title)});
    let currentText;
    const tools=h("div",{class:"inspector-pane-tools"});
    const clipping=h("p",{class:"hint inspector-preview-limit",hidden:true},tr("Сохранённый снимок обрезан"));
    const details=new Map();
    const copyButton=workButton("Копировать",async()=>{await copy(currentText);toast(tr("Скопировано"));},"small ghost");
    tools.append(copyButton);
    function render(text,marks,spans=[],clipped=false) {
      currentText=text;
      clipping.hidden=response || !clipped;
      details.clear();
      copyButton.disabled=!text;
      const nodes=[]; let at=0;
      for (const span of spans || []) {
        const {start,end}=span;
        if (!renderable(span,marks)) continue;
        if (start>at) nodes.push(markedDialogue(text.slice(at,start),marks,at));
        const detail=h("details",{class:"inspector-system-prompt"},
          h("summary",{},tr("Системный промпт не изменился")),
          h("div",{},markedDialogue(text.slice(start,end),marks,start)));
        detail.open=savedOpen.get(span)===true;
        details.set(span,detail);
        // Summary activation (including Enter and Space) is synchronous. Do
        // not use the asynchronously delivered toggle event to mirror state.
        detail.firstElementChild.addEventListener("click",event=>{
          const pair=peerLink(span);
          if (!pair || event.defaultPrevented) return;
          event.preventDefault();
          const open=!detail.open;
          for (const [i,member] of pair.entries()) {
            savedOpen.set(member,open);
            const view=(i===0 ? left : right).details.get(member);
            if (view && view.open!==open) view.open=open;
          }
        });
        detail.addEventListener("toggle",()=>{
          if (details.get(span)===detail && detail.isConnected) savedOpen.set(span,detail.open);
        });
        nodes.push(detail);
        at=end;
      }
      if (text && at<text.length) nodes.push(markedDialogue(text.slice(at),marks,at));
      pre.replaceChildren(...(text ? nodes : [tr("Нет данных")]));
    }
    render(value,ranges,[],inspectorPreviewClipped(value,blocks));
    return {pre,tools,render,details,section:h("section",{class:"inspector-pane"},
      h("div",{class:"inspector-pane-head"},h("span",{},tr(title)),tools),clipping,pre)};
  }
  const left=response ? pane("Ответ поставщика",insp.raw_response,tokens) : pane("Исходный запрос",insp.original_request,original,insp.original_blocks);
  const right=response ? pane("Возвращено клиенту",insp.restored_response,original) : pane("Отправлено поставщику",insp.masked_request,tokens,insp.masked_blocks);
  const sync=h("input",{type:"checkbox",checked:localStorage.getItem("inspector-sync-scroll")!=="off"});
  const expected=new WeakMap();
  function align(from,to) {
    const distance=from.scrollHeight-from.clientHeight;
    if (!sync.checked || sync.disabled || distance<=0) return;
    to.scrollTop=(to.scrollHeight-to.clientHeight)*from.scrollTop/distance;
    expected.set(to,to.scrollTop);
  }
  for (const [from,to] of [[left.pre,right.pre],[right.pre,left.pre]]) {
    from.addEventListener("scroll",()=>{
      const target=expected.get(from);
      expected.delete(from);
      if (target==null || Math.abs(from.scrollTop-target)>1) align(from,to);
    },{passive:true});
  }
  sync.onchange=()=>{localStorage.setItem("inspector-sync-scroll",sync.checked?"on":"off");align(left.pre,right.pre);};
  const missing=!(response ? insp.raw_response && insp.restored_response : insp.original_request && insp.masked_request);
  sync.disabled=missing;
  const clear=response ? insp.restored_response : insp.original_request, wire=response ? insp.raw_response : insp.masked_request;
  const last=pairs.at(-1);
  const incomplete=!missing && clear.slice(last?.end || 0)!==wire.slice(last?.otherEnd || 0);
  const caption=incomplete ? tr(pairs.length ? "В сохранённом тексте удалось сопоставить только часть замен." : "Для подсветки нужны сведения о заменах из этого события.") :
    !pairs.length ? tr("Сохранённые тексты совпадают.") : tr(response ? "Подчёркнуты токены и восстановленные значения." : "Подчёркнуты скрытые значения и их токены.");
  const leftClipped=!response && inspectorPreviewClipped(insp.original_request,insp.original_blocks);
  const rightClipped=!response && inspectorPreviewClipped(insp.masked_request,insp.masked_blocks);
  const note=(leftClipped || rightClipped) ? h("p",{class:"hint inspector-preview-note"},tr("У каждого снимка свой предел в 32 КиБ. После подстановок они могут обрываться в разных местах. Копируется сохранённый снимок.")) : null;
  const explanation=h("span",{class:"hint"},caption);
  explanation.hidden=missing;
  if (!response && insp.masked_payload_json) {
    const toggle=h("button",{type:"button",class:"small secondary","aria-pressed":"false",onclick:()=>{
      raw=!raw;
      toggle.setAttribute("aria-pressed",String(raw)); toggle.textContent=tr(raw?"Текст":"JSON");
      // Snapshot the current native state before switching views. The
      // outgoing toggle event may not have fired yet.
      if (raw) for (const [span,detail] of right.details) savedOpen.set(span,detail.open);
      right.render(raw ? insp.masked_payload_json : insp.masked_request,raw ? [] : tokens,raw ? [] : repeated.wire,
        raw ? inspectorPreviewClipped(insp.masked_payload_json) : rightClipped);
      sync.disabled=missing || raw;
      explanation.hidden=raw || missing;
      if (!raw) align(left.pre,right.pre);
    }},"JSON");
    right.tools.prepend(toggle);
  }
  const options=h("div",{class:"comparison-options"},explanation,h("label",{class:"check"},sync,tr("Синхронная прокрутка")));
  const linkNote=h("p",{class:"hint inspector-preview-note",hidden:true},
    tr("Системные промпты раскрываются вместе только при подтверждённом соответствии."));
  const el=h("div",{class:"inspector-comparison"},options,note,linkNote,h("div",{class:"inspector-panes"},left.section,right.section));
  function applyFolds(folds) {
    if (!folds.original?.length && !folds.wire?.length) return;
    function apply() {
      repeated=folds;
      if (repeated.original?.length) left.render(insp.original_request,original,repeated.original,leftClipped);
      if (!raw && repeated.wire?.length) right.render(insp.masked_request,tokens,repeated.wire,rightClipped);
      // Filter both ends on actual renderability so a crossing highlight can
      // still veto a fold and never create a clickable phantom counterpart.
      links=inspectorFoldPairs(insp,repeated.original || [],repeated.wire || [],usage.masked_items)
        .filter(([l,r])=>left.details.has(l) && renderable(r,tokens));
      linkNote.hidden=!left.details.size && !right.details.size && !links.length;
    }
    const activeSelection=window.getSelection();
    if ([left.pre,right.pre].some(p=>p.scrollTop || p.contains(document.activeElement) ||
        (!activeSelection?.isCollapsed && p.contains(activeSelection?.anchorNode)))) {
      // Do not shift text under someone who started reading/scrolling before
      // the predecessor arrived. Never suppress the action permanently.
      const button=workButton("Свернуть системный промпт",()=>{
        apply(); button.remove(); (el.querySelector("details summary") || left.pre).focus();
      },"small secondary");
      options.append(button);
    } else apply();
  }
  return {el,applyFolds};
}

let inspectorGeneration=0;
function requestErrorBanner(ev) {
  if (isStopPhraseBlock(ev)) {
    const name = ev.stop_phrase?.rule_name;
    return h("div", { class: "event-error-banner stop-phrase-banner" },
      h("strong", {}, tr("Заблокирован стоп-фразой")),
      h("p", {}, name ? tr("Запрос заблокирован политикой «{{0}}» и не был отправлен модели.", [name]) :
        tr("Запрос заблокирован стоп-фразой и не был отправлен модели. Название политики не сохранено.")));
  }
  return ev.error ? h("div", { class: "event-error-banner" },
    h("strong", {}, ev.error.kind), h("p", {}, ev.error.message)) : null;
}
async function openInspector(id, initialTab = null, target = null) {
  const generation=++inspectorGeneration;
  const existing=$("#inspector-dialog"), wasOpen=existing.open;
  try {
    const ev = await api("/api/v1/ui/events/" + id),
      insp = ev.inspector || {},
      dlg = $("#inspector-dialog");
    if (generation!==inspectorGeneration || (wasOpen && !existing.open) || String(ev.id)!==String(id)) return;
    const nav = h("div", { class: "section-tabs inspector-tabs" }),
      body = h("div", { class: "inspector-body" });
    let previousSystem;
    const tabs = {
      review: () => {
        const reasons = ev.review_reasons || [], nodes = [];
        const titles = reviewReasonLabels;
        for (const reason of reasons) {
          const tokens = reason.code === "unknown_restore_token" ? ev.usage?.unknown_tokens : reason.code === "restore_access_denied" ? ev.usage?.denied_tokens : null;
          nodes.push(h("article", { class: "panel review-card", tabindex:-1,"data-review-reason":reason.code }, h("strong", {}, tr(titles[reason.code] || reason.code)),
            h("p", {}, tr("Значений: {{0}}", [reason.count]), " · ", tr(reason.state === "resolved" ? "Проверка закрыта" : "Требует проверки")),
            reason.code === "legacy_uncertain" ? h("p", { class: "hint" }, tr("Старая версия сохранила число спорных решений, но не их связи с этим событием.")) : null,
            tokens?.length ? h("p", { class: "mono" }, tokens.join(" · ")) : null,
            reason.code === "restore_access_denied" ? h("p", { class: "hint" }, tr("Токен найден, но текущий пользователь не имеет доступа к его области. Проверьте настройки доступа; это не спорная оценка детектора.")) : null,
            reason.code === "unknown_restore_token" ? h("p", { class: "hint" }, tr("Для токена нет соответствия в Vault. Проверьте исходную сессию, хранилище и ответ поставщика.")) : null,
            reason.keys?.length ? h("button", { class: "secondary", onclick: () => { dlg.close(); showReview(reason.keys, reason.state === "resolved" ? "history" : "pending"); } }, tr("Открыть связанные решения")) : null));
        }
        for (const [index,reference] of (ev.usage?.review_items || []).entries()) nodes.push(h("div", { class: "review-card", tabindex:-1, "data-ref-index":index },
          h("code", {}, reference.value), h("p", {}, `${kindLabel(reference.kind)} · ${tr("Оценка детектора")}: ${(reference.probability * 100).toFixed(1)}%`),
          h("p", { class: "hint" }, tr(reference.applied === "mask" ? "В этом запросе значение замаскировано по политике." : "В этом запросе значение осталось в тексте.")),
          h("blockquote", { class: "candidate-fragment" }, candidateExcerpt(reference.context, reference.value, reference.context_span))));
        const error = requestErrorBanner(ev);
        if (error) nodes.push(error);
        body.replaceChildren(...(nodes.length ? nodes : [h("p", { class: "hint" }, tr("Причин для проверки не зарегистрировано"))]));
      },
      request: () => {
        if (isStopPhraseBlock(ev)) { body.replaceChildren(requestErrorBanner(ev)); return; }
        const previous=inspectorPreviousRequest(ev,dashboard?.traffic), usage=ev.usage || {};
        const view=inspectorComparison(insp,usage,false);
        body.replaceChildren(view.el);
        if (!previous || !(insp.original_request || insp.masked_request)) return;
        previousSystem ??= api("/api/v1/ui/events/" + previous.id).then(detail=>
          detail.id===previous.id && detail.session_id===ev.session_id &&
          detail.session_source===ev.session_source && detail.request_kind==="completion" &&
          detail.outcome===previous.outcome ? inspectorRequestFolds(ev,detail) : {}).catch(()=>({}));
        previousSystem.then(repeated=>{
          if (generation===inspectorGeneration && dlg.open && view.el.isConnected) view.applyFolds(repeated);
        });
      },
      images: () => body.replaceChildren(ocrAttachmentCards(insp.images,ev) ||
        h("p",{class:"hint"},tr("Данные об обработке изображения отсутствуют"))),
      response: () => body.replaceChildren(isStopPhraseBlock(ev) ? requestErrorBanner(ev) : inspectorComparison(insp,ev.usage || {},true).el),
      replacements: () => {
        const items = ev.usage?.masked_items || [];
        body.replaceChildren(
          h(
            "p",
            { class: "hint" },
            tr("Замены: {{0}} · Повторно из истории: {{1}}", [
              number(ev.usage?.replacements),
              number(ev.usage?.cached_replacements),
            ]),
          ),
          items.length
            ? h(
                "div",
                { class: "table-wrap" },
                h(
                  "table",
                  {},
                  h(
                    "thead",
                    {},
                    h(
                      "tr",
                      {},
                      ...["Токен", "Исходное значение", "Тип", "Основание"].map(
                        (t) => h("th", {}, tr(t)),
                      ),
                    ),
                  ),
                  h(
                    "tbody",
                    {},
                    ...items.map((it, itemIndex) =>
                      h(
                        "tr",
                        {},
                        h("td", { class: "mono" }, it.token),
                        h("td", { class: "mono" }, it.original),
                        h("td", {}, kindBadge(it.kind)),
                        h(
                          "td",
                          {},
                          h(
                            "div",
                            {},
                            it.recognizer || tr("Источник не сохранён"),
                          ),
                          h(
                            "small",
                            { class: "hint" },
                            it.origin?.type === "rule"
                              ? tr("Правило {{0}} · {{1}}", [
                                  it.origin.id,
                                  it.origin.scope,
                                ])
                              : it.from_cache
                                ? tr("Кэш истории диалога")
                                : (it.evidence || [])
                                    .map((x) => x.source)
                                    .join(", "),
                          ),
                          it.probability == null
                            ? null
                            : h(
                                "small",
                                { class: "hint" },
                                " p=" + it.probability.toFixed(2),
                              ),
                          h("button", {class:"text-button",disabled:it.protected||it.from_cache||it.origin?.type!=="builtin",
                            onclick:()=>queueEventReview(ev.id,itemIndex,dlg)},tr("Проверить это решение")),
                        ),
                      ),
                    ),
                  ),
                ),
              )
            : h("div", { class: "empty-state" }, tr("Замен нет")),
        );
      },
      diagnostics: () =>
        body.replaceChildren(
          h(
            "dl",
            { class: "diagnostic-grid" },
            ...[
              ["Состояние", outcomeLabel(ev)],
              ["HTTP", ev.status || ev.error?.status || "—"],
              [
                "Операция",
                ev.request_kind === "session_title" ? tr("Название сессии OpenCode") :
                  ev.request_kind === "count_tokens" ? tr("Подсчёт токенов") : tr("Генерация"),
              ],
              ["Сессия", ev.session_id || "—"],
              ["Связь", ev.session_source || "—"],
              ["Kaponir", `${(proxyUs(ev) / 1000).toFixed(2)} ${tr("мс")}`],
              [
                "Поставщик",
                `${((ev.timings?.upstream_us || 0) / 1000).toFixed(0)} ${tr("мс")}`,
              ],
              ["Токены LLM", number(ev.usage?.total_tokens)],
              ...(ev.stop_phrase ? [
                ["Стоп-фразы", tr(ev.stop_phrase.action === "deny" ? "Блокировать запрос" : "Только записать")],
                ...(ev.stop_phrase.action !== "deny" && ev.stop_phrase.rule_name ? [["Название правила", ev.stop_phrase.rule_name]] : []),
                ["Место срабатывания", tr(({system:"Системный текст", message:"Сообщение", tool:"Текст инструмента"})[ev.stop_phrase.field] || "Состояние неизвестно")],
                ["ID правила", ev.stop_phrase.rule_id], ["Версия политики", ev.stop_phrase.revision],
              ] : []),
              ["Попытки", (ev.attempts || []).join(" → ") || "—"],
            ].flatMap(([k, v]) => [h("dt", {}, tr(k)), h("dd", {}, v)]),
          ),
          requestErrorBanner(ev) || h("p", { class: "hint" }, tr("Ошибок не зарегистрировано")),
        ),
    };
    function select(key) {
      for (const b of nav.children)
        b.setAttribute("aria-pressed", String(b.dataset.key === key));
      tabs[key]();
    }
    for (const [key, label] of [
      ["request", "Запрос"],
      ["response", "Ответ"],
      ...(insp.images || initialTab === "images" ? [["images","Изображения"]] : []),
      ["replacements", "Замены"],
      ["review", "Проверка"],
      ["diagnostics", "Диагностика"],
    ])
      nav.append(
        h("button", { "data-key": key, onclick: () => select(key) }, tr(label)),
      );
    dlg.replaceChildren(
      h(
        "div",
        { class: "inspector-shell" },
        h(
          "div",
          { class: "inspector-header" },
          h(
            "div",
            {},
            h(
              "h3",
              {},
              tr("Запрос {{0}}", [ev.id]) + " · " + (ev.model || ev.provider),
            ),
            h(
              "p",
              {},
              time(ev.started_at_ms || ev.time_ms) + " · " + outcomeLabel(ev),
            ),
          ),
          h(
            "button",
            {
              class: "icon-button",
              "aria-label": tr("Закрыть"),
              onclick: () => dlg.close(),
            },
            "×",
          ),
        ),
        nav,
        body,
      ),
    );
    select(isStopPhraseBlock(ev) ? "diagnostics" : initialTab || (hasIssue(ev) ? "review" : "request"));
    if (!dlg.open) dlg.showModal();
    const record=Number.isInteger(target) ? body.querySelector('[data-ref-index="'+target+'"]') :
      [...body.querySelectorAll("[data-review-reason]")].find(node=>node.dataset.reviewReason===target);
    if (record) {
      record.focus({preventScroll:true});
      record.scrollIntoView({block:"center"});
    }
  } catch (e) {
    if (generation===inspectorGeneration) fail(e);
  }
}
window.openInspector = openInspector;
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
  const control = focused?.matches("#overview-error-filter, #traffic-chart button, #traffic-table, #traffic-table button") ? focused.id : null;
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

  $("#updated-at").textContent = tr("Обновлено {{0}}", [time(Date.now())]);
}
function setConnected(online) {
  const state = $("#connection-state");
  state.classList.toggle("offline", !online);
  state.title = state.querySelector("span").textContent = tr(online ? "Прокси доступен" : "Нет соединения");
}
async function loadDashboard() {
  if (dashboardPending) return;
  dashboardPending = true;
  try {
    const [metrics] = await Promise.all([api("/api/v1/ui/metrics"), loadInfo()]);
    dashboard = metrics;
    setConnected(true);
    $("#connection-error").hidden = true;
    renderDashboard();
  } catch (e) {
    setConnected(false);
    $("#connection-error").hidden = false;
    $("#connection-error").textContent = tr(
      "Не удалось обновить данные. Показанные ранее значения могут быть устаревшими.",
    );
    throw e;
  } finally {
    dashboardPending = false;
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
  if (rulesView === "list") return loadRules().catch(fail);
  if (rulesView === "packs") return loadPackCatalog();
  if (rulesView === "audit") return loadAudit().catch(fail);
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
  const data = await api("/api/v1/ui/rules/audit");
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
      "aria-label": tr("Выбрать ") + rulePattern(item.rule)[1],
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
    const value = rulePattern(item.rule)[1];
    const editableRule = item.scope !== "memory" && info.editable;
    return h(
      "tr",
      {dataset:{auditEntry:item.scope + ":" + item.index}, onclick:editableRule ? editRuleOnRowClick : null},
      h("td", {}, checkbox),
      h(
        "td",
        { class: "mono" },
        editableRule ? ruleEditButton(value, () => openRuleEditor(item.scope, {...item, fromAudit:true}), value) : value,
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
        onclick:() => confirmRuleDelete(item, item.index, rulePattern(item.rule)[1], true),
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
const W = {
  step: 0,
  mode: "proxy",
  domains: "",
  projects: "",
  plan: null,
  busy: false,
};
function captureWizard() {
  const selected = $('input[name="setup-mode"]:checked');
  if (selected) W.mode = selected.value;
  if ($("#setup-domains")) W.domains = $("#setup-domains").value;
  if ($("#setup-projects")) W.projects = $("#setup-projects").value;
}
function setupAnswers() {
  return {
    domains: W.domains.split(/[\s,;]+/).filter(Boolean),
    projects: W.projects
      .split(/\n/)
      .map((x) => x.trim())
      .filter(Boolean),
  };
}
function renderWizard() {
  $("#wizard-progress").replaceChildren(
    ...["Как использовать", "Ваши данные", "Проверка"].map((label, i) =>
      h(
        "span",
        { class: "wizard-step" + (i <= W.step ? " active" : "") },
        `0${i + 1} · ` + tr(label),
      ),
    ),
  );
  const body = $("#wizard-body");
  $("#wizard-back").hidden = W.step === 0;
  $("#wizard-next").textContent = tr(
    W.step === 2 ? "Применить настройки" : "Продолжить",
  );
  $("#wizard-next").disabled = W.busy || (W.step === 2 && !info.editable);
  if (W.step === 0)
    body.replaceChildren(
      h("span", { class: "eyebrow" }, tr("ШАГ 1 ИЗ 3")),
      h("h2", {}, tr("Как вы будете использовать Kaponir?")),
      h(
        "p",
        {},
        tr(
          "Это поможет выбрать инструкции. Все инструменты останутся доступны.",
        ),
      ),
      h(
        "div",
        { class: "choice-grid" },
        ...[
          [
            "proxy",
            "Через API-прокси",
            "Автоматическая защита приложений и агентов",
          ],
          [
            "manual",
            "Через чат в браузере",
            "Подготовка текста и восстановление ответа",
          ],
        ].map(([value, title, desc]) => {
          const radio = h("input", {
            class: "sr-only",
            type: "radio",
            name: "setup-mode",
            value,
          });
          radio.checked = W.mode === value;
          return h(
            "label",
            { class: "choice" },
            radio,
            h(
              "span",
              { class: "choice-top" },
              h(
                "span",
                { class: "choice-icon" },
                icon(value === "proxy" ? "plug" : "flask"),
              ),
              icon("check"),
            ),
            h("strong", {}, tr(title)),
            h("span", {}, tr(desc)),
          );
        }),
      ),
    );
  if (W.step === 1) {
    body.replaceChildren(
      h("span", { class: "eyebrow" }, tr("ШАГ 2 ИЗ 3")),
      h("h2", {}, tr("Что важно скрывать у вас?")),
      h(
        "p",
        {},
        tr(
          "Базовые детекторы уже включены. Добавьте известные вам корпоративные значения или оставьте поля пустыми.",
        ),
      ),
      h(
        "label",
        {},
        tr("Внутренние домены"),
        h("input", {
          id: "setup-domains",
          placeholder: "corp.example, internal.example",
          value: W.domains,
          spellcheck: "false",
        }),
      ),
      h(
        "label",
        {},
        tr("Конфиденциальные названия проектов"),
        h(
          "textarea",
          {
            id: "setup-projects",
            placeholder: tr("Одно название на строку"),
            spellcheck: "false",
          },
          W.projects,
        ),
      ),
      h(
        "p",
        { class: "hint" },
        tr(
          "Укажите только конфиденциальные названия. Эти значения будут маскироваться во всех текстах по точному совпадению.",
        ),
      ),
    );
  }
  if (W.step === 2) {
    body.replaceChildren(
      h("span", { class: "eyebrow" }, tr("ШАГ 3 ИЗ 3")),
      h("h2", {}, tr("Проверьте перед сохранением")),
      h(
        "p",
        {},
        tr(
          "Добавим только личные MASK-правила. Существующие настройки сохранятся, внешние модели не подключаются.",
        ),
      ),
      h(
        "div",
        { class: "wizard-preview" },
        h("strong", {}, tr("Домены: {{0}}", [W.plan?.domains.length || 0])),
        h("p", {}, W.plan?.domains.join(", ") || tr("Не добавляются")),
        h("strong", {}, tr("Проекты: {{0}}", [W.plan?.rules.length || 0])),
        h(
          "p",
          {},
          W.plan?.rules.map((r) => r.value).join(", ") || tr("Не добавляются"),
        ),
      ),
    );
    if (!info.editable)
      body.append(
        h(
          "p",
          { class: "err" },
          tr(
            "Этот сервер не управляет правилами (запущен без каталога правил).",
          ),
        ),
      );
  }
}
$("#wizard-back").addEventListener("click", () => {
  captureWizard();
  W.step = Math.max(0, W.step - 1);
  renderWizard();
});
$("#wizard-skip").addEventListener("click", () => {
  captureWizard();
  showTab("overview");
});
$("#setup-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  if (W.busy) return;
  captureWizard();
  W.busy = true;
  $("#wizard-next").disabled = true;
  try {
    if (W.step === 0) W.step = 1;
    else if (W.step === 1) {
      const result = await api("/api/v1/ui/setup", {
        method: "POST",
        body: setupAnswers(),
      });
      W.plan = result.plan;
      W.step = 2;
    } else {
      await api("/api/v1/ui/setup", {
        method: "POST",
        body: { ...setupAnswers(), apply: true },
      });
      await loadInfo();
      toast(tr("Настройки применены"));
      W.step = 0;
      showTab(W.mode === "manual" ? "mask" : "connect");
      return;
    }
    renderWizard();
  } catch (error) {
    fail(error);
  } finally {
    W.busy = false;
    $("#wizard-next").disabled = W.step === 2 && !info.editable;
  }
});

const systemPromptPath = "/api/v1/ui/system-prompt";
const systemPromptInput = $("#system-prompt");
const systemPromptSave = $("#system-prompt-save");
const systemPromptExample = $("#system-prompt-example");
const systemPromptStatus = $("#system-prompt-status");
let savedSystemPrompt;

async function loadSystemPrompt() {
  const saved = savedSystemPrompt;
  const { prompt } = await api(systemPromptPath);
  if (saved !== savedSystemPrompt || (saved !== undefined && systemPromptInput.value !== saved)) return;
  systemPromptInput.value = prompt;
  savedSystemPrompt = systemPromptInput.value;
  if (saved === undefined) {
    systemPromptInput.disabled = systemPromptSave.disabled = systemPromptExample.disabled = false;
  }
}

systemPromptExample.addEventListener("click", () => {
  const prefix = info.prefix || "ANON";
  const example = [
    `For \`${prefix}_AMOUNT_*\` calculations, run Python immediately via \`bash\` or \`shell\`.`,
    "Pass tokens unchanged as separate quoted arguments. Kaponir restores values before execution.",
    "Avoid environment variables and `$((…))`. Use `Decimal` and print only the result.",
  ].join(" ");
  const current = systemPromptInput.value.trimEnd();
  if (!current.includes(example)) systemPromptInput.value = current ? current + "\n\n" + example : example;
  systemPromptStatus.textContent = "";
  systemPromptInput.focus();
});

$("#system-prompt-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  if (systemPromptSave.disabled) return;
  const draft = systemPromptInput.value;
  const prompt = draft.trim() ? draft : "";
  systemPromptSave.disabled = true;
  systemPromptStatus.textContent = "";
  try {
    await api(systemPromptPath, { method: "PUT", body: { prompt } });
    if (systemPromptInput.value === draft) systemPromptInput.value = prompt;
    savedSystemPrompt = prompt;
    systemPromptStatus.textContent = tr("Настройки сохранены");
  } catch (error) {
    systemPromptStatus.textContent = error.message;
  } finally {
    systemPromptSave.disabled = false;
  }
});

Object.assign(TABS, {
  overview: loadDashboard,
  events: loadDashboard,
  connect: renderConnection,
  settings: () => {},
  proxy: renderSettings,
  setup: renderWizard,
  analysis: loadAnalysis,
  rules: () => showRulesView(rulesView),
});
for (const input of $("#language-switch").querySelectorAll("input"))
  input.checked = input.value === I18N.language;
$("#language-switch").addEventListener("change", async (e) => {
  await window.uiReady;
  if (!e.target.checked) return;
  captureWizard();
  I18N.setLanguage(e.target.value);
  relocalizeConstants();
  localizeReviewKinds();
  I18N.apply();
  CommunityUpdates.render();
  refreshFilePickers();
  renderAdhoc();
  renderMask();
  renderDiscover();
  syncRuleForm();
  if (LearningUI.analysis) renderLearningForms();
  renderLearningWidget();
  if (typeof renderReview === "function") renderReview(true);
  if (WORKER.data) renderWorker();
  await loadInfo().catch(fail);
  showTab(location.hash.slice(1) || "overview", false);
});
// The same versioned JSON is accepted by `kaponir config import`.
function exportedStopPhraseNotice(count) {
  return Number.isSafeInteger(count) && count > 0
    ? " · " + tr("Стоп-фразы не перенесены: {{0}}", [count])
    : "";
}
$("#config-export").addEventListener("click", async () => {
  const button = $("#config-export");
  button.disabled = true;
  try {
    const { data: bundle, headers } = await api("/api/v1/ui/config/export", {
      method: "POST", withHeaders: true,
      body: { include_secrets: $("#config-secrets").checked },
    });
    const omitted = Number(headers.get("x-kaponir-stop-phrases-omitted") ?? bundle.stop_phrase_rules_omitted);
    const text = JSON.stringify(bundle, null, 2);
    $("#config-json").value = text;
    downloadJson(text, "kaponir-settings.json");
    $("#config-status").textContent = tr("Настройки экспортированы") + exportedStopPhraseNotice(omitted);
  } catch (e) {
    $("#config-status").textContent = e.message;
    fail(e);
  } finally {
    button.disabled = false;
  }
});
function previewSettingsImport() {
  const status=$("#config-status");
  try {
    const bundle=JSON.parse($("#config-json").value);
    if(bundle.format!=="kaponir-settings" || !bundle.config || !bundle.rules || !bundle.providers){status.textContent="";return;}
    const collections=Object.entries(bundle.rules).map(([scope,rules])=>scopeLabel(scope)+" · "+(rules.rule||[]).length);
    const connections=bundle.providers.connections || [];
    status.textContent=tr("Импорт заменит настройки установки, правила и подключения")+" · "+collections.join(" / ")+" · "+tr("Подключения · {{0}}",[connections.length]) + exportedStopPhraseNotice(bundle.stop_phrase_rules_omitted);
  }catch{status.textContent="";}
}
$("#config-json").addEventListener("input",previewSettingsImport);
$("#config-file").addEventListener("change", async (e) => {
  const file = e.target.files[0];
  if (!file) return;
  try {
    if (file.size > 1024 * 1024)
      throw new Error(tr("Файл настроек больше 1 МБ"));
    $("#config-json").value = await file.text();
    previewSettingsImport();
  } catch (e) {
    fail(e);
  }
});
$("#config-import").addEventListener("click", async () => {
  const button = $("#config-import");
  button.disabled = true;
  $("#config-status").textContent = "";
  try {
    let bundle;
    try {
      bundle = JSON.parse($("#config-json").value);
    } catch {
      throw new Error(tr("Некорректный JSON настроек"));
    }
    await api("/api/v1/ui/config/import", { method: "POST", body: bundle });
    window.dispatchEvent(new Event("kaponir-settings-imported"));
    await loadInfo();
    await renderSettings();
    $("#config-json").value = "";
    $("#config-file").value = "";
    refreshFilePickers();
    $("#config-status").textContent = tr(
      "Настройки применены. Перезапустите сервер для обновления всех параметров, включая адрес и доступ.",
    ) + " " + tr("Стоп-фразы не входят в файл настроек. Импорт не изменяет локальные стоп-фразы.") + exportedStopPhraseNotice(bundle.stop_phrase_rules_omitted);
  } catch (e) {
    $("#config-status").textContent = e.message;
    fail(e);
  } finally {
    button.disabled = false;
  }
});
