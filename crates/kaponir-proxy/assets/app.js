'use strict';
// Web UI kaponir. Без фреймворков и сборки: файл вшит в бинарник. Данные пользователя попадают
// в DOM только через textContent — никакого innerHTML со значениями.

const $ = (sel, el = document) => el.querySelector(sel);
const datasetAvailable = Boolean($('#tab-dataset'));

// Ручной режим перекрывает системный; auto продолжает следовать настройке ОС.
const themeMedia = matchMedia('(prefers-color-scheme: dark)');
let themeMode = ['auto', 'light', 'dark'].includes(document.documentElement.dataset.themeMode) ? document.documentElement.dataset.themeMode : 'auto';
function applyTheme(mode) {
  themeMode = mode;
  const theme = mode === 'auto' ? (themeMedia.matches ? 'dark' : 'light') : mode;
  document.documentElement.dataset.themeMode = mode;
  document.documentElement.dataset.theme = theme;
  for (const input of document.querySelectorAll('input[name="interface-theme"]')) input.checked = input.value === mode;
  const icon = theme === 'dark' ? 'favicon-dark.svg' : 'favicon.svg';
  const favicon = document.querySelector('link[rel="icon"]');
  if (favicon) favicon.href = icon;
  for (const mark of document.querySelectorAll('.brand-mark')) mark.src = icon;
  window.dispatchEvent(new CustomEvent('kaponir-themechange', { detail: { mode, theme } }));
}
applyTheme(themeMode);
for (const input of document.querySelectorAll('input[name="interface-theme"]')) {
  input.addEventListener('change', () => {
    if (!input.checked) return;
    applyTheme(input.value);
    try { localStorage.setItem('kaponir-theme', input.value); } catch {}
  });
}
themeMedia.addEventListener('change', () => { if (themeMode === 'auto') applyTheme('auto'); });
window.addEventListener('storage', event => {
  if (event.key === 'kaponir-theme' && ['auto', 'light', 'dark'].includes(event.newValue)) applyTheme(event.newValue);
});

function h(tag, attrs, ...children) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v === undefined || v === null || v === false) continue;
    if (k === 'class') el.className = v;
    else if (k === 'text') el.textContent = v;
    else if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else if (k === 'dataset') Object.assign(el.dataset, v);
    else if (k === 'style') {
      for (const declaration of String(v).split(';')) {
        const colon = declaration.indexOf(':');
        if (colon > 0) el.style.setProperty(declaration.slice(0, colon).trim(), declaration.slice(colon + 1).trim());
      }
    }
    else el.setAttribute(k, v === true ? '' : v);
  }
  for (const c of children.flat()) {
    if (c === undefined || c === null || c === false) continue;
    el.append(c instanceof Node ? c : document.createTextNode(String(c)));
  }
  return el;
}

const debounce = (fn, ms) => {
  let t;
  return (...a) => { clearTimeout(t); t = setTimeout(() => fn(...a), ms); };
};

const SCOPE_NAMES = { global: tr("корпоративный"), team: tr("команда"), personal: tr("личный") };
const SCOPE_TITLES = { global: tr("Корпоративные правила"), team: tr("Правила команды"), personal: tr("Личные правила") };
const VERDICTS = { mask: tr("маскировать"), keep: tr("оставить"), uncertain: tr("спорно") };
const MIN_VALUE = 3; // как MIN_KNOWN_LEN в ядре

const KIND_LABELS = {
  PROJ: "Проект",
  SVC: "Сервис",
  HOST: "Сервер / Хост",
  SECRET: "Секрет / Пароль",
  DOM: "Домен",
  SUB: "Поддомен",
  CLIENT: "Клиент",
  PERSON: "Сотрудник / ФИО",
  ORG: "Организация",
  USER: "Учётная запись",
  MODULE: "Модуль",
  EMAIL: "Email",
  PHONE: "Телефон",
  IP: "IP-адрес",
  INN: "ИНН",
  SNILS: "СНИЛС",
  OGRN: "ОГРН",
  BIK: "БИК",
  ACCT: "Банковский счёт",
  PASS: "Паспорт",
  CUSTOM: "Своё правило",
  FNAME: "Имя",
  LNAME: "Фамилия",
  MNAME: "Отчество",
  PATH: "Часть пути",
  AMOUNT: "Финансовое значение",
  ID: "Идентификатор",
};

const KIND_TOOLTIPS = {
  PROJ: "Внутреннее кодовое название проекта или продукта (PROJ)",
  SVC: "Внутренний микросервис, подсистема или API-компонент (SVC)",
  HOST: "Имя сервера, узла инфраструктуры или кластера (HOST)",
  SECRET: "Пароль, API-ключ, токен доступа или секретная строка (SECRET)",
  DOM: "Корпоративный домен или внутренний адрес компании (DOM)",
  SUB: "Поддомен внутри корпоративной доменной зоны (SUB)",
  CLIENT: "Контрагент, заказчик или партнёр (CLIENT)",
  PERSON: "Фамилия, имя или отчество физического лица (PERSON)",
  ORG: "Название компании или юридического лица (ORG)",
  USER: "Логин пользователя или системная учётная запись (USER)",
  MODULE: "Внутренний пакет, библиотека или репозиторий (MODULE)",
  CUSTOM: "Пользовательская категория чувствительных данных (CUSTOM)",
};

const STANDARD_KINDS = Object.keys(KIND_LABELS);

function kindLabel(kind) {
  const k = String(kind || 'CUSTOM').toUpperCase();
  const human = KIND_LABELS[k];
  return human ? `${tr(human)} (${k})` : k;
}

function kindBadge(kind) {
  const k = String(kind || 'CUSTOM').toUpperCase();
  const human = KIND_LABELS[k];
  const tip = KIND_TOOLTIPS[k] ? tr(KIND_TOOLTIPS[k]) : k;
  return h('span', { class: 'kind-badge', title: tip },
    human ? tr(human) : k,
    human ? h('code', { text: k }) : null
  );
}

function defaultScopeForKind(kind) {
  const k = String(kind || '').toUpperCase();
  if (['DOM', 'ORG', 'CLIENT'].includes(k)) return 'global';
  if (['PROJ', 'SVC', 'HOST', 'MODULE', 'PATH', 'SUB'].includes(k)) return 'team';
  return 'personal';
}

window.kindLabel = kindLabel;
window.kindBadge = kindBadge;
window.defaultScopeForKind = defaultScopeForKind;

// ---------- API ----------

let token = sessionStorage.getItem('kaponir-token') || '';
let authWaiters = null;
let authCancelled = false;

function askToken() {
  if (authCancelled) return Promise.reject(new Error(tr("Токен доступа не введён")));
  if (!authWaiters) {
    authWaiters = [];
    const dlg = $('#auth');
    dlg.showModal();
    $('#auth-token').focus();
  }
  return new Promise((resolve, reject) => authWaiters.push({resolve, reject}));
}

$('#auth-form').addEventListener('submit', () => {
  token = $('#auth-token').value.trim();
  sessionStorage.setItem('kaponir-token', token);
  const w = authWaiters || [];
  authWaiters = null;
  w.forEach((r) => r.resolve());
});

$('#auth').addEventListener('cancel', () => {
  authCancelled = true;
  const waiters = authWaiters || []; authWaiters = null;
  waiters.forEach(w => w.reject(new Error(tr('Токен доступа не введён'))));
});
for (const button of [$('#access-settings'), $('#proxy-access')]) button.addEventListener('click', async () => {
  authCancelled = false;
  try { await askToken(); await loadInfo(); showTab(location.hash.slice(1) || 'overview'); }
  catch (error) { fail(error); }
});

// Only explicitly registered navigation reads participate. Never cancel writes,
// uploads, exports or jobs when the user leaves a screen.
const panelReads = new Map();
let writeVersion = 0;
function cancelPanelRead(key) {
  panelReads.get(key)?.controller.abort();
  panelReads.delete(key);
}
function panelRead(path, key = path, shared = false) {
  const prior = panelReads.get(key);
  if (prior?.path === path && prior.version === writeVersion) return prior.promise;
  cancelPanelRead(key);
  const controller = new AbortController();
  const entry = {path, controller, shared, version:writeVersion};
  entry.promise = api(path, {signal:controller.signal}).finally(() => {
    if (panelReads.get(key) === entry) panelReads.delete(key);
  });
  panelReads.set(key, entry);
  return entry.promise;
}

async function api(path, { method = 'GET', body, timeoutMs = 45000, withHeaders = false, signal } = {}) {
  const headers = {};
  if (body !== undefined) headers['content-type'] = 'application/json';
  if (token) headers.authorization = 'Bearer ' + token;
  const timeout = AbortSignal.timeout(timeoutMs);
  const combined = signal && AbortSignal.any ? AbortSignal.any([signal, timeout]) : timeout;
  signal?.throwIfAborted();
  const r = await fetch(path, { method, headers, signal:combined, body: body === undefined ? undefined : JSON.stringify(body) });
  signal?.throwIfAborted();
  const availability = r.headers.get('x-kaponir-dataset-enabled');
  if (availability !== null && (availability === 'true') !== datasetAvailable) location.reload();
  if (r.status === 401) {
    await askToken();
    return api(path, { method, body, timeoutMs, withHeaders, signal });
  }
  const data = await r.json().catch(() => null);
  signal?.throwIfAborted();
  timeout.throwIfAborted();
  if (method !== 'GET' && r.ok) ++writeVersion;
  if (!r.ok) {
    const messageKey=(data && data.error && data.error.message) || `HTTP ${r.status}`;
    const error = new Error(tr(messageKey));
    error.messageKey = messageKey;
    error.status = r.status;
    error.details = data?.error?.details;
    throw error;
  }
  return withHeaders ? { data, headers: r.headers } : data;
}

function toast(msg, err = false) {
  const t = $('#toast');
  t.textContent = msg;
  t.classList.toggle('err', err);
  t.hidden = false;
  clearTimeout(toast.timer);
  toast.timer = setTimeout(() => { t.hidden = true; }, err ? 6000 : 3000);
}

const fail = (e) => { if (e.name !== 'AbortError') toast(e.message || String(e), true); };

async function copy(text) {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    const ta = h('textarea', { style: 'position:fixed;opacity:0' });
    ta.value = text;
    const previous = document.activeElement;
    (previous?.closest('dialog[open]') || document.body).append(ta);
    try {
      ta.select();
      return document.execCommand('copy');
    } finally {
      ta.remove();
      previous?.focus({preventScroll:true});
    }
  }
}

// ---------- шапка и вкладки ----------

let info = { editable: false, packs: [], stats: {} };

function installedVersionLabel(version, official) {
  return official ? 'v' + version : tr('Сборка из исходников');
}

let infoRequest = 0;
async function loadInfo() {
  const request = ++infoRequest;
  const updated = await panelRead('/api/v1/ui/info', 'info', true);
  if (request !== infoRequest) return;
  info = updated;
  if (typeof CommunityUpdates !== 'undefined') CommunityUpdates.start(info.version, info.official);
  const localPanel = info.api_token_required && info.ui_token_required === false;
  for (const button of [$('#access-settings'), $('#proxy-access')]) button.hidden = localPanel;
  $('#config-token-required').hidden = !localPanel;
  const s = info.stats || {};
  $('#who').textContent = tr("{{0}} · vault: {{1}} · префикс {{2}}", [info.owner, s.entries ?? 0, info.prefix]);
  const badge = $('#review-badge');
  const pending = info.review_pending ?? s.journal_open;
  badge.textContent = pending || '';
  badge.hidden = !pending;
  document.body.classList.toggle('readonly', !info.editable);
  $('#rules-new').disabled = !info.editable;
  $('#rules-export').disabled = !info.editable;
  if (typeof setConnected === 'function') setConnected(true);
  if (!$('#tab-overview').hidden) $('#welcome-banner').hidden = info.provider_configured === true || wizard.complete;
  if (!$('#tab-review').hidden && ReviewUI.data && !ReviewUI.stale && !ReviewUI.busy && initialInfo) renderReviewSelection();
}

const TABS = { mask: () => maskRulesDirty ? runMask() : null, restore: () => {}, review: () => Promise.all([loadJournal(), loadInfo()]), rules: () => loadRules(), discover: () => { renderDiscover(); return loadSearchMethod(); }, metrics: () => loadMetrics() };

let closeDocuments;
TABS.documents = async () => {
  const {mountDocuments} = await import('./documents.js');
  const panel = $('#tab-documents');
  if (!panel.hidden && !closeDocuments) closeDocuments = mountDocuments(panel, {
    locale:I18N.language, editable:info.editable,
    request:(suffix,body) => api('/api/v1/ui/documents'+suffix, {method:body?'POST':'GET',body,timeoutMs:55000})
  });
};

// Reserve space synchronously. A short response never flashes a loader.
function skeleton(shape = 'rows', count = 8) {
  const block = h('div', {class:'skeleton skeleton-' + shape, 'aria-hidden':'true'});
  for (let i=0; i<count; i++) block.append(h('div', {}, h('span'), h('span'), h('span')));
  setTimeout(() => { if (block.isConnected) block.classList.add('visible'); }, 120);
  return block;
}

const panelSlots = {
  overview:[['summary-cards','cards',4], ['traffic-chart','chart',1], ['recent-events','rows',4]],
  events:[['events-table']], jobs:[['jobs-content','jobs',5]],
  metrics:[['metrics-content','rows',5], ['metrics-counters','rows',7]],
  settings:[['workspace-models','form',5]], connect:[['connection-cards','form',6]],
  worker:[['worker-jobs','jobs',3]], dataset:[['vault-dataset']],
  proxy:[['stop-phrases-list','form',2]], 'image-lab':[['ocr-upload-limits','line',1]],
  discover:[['d-launch-status','line',1]],
};
const panelFields = {analysis:'analysis-form', categorization:'categorization-form', ocr:'ocr-settings',
  admin:'admin-module-label', proxy:'system-prompt', worker:'worker-state'};
let panelGeneration = 0;
async function loadPanel(name, route) {
  const generation = ++panelGeneration;
  const tab = $('#tab-' + name);
  tab.querySelector('.panel-load-error')?.remove();
  const fields = panelFields[name] && $('#' + panelFields[name]);
  const slots = panelSlots[name] || [];
  const reserved = [];
  if (name === 'jobs' && route !== desk.jobRoute) {
    $('#jobs-content').replaceChildren();
    desk.jobSignature = null;
  }
  for (const [id,shape,count] of slots) {
    const host = document.getElementById(id);
    if (!host || host.childElementCount || host.textContent.trim()) continue;
    const block = skeleton(shape, count);
    reserved.push(block);
    host.append(block);
  }
  if (fields && !fields.dataset.loaded && !fields.matches(':focus-within')) {
    fields.classList.add('waiting-fields');
    fields.inert = true;
  }
  tab.setAttribute('aria-busy','true');
  try {
    // Metrics and findings have independent endpoints. Editing controls need
    // the initial capabilities before they can safely be enabled.
    if (initialInfo && !['overview','events','review','jobs','metrics'].includes(name)) await initialInfo;
    if (generation !== panelGeneration) return;
    const data = await TABS[name]();
    if (fields && generation === panelGeneration) fields.dataset.loaded = 'true';
    return data;
  } catch (error) {
    if (error.name === 'AbortError' || generation !== panelGeneration) return;
    tab.prepend(h('div', {class:'panel-load-error inline-notice',role:'status'},
      error.message, h('button', {class:'text-button',onclick:() => showTab(route,false)},tr('Повторить'))));
  } finally {
    for (const block of reserved) block.remove();
    if (generation === panelGeneration || tab.hidden) {
      tab.setAttribute('aria-busy','false');
      if (fields?.classList.contains('waiting-fields')) {
        fields.classList.remove('waiting-fields');
        fields.inert = false;
      }
    }
  }
}

let activeRoute, initialInfo;
function showTab(name, push = true) {
  if (name !== 'documents' && closeDocuments) { closeDocuments(); closeDocuments = null; }
  const route = name || 'overview';
  if (route.startsWith('kaponir-connect/')) name = 'kaponir-connect';
  if (route.startsWith('jobs/')) name = 'jobs';
  if (name === 's1') name = 'analysis';
  if (name === 'lab') name = 'mask';
  if (name === 'dataset' && !datasetAvailable) name = 'review';
  if (!TABS[name]) name = 'overview';
  const nav = {mask:'lab',restore:'lab',discover:'lab','image-lab':'lab',analysis:'settings',worker:'settings',documents:'settings',ocr:'settings',categorization:'settings',proxy:'connect',metrics:'connect',setup:'rules'}[name] || name;
  const changed = $('#tab-' + name).hidden;
  const destination = name === 'jobs' || name === 'kaponir-connect' ? route : name;
  if (activeRoute !== destination) {
    for (const [key, read] of panelReads) if (!read.shared) cancelPanelRead(key);
    if (activeRoute === 'review') leaveReview();
    activeRoute = destination;
  }
  if (changed) for (const dialog of document.querySelectorAll('.inspector-dialog[open], .rules-dialog[open], #connect-dialog[open]')) dialog.close();
  for (const b of document.querySelectorAll('.tabs [data-tab]')) {
    if (b.dataset.tab === nav) b.setAttribute('aria-current', 'page'); else b.removeAttribute('aria-current');
  }
  for (const s of document.querySelectorAll('.tab')) s.hidden = s.id !== 'tab-' + name;
  hidePop();
  const hash = '#' + destination;
  if (location.hash !== hash) history[push ? 'pushState' : 'replaceState'](null, '', hash);
  if (typeof panelHeading === 'function') panelHeading(name, nav);
  if (typeof setSidebar === 'function' && (changed || push || !document.activeElement.closest('.sidebar-preferences'))) setSidebar(false);
  if ('hidePopover' in HTMLElement.prototype) {
    for (const preview of document.querySelectorAll(':popover-open')) preview.hidePopover();
  }
  if (changed && push) {
    window.scrollTo(0, 0);
    $('#page-title').focus({preventScroll:true});
  }
  return loadPanel(name, destination);
}

let tabGroupCount = 0;
function contentTabs(label, pages, selected = pages[0].key) {
  const prefix = "content-tabs-" + (++tabGroupCount);
  const tabs = h("div", {class:"content-tab-list", role:"tablist", "aria-label":tr(label)});
  const panels = h("div", {class:"content-tab-panels"});
  function activate(index, focus = false) {
    Array.from(tabs.children).forEach((tab, i) => {
      tab.setAttribute("aria-selected", String(i === index));
      tab.tabIndex = i === index ? 0 : -1;
      panels.children[i].hidden = i !== index;
    });
    if (focus) tabs.children[index].focus({preventScroll:true});
  }
  pages.forEach(({key, title, content}, index) => {
    const id = prefix + "-" + key;
    tabs.append(h("button", {type:"button", id, role:"tab", "data-pane":key, "aria-controls":id+"-panel",
      onclick:()=>activate(index)}, tr(title)));
    panels.append(h("section", {id:id+"-panel", role:"tabpanel", tabindex:0, "aria-labelledby":id}, content));
  });
  tabs.addEventListener("keydown", event => {
    const index = Array.from(tabs.children).indexOf(event.target);
    const count = pages.length;
    const next = {ArrowLeft:(index+count-1)%count, ArrowRight:(index+1)%count, Home:0, End:count-1}[event.key];
    if (index < 0 || next === undefined) return;
    event.preventDefault();
    activate(next, true);
  });
  activate(Math.max(0, pages.findIndex(page => page.key === selected)));
  return h("div", {class:"content-tabs"}, tabs, panels);
}

function followLocalLink(event) {
  if (!event.currentTarget.matches('a')) return true;
  if (event.ctrlKey || event.metaKey || event.shiftKey || event.altKey || event.button > 0) return false;
  event.preventDefault();
  return true;
}
for (const b of document.querySelectorAll('.tabs [data-tab]')) b.addEventListener('click', (event) => {
  if (!followLocalLink(event)) return;
  if (b.dataset.tab === 'review' && (ReviewUI.keys || ReviewUI.filterSet || ReviewUI.jobId || ReviewUI.learningJob)) showReview();
  else showTab(b.dataset.tab);
});

// ---------- смещения ----------

// Ядро отдаёт байтовые смещения UTF-8, строки в JS индексируются в UTF-16.
function byteMap(text) {
  const map = [];
  for (let i = 0; i < text.length;) {
    const cp = text.codePointAt(i);
    const n = cp < 0x80 ? 1 : cp < 0x800 ? 2 : cp < 0x10000 ? 3 : 4;
    for (let k = 0; k < n; k++) map.push(i);
    i += cp > 0xffff ? 2 : 1;
  }
  map.push(text.length);
  return (b) => map[Math.min(b, map.length - 1)];
}

function candidateMark(text) {
  return h('mark', { class: 'candidate-match' }, text);
}

// A saved span is relative to this already-redacted excerpt, in UTF-8 bytes.
function candidateExcerpt(text, value, span) {
  const fragment = document.createDocumentFragment();
  if (!text || !value) {
    fragment.append(text || tr('Контекст не сохранён'));
    return fragment;
  }
  if (Array.isArray(span) && span.length === 2 && span.every(Number.isSafeInteger)
      && span[0] >= 0 && span[0] < span[1]) {
    const index = byteMap(text);
    const start = index(span[0]), end = index(span[1]);
    const surface = text.slice(start, end);
    if (surface.toLowerCase() === value.toLowerCase() || surface === value.replace(/[\r\n]/g, ' ')) {
      fragment.append(text.slice(0, start), candidateMark(surface), text.slice(end));
      return fragment;
    }
  }
  // Older records have no offsets. Show literal matches without attributing an ambiguous occurrence.
  let cursor = 0, count = 0;
  for (let at = text.indexOf(value); at >= 0; at = text.indexOf(value, cursor)) {
    fragment.append(text.slice(cursor, at), candidateMark(value));
    cursor = at + value.length;
    count++;
  }
  fragment.append(text.slice(cursor));
  let note = 'В сохранённом фрагменте этого значения нет.';
  if (count === 1) note = 'Совпадение найдено по тексту. Точное вхождение не сохранено.';
  if (count > 1) note = 'Подсвечены все совпадения. Точное вхождение не сохранено.';
  fragment.append(h('small', { class: 'excerpt-note' }, tr(note)));
  return fragment;
}

// ---------- всплывающее меню ----------

const pop = $('#pop');

function showPop(x, y, ...content) {
  pop.replaceChildren(...content);
  pop.hidden = false;
  const r = pop.getBoundingClientRect();
  pop.style.left = Math.max(8, Math.min(x, innerWidth - r.width - 8)) + 'px';
  pop.style.top = (y + 12 + r.height > innerHeight ? Math.max(8, y - r.height - 8) : y + 12) + 'px';
  const first = pop.querySelector('input, button');
  if (first) first.focus({ preventScroll: true });
}

function hidePop() { pop.hidden = true; }

document.addEventListener('mousedown', (e) => { if (!pop.hidden && !pop.contains(e.target)) hidePop(); });
document.addEventListener('keydown', (e) => { if (e.key === 'Escape') hidePop(); });

const lastKind = () => localStorage.getItem('kaponir-kind') || 'CUSTOM';
const normKind = (k) => (k || '').replace(/[^A-Za-z0-9]/g, '').toUpperCase();

function usesDomainRules(action, kind) {
  return action === "mask" && kind === "DOM";
}

function bareReviewDomain(value) {
  const host = value.trim().replace(/\.$/, "").toLowerCase();
  const labels = host.split(".");
  if (host.length > 253 || labels.length < 2 || /^\d+$/.test(labels.at(-1)) ||
      !labels.every(label => /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/.test(label))) return null;
  return host;
}

function kindInput(value) {
  return h('input', { value: value || lastKind(), list: 'kinds', spellcheck: 'false', 'aria-label': tr("Тип токена") });
}

// Меню «замаскировать значение»: только здесь, в правила контура или «никогда не маскировать».
function maskMenu(value, x, y, suggestedKind) {
  value = value.trim();
  if (!value) return;
  if (value.includes('\n')) return toast(tr("Выделите значение в пределах одной строки"), true);
  if ([...value].length < MIN_VALUE) return toast(tr("Слишком короткое значение: нужно хотя бы {{0}} символа", [MIN_VALUE]), true);
  const kind = kindInput(suggestedKind || (bareReviewDomain(value) ? 'DOM' : null));
  const go = (fn) => async () => {
    const k = normKind(kind.value);
    if (!k) return toast(tr("Укажите тип токена латиницей, например SVC"), true);
    localStorage.setItem('kaponir-kind', k);
    hidePop();
    try { await fn(k); } catch (e) { fail(e); }
  };
  const ro = !info.editable;
  showPop(x, y,
    h('div', { class: 'value', text: value }),
    h('div', { class: 'row' }, h('label', { text: tr("Тип") }), kind),
    h('div', { class: 'btns' },
      h('button', { class: 'primary', onclick: go(async (k) => { addAdhoc(value, k); }) }, tr("Только в этом тексте")),
      persistentMaskButton('personal', value, kind, go),
      persistentMaskButton('team', value, kind, go),
      h('div', { class: 'sep' }),
      h('button', { disabled: ro, onclick: go(() => addRule('personal', { kind: 'KEEP', action: 'keep', value })) }, tr("Никогда не маскировать — личные правила")),
    ),
  );
}

function persistentMaskButton(scope, value, kind, run) {
  const button = h('button', {disabled:!info.editable,
    onclick:run(k => usesDomainRules('mask', k)
      ? openDomainFinding(bareReviewDomain(value), scope)
      : addRule(scope, {kind:k, value}))});
  function updateLabel() {
    button.textContent = usesDomainRules('mask', normKind(kind.value))
      ? tr("Добавить домен · {{0}}", [SCOPE_TITLES[scope]])
      : tr(scope === 'team' ? "Всегда маскировать — правила команды" : "Всегда маскировать — личные правила");
  }
  kind.addEventListener('input', updateLabel);
  updateLabel();
  return button;
}

async function addRule(scope, rule, quiet = false) {
  await api('/api/v1/ui/rules', { method: 'POST', body: { scope, rule } });
  if (!quiet) toast(tr("Правило добавлено: {{0}}", [SCOPE_TITLES[scope].toLowerCase()]));
  await afterRulesChanged();
}

async function afterRulesChanged() {
  clearTimeout(maskTimer);
  maskRulesDirty = true;
  ++M.seq; // Ignore a preview computed against the old rules.
  M.persisted = false;
  void loadInfo().catch(fail);
  const refreshes = [];
  if (!$('#tab-rules').hidden && rulesView === 'list') refreshes.push(loadRules());
  if (!$('#tab-rules').hidden && rulesView === 'audit') refreshes.push(loadAudit());
  if (!$('#tab-review').hidden) refreshes.push(loadJournal());
  if (!$('#tab-mask').hidden) refreshes.push(runMask());
  await Promise.all(refreshes);
}

// ---------- Маскирование ----------

let maskRulesDirty = false;
const M = { adhoc: [], result: null, text: '', seq: 0 };
const input = $('#m-input');
const backdrop = $('#m-backdrop');
const output = $('#m-output');
output.dataset.empty = tr("Здесь появится обезличенный текст");

function addAdhoc(value, kind) {
  if (!M.adhoc.some((a) => a.value === value)) M.adhoc.push({ value, kind });
  renderAdhoc();
  runMask();
}

function renderAdhoc() {
  const box = $('#m-adhoc');
  box.hidden = !M.adhoc.length;
  box.replaceChildren(
    h('span', { text: tr("Только в этом тексте:") }),
    ...M.adhoc.map((a, i) => h('span', { class: 'chip adhoc-chip', title: a.value },
      h('span', {}, a.value), h('span', { class: 'k', text: a.kind }),
      h('button', { title: tr("Убрать"), 'aria-label': tr("Убрать"), onclick: () => { M.adhoc.splice(i, 1); renderAdhoc(); runMask(); } }, '×'))),
  );
}

function maskBody(commit) {
  return {
    text: input.value,
    format: $('#m-format').value,
    scope: $('#m-scope').value,
    strategy: $('#m-strategy').value || null,
    adhoc: M.adhoc,
    commit,
  };
}

async function runMask() {
  maskRulesDirty = false;
  M.persisted=false;
  const seq = ++M.seq;
  if (!input.value.trim()) {
    M.result = null;
    M.text = input.value;
    renderMask();
    return null;
  }
  $('#m-status').replaceChildren(h('span', { text: tr("анализ…") }));
  const body = maskBody(false);
  try {
    const res = await api('/api/v1/ui/mask', { method: 'POST', body });
    if (seq !== M.seq || body.text !== input.value) return null;
    M.result = res;
    M.text = body.text;
    renderMask();
    return res;
  } catch (e) {
    if (seq === M.seq) $('#m-status').replaceChildren(h('span', { class: 'err', text: e.message }));
    return null;
  }
}

let maskTimer;
const runMaskSoon = () => { clearTimeout(maskTimer); maskTimer = setTimeout(runMask, 280); };

const repClass = (r) => (r.recognizer === 'session' ? 's-adhoc' : 's-' + r.scope);

// Замены + оставленные спорные кандидаты, без пересечений, по возрастанию.
function spans() {
  const res = M.result;
  if (!res || M.text !== input.value) return [];
  const conv = byteMap(M.text);
  const out = res.replacements.map((r, i) => ({ s: conv(r.start), e: conv(r.end), rep: i }));
  const unc = res.explain
    .map((x, i) => ({ x, i }))
    .filter(({ x }) => x.verdict === 'uncertain' && !x.applied)
    .map(({ x, i }) => ({ s: conv(x.start), e: conv(x.end), unc: i }));
  for (const u of unc) {
    if (!out.some((o) => o.s < u.e && u.s < o.e)) out.push(u);
  }
  return out.sort((a, b) => a.s - b.s || b.e - a.e);
}

function restoreCandidate() {
  const raw=input.value;
  const codec=info.prefix && new RegExp(info.prefix+"[_-][a-z][a-z0-9]{0,23}[_-](?:h[a-f0-9]{6,16}|[0-9]{1,12})","i");
  if(codec?.test(raw.replaceAll(String.fromCharCode(92),"")))return raw;
  return M.persisted && M.text===raw && M.result?.replacements?.length ? M.result.text : "";
}
function syncRestoreAction() {
  $("#lab-navigation [data-go=restore]").hidden=location.hash!=="#restore" && !restoreCandidate();
}
function renderMask() {
  syncRestoreAction();
  const text = input.value;
  const sp = spans();
  const res = M.result && M.text === text ? M.result : null;
  $('#m-commit').disabled = !text.trim() || !!M.committing;
  $('#m-clear').disabled = !text;
  $('#tab-mask .explain').hidden = !res?.explain?.length;

  // Подложка редактора: тот же текст, подсвеченные диапазоны.
  const bd = [];
  let pos = 0;
  for (const s of sp) {
    if (s.s < pos) continue;
    bd.push(text.slice(pos, s.s));
    const cls = s.rep !== undefined ? repClass(res.replacements[s.rep]) : 's-unc';
    bd.push(h('mark', { class: cls }, text.slice(s.s, s.e)));
    pos = s.e;
  }
  bd.push(text.slice(pos) + '\n');
  backdrop.replaceChildren(...bd);
  syncBackdrop();

  // Результат: токены вместо значений.
  if (!res) {
    output.replaceChildren();
  } else {
    const out = [];
    pos = 0;
    for (const s of sp) {
      if (s.s < pos) continue;
      out.push(text.slice(pos, s.s));
      if (s.rep !== undefined) {
        const r = res.replacements[s.rep];
        out.push(h('span', { class: `tok ${repClass(r)}${r.verdict === 'uncertain' ? ' unc' : ''}`, dataset: { rep: s.rep }, title: r.original }, r.token));
      } else {
        out.push(h('span', { class: 'keepunc', dataset: { unc: s.unc }, title: tr("спорно: оставлено как есть") }, text.slice(s.s, s.e)));
      }
      pos = s.e;
    }
    out.push(text.slice(pos));
    output.replaceChildren(...out);
  }

  // Статус.
  const st = [];
  if (res) {
    const keptUnc = res.explain.filter((x) => x.verdict === 'uncertain' && !x.applied).length;
    st.push(h('span', {}, tr("Замаскировано: "), h('b', { text: res.replacements.length })));
    if (res.uncertain) st.push(h('span', { class: 'warn' }, tr("спорных: {{0}}", [res.uncertain]) + (keptUnc ? tr(" (оставлено {{0}})", [keptUnc]) : '')));
    if (res.literals) st.push(h('span', { text: tr("строк вида токена во входе: {{0}} — не будут восстановлены", [res.literals]) }));
    st.push(h('span', { text: tr(M.persisted ?
      (res.replacements.length ? "Токены сохранены. Можно восстановить исходный текст." : "Проверка сохранена.") :
      "Предпросмотр. Чтобы сохранить токены и скопировать текст, нажмите Ctrl+Enter.") }));
  }
  $('#m-status').replaceChildren(...st);
  renderExplain(res);
}

function syncBackdrop() {
  backdrop.scrollTop = input.scrollTop;
  // Полоса прокрутки textarea сужает строку: подложка должна переносить так же.
  const sb = input.offsetWidth - input.clientWidth;
  backdrop.style.paddingRight = 12 + sb + 'px';
}

function evidenceNodes(ev) {
  return ev.map((e) => h('span', { class: 'ev ' + (e.logit > 0 ? 'pos' : 'neg'), text: `${e.source} ${e.logit > 0 ? '+' : ''}${e.logit.toFixed(1)}` }));
}

function renderExplain(res) {
  const t = $('#m-explain');
  if (!res || !res.explain.length) {
    t.replaceChildren(h('tr', {}, h('td', { class: 'empty', text: tr("Кандидатов нет") })));
    return;
  }
  const rows = [...res.explain].sort((a, b) => a.start - b.start || b.end - a.end);
  const source = M.text, index = byteMap(source);
  function example(x) {
    const detail = h('details', { class: 'candidate-example' }, h('summary', { class: 'mono' }, x.surface));
    detail.addEventListener('toggle', () => {
      if (!detail.open || detail.childElementCount > 1) return;
      detail.append(h('blockquote', { class: 'candidate-fragment' },
        source.slice(index(Math.max(0, x.start - 80)), index(x.start)),
        candidateMark(source.slice(index(x.start), index(x.end))),
        source.slice(index(x.end), index(x.end + 80))));
      if (!res.replacements.some(r => r.start <= x.start && x.end <= r.end)) {
        detail.append(workButton('Замаскировать только здесь', () => addAdhoc(x.surface, x.kind), 'secondary'));
      }
    });
    return detail;
  }
  t.replaceChildren(
    h('thead', {}, h('tr', {}, ...['', tr("Решение"), 'p', tr("Тип"), tr("Распознаватель"), tr("Значение"), tr("Свидетельства")].map((c) => h('th', { text: c })))),
    h('tbody', {}, rows.map((x) => h('tr', { class: x.applied ? 'applied' : '' },
      h('td', { text: x.applied ? '✓' : '' }),
      h('td', {}, x.verdict === 'uncertain'
        ? h('span', { class: 'verdict-uncertain-box', title: tr("Вероятность в спорном диапазоне: применена политика uncertain") },
            h('strong', { text: `${tr("Спорно")} (p=${x.probability.toFixed(2)})` }),
            h('small', { text: tr("по политике uncertain={{0}}", [info.uncertain_policy || 'mask']) }))
        : h('span', { class: 'verdict ' + x.verdict, text: VERDICTS[x.verdict] || x.verdict })),
      h('td', { class: 'num', text: x.probability.toFixed(3) }),
      h('td', {}, kindBadge(x.kind)),
      h('td', { text: x.recognizer }),
      h('td', {}, example(x)),
      h('td', {}, evidenceNodes(x.evidence)),
    ))),
  );
}

input.addEventListener('input', () => {
  hidePop();
  renderMask(); // подложка сразу следует за текстом, подсветка — после ответа
  runMaskSoon();
});
input.addEventListener('scroll', () => { backdrop.scrollTop = input.scrollTop; });
new ResizeObserver(syncBackdrop).observe(input);
for (const id of ['#m-format', '#m-scope', '#m-strategy']) $(id).addEventListener('change', () => runMask());

// Click-to-mask в исходнике.
input.addEventListener('mouseup', (e) => {
  if (input.selectionStart === input.selectionEnd) return;
  const value = input.value.slice(input.selectionStart, input.selectionEnd);
  setTimeout(() => maskMenu(value, e.clientX, e.clientY), 0);
});
input.addEventListener('keyup', (e) => {
  if (!e.shiftKey || input.selectionStart === input.selectionEnd) return;
  const r = input.getBoundingClientRect();
  maskMenu(input.value.slice(input.selectionStart, input.selectionEnd), r.left + 40, r.top + 20);
});

// Click-to-mask в результате: выделение пропущенного текста, клик по токену или спорному месту.
output.addEventListener('mouseup', (e) => {
  const sel = getSelection();
  if (sel.isCollapsed || !output.contains(sel.anchorNode)) return;
  const touchesToken = [...output.querySelectorAll('.tok')].some((t) => sel.containsNode(t, true));
  if (touchesToken) return toast(tr("Выделите текст без токенов — токены уже замаскированы"), true);
  const value = sel.toString();
  setTimeout(() => maskMenu(value, e.clientX, e.clientY), 0);
});

output.addEventListener('click', (e) => {
  if (!getSelection().isCollapsed) return;
  const tok = e.target.closest('.tok');
  const unc = e.target.closest('.keepunc');
  if (tok) tokenMenu(M.result.replacements[+tok.dataset.rep], e.clientX, e.clientY);
  else if (unc) uncertainMenu(M.result.explain[+unc.dataset.unc], e.clientX, e.clientY);
});

function details(pairs) {
  return h('dl', {}, pairs.filter(([, v]) => v !== undefined && v !== '').flatMap(([k, v]) => [h('dt', { text: k }), h('dd', {}, v)]));
}

function tokenMenu(r, x, y) {
  const ro = !info.editable;
  const adhoc = r.recognizer === 'session';
  const keep = (scope) => async () => {
    hidePop();
    try {
      await addRule(scope, { kind: 'KEEP', action: 'keep', value: r.original }, true);
      const still = M.result && M.result.replacements.some((x) => x.original === r.original);
      toast(still
        ? tr("Правило добавлено, но значение по-прежнему маскируется: его закрывает корпоративное правило, детектор секретов или более длинная маска")
        : tr("Больше не маскируется: {{0}}", [SCOPE_TITLES[scope].toLowerCase()]), still);
    } catch (e) { fail(e); }
  };
  showPop(x, y,
    h('div', { class: 'value', text: r.original }),
    details([
      [tr("Токен"), h('code', { text: r.token })],
      [tr("Тип"), r.kind],
      [tr("Контур"), adhoc ? tr("только в этом тексте") : SCOPE_NAMES[r.scope]],
      [tr("Источник"), r.recognizer],
      ['p', r.probability.toFixed(3)],
      [tr("Решение"), VERDICTS[r.verdict]],
    ]),
    h('div', { class: 'btns' },
      h('button', { onclick: async () => { hidePop(); await copy(r.original); toast(tr("Оригинал скопирован")); } }, tr("Копировать оригинал")),
      adhoc
        ? h('button', { onclick: () => { hidePop(); M.adhoc = M.adhoc.filter((a) => a.value !== r.original); renderAdhoc(); runMask(); } }, tr("Не маскировать в этом тексте"))
        : [
          h('button', { disabled: ro, onclick: keep('personal') }, tr("Никогда не маскировать — личные правила")),
          h('button', { disabled: ro, onclick: keep('team') }, tr("Никогда не маскировать — правила команды")),
        ],
    ),
  );
}

function uncertainMenu(x, cx, cy) {
  const kind = kindInput(x.kind);
  const ro = !info.editable;
  const act = (fn) => async () => {
    const k = normKind(kind.value);
    if (!k) return toast(tr("Укажите тип токена латиницей"), true);
    hidePop();
    try { await fn(k); } catch (e) { fail(e); }
  };
  showPop(cx, cy,
    h('div', { class: 'value', text: x.surface }),
    details([
      [tr("Решение"), tr("спорно, оставлено как есть")],
      [tr("Источник"), x.recognizer],
      ['p', x.probability.toFixed(3)],
      [tr("Причины"), h('span', {}, evidenceNodes(x.evidence))],
    ]),
    h('div', { class: 'row' }, h('label', { text: tr("Тип") }), kind),
    h('div', { class: 'btns' },
      h('button', { class: 'primary', onclick: act(async (k) => addAdhoc(x.surface, k)) }, tr("Замаскировать только здесь")),
      persistentMaskButton('personal', x.surface, kind, act),
      persistentMaskButton('team', x.surface, kind, act),
      h('div', { class: 'sep' }),
      h('button', { disabled: ro, onclick: act(() => addRule('personal', { kind: 'KEEP', action: 'keep', value: x.surface })) }, tr("Это не секрет — личные правила")),
    ),
  );
}

async function commitMask() {
  if (!input.value.trim() || M.committing) return;
  clearTimeout(maskTimer);
  const body = maskBody(true);
  const signature = JSON.stringify(body);
  M.committing = true;
  $('#m-commit').disabled = true;
  try {
    const res = await api('/api/v1/ui/mask', { method: 'POST', body });
    if (signature === JSON.stringify(maskBody(true))) {
      ++M.seq;
      M.persisted=true;
      M.result = res;
      M.text = body.text;
      renderMask();
    }
    await copy(res.text);
    toast(tr("Скопировано. В vault: {{0}} знач.", [res.replacements.length]) + (res.uncertain ? " · " + tr("На проверку в находках · {{0}}", [res.uncertain]) : ''));
    await loadInfo();
  } catch (e) { fail(e); }
  finally { M.committing=false; $('#m-commit').disabled=!input.value.trim(); }
}

$('#m-commit').addEventListener('click', commitMask);
input.addEventListener('keydown', (e) => {
  if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) { e.preventDefault(); commitMask(); }
});
$('#m-clear').addEventListener('click', () => {
  input.value = '';
  M.adhoc = [];
  renderAdhoc();
  runMask();
  input.focus();
});

// Reserved example domains and documentation addresses. This demo is never a live configuration.
const SAMPLE = `# Synthetic demo: all values are placeholders.
apiVersion: apps/v1
kind: Deployment
metadata:
  name: demo-billing-auth
spec:
  template:
    spec:
      containers:
        - name: api
          image: registry.example.invalid/demo/billing-api:1.4.2
          env:
            - name: DB_PASSWORD
              value: "not-a-real-password"
            - name: DATABASE_DSN
              value: postgres://demo_user:REPLACE_ME@db.example.invalid:5432/example_db
          volumeMounts:
            - mountPath: /home/demo_user/demo-project/k8s/demo-values.yaml
              name: values
# Owner: demo-user@example.invalid, node: 192.0.2.15
`;

$('#m-sample').addEventListener('click', () => {
  input.value = SAMPLE;
  renderMask();
  runMask();
});

// ---------- Восстановление ----------

const rInput = $('#r-input');
const rOutput = $('#r-output');
rOutput.dataset.empty = tr("Здесь появится текст с реальными значениями");
let rSeq = 0;
let rText = '';

async function runRestore() {
  const seq = ++rSeq;
  if (!rInput.value.trim()) {
    rOutput.replaceChildren();
    $('#r-status').replaceChildren();
    rText = '';
    return;
  }
  try {
    const r = await api('/api/v1/ui/restore', { method: 'POST', body: { text: rInput.value, json_escape: $('#r-json').checked } });
    if (seq !== rSeq) return;
    rText = r.text;
    rOutput.textContent = r.text;
    const uniq = (a) => [...new Set(a)];
    const st = [h('span', {}, tr("Восстановлено: "), h('b', { text: r.restored }))];
    if (r.unknown.length) st.push(h('span', { class: 'warn', text: tr("нет в vault: {{0}}", [uniq(r.unknown).join(', ')]) }));
    if (r.denied.length) st.push(h('span', { class: 'err', text: tr("нет прав: {{0}}", [uniq(r.denied).join(', ')]) }));
    $('#r-status').replaceChildren(...st);
  } catch (e) {
    if (seq === rSeq) $('#r-status').replaceChildren(h('span', { class: 'err', text: e.message }));
  }
}

rInput.addEventListener('input', debounce(runRestore, 250));
$('#r-json').addEventListener('change', runRestore);
$('#r-copy').addEventListener('click', async () => {
  if (!rText) return;
  await copy(rText);
  toast(tr("Скопировано"));
});

// ---------- Разбор ----------

function makeKindSelect(initialKind, disabled) {
  const current = String(initialKind || 'CUSTOM').toUpperCase();
  const options = STANDARD_KINDS.includes(current) ? STANDARD_KINDS : [current, ...STANDARD_KINDS];
  return h('select', { class: 'review-select', disabled, title: tr("Тип сущности") },
    ...options.map((k) => h('option', { value: k, selected: k === current, text: kindLabel(k) }))
  );
}

function makeScopeSelect(initialScope, disabled) {
  const scopes = [
    ['global', tr("Корпоративные (global)")],
    ['team', tr("Командные (team)")],
    ['personal', tr("Личные (personal)")],
  ];
  return h('select', { class: 'review-select', disabled, title: tr("Куда сохранить правило") },
    ...scopes.map(([val, label]) => h('option', { value: val, selected: val === initialScope, text: label }))
  );
}

async function loadJournal() { if (typeof loadReview === 'function' && location.hash === '#review') await loadReview(true); }

// ---------- Первоначальная настройка ----------

const D = { documents: [], report: null, selected: new Set(), saved:false, busy:false, view:'input', views:{} };

function syncDiscoveryActions() {
  for (const id of ['d-apply','d-reject','d-none']) $('#'+id).hidden=!D.selected.size;
  $('#d-scope').closest('label').hidden=!D.selected.size;
  document.querySelector('#discover-result-pane .selection-help').hidden=!D.selected.size;
}
async function showDiscoverView(view, skipLoad=false) {
  if(D.busy)return;
  D.views[D.view]={report:D.report,selected:new Set(D.selected),saved:D.saved,documents:D.documents,scope:D.scope};
  D.view=view;
  const previous=D.views[view];
  D.scope=view==="saved"?tr("Сохранённые находки"):previous?.scope||"";
  D.report=previous?.report||null;D.selected=previous?.selected||new Set();D.saved=view==='saved'||!!previous?.saved;D.documents=previous?.documents||[];
  const sessions = view === 'sessions';
  $('#discover-input-pane').hidden = view === 'saved' || (sessions && !!D.sessionTarget);
  $('#d-document-input').hidden = sessions;
  $('#d-session-input').hidden = !sessions;
  $('#d-format').closest('label').hidden = sessions;
  $('#d-input-view').setAttribute('aria-pressed',String(view==='input'));$('#d-saved').setAttribute('aria-pressed',String(view==='saved'));
  $('#d-sessions').setAttribute('aria-pressed',String(view==='sessions'));
  if (view !== 'saved') showDocumentMethod();
  if(view==='saved'&&!skipLoad){D.busy=true;renderDiscover();try{const r=await api('/api/v1/ui/discover/profile');D.report=r.report;D.selected.clear();}catch(e){fail(e);}finally{D.busy=false;}}
  renderDiscover();
}
$('#d-input-view').addEventListener('click',()=>showDiscoverView('input'));

async function discoverDocuments() {
  const files = [...$('#d-files').files];
  const documents = await Promise.all(files.map(async (file) => ({
    name: file.name,
    text: await file.text(),
    format: 'auto',
  })));
  const text = $('#d-text').value;
  if (text.trim()) documents.push({ name: tr("Вставленный текст"), text, format: $('#d-format').value });
  if (!documents.length) throw new Error(tr("Выберите файлы или вставьте документ"));
  return documents;
}

function updateDiscoverStatus() {
  syncDiscoveryActions();
  if (!D.report) return;
  const r = D.report;
  const mode = {not_requested:'S1 не запрашивался',off:'Значения найдены локальными детекторами',scored:'Оценки S1 получены',partial:'S1: оценена только часть примеров',unavailable:'Значения сохранены. Оценка S1 недоступна.',no_candidates:'Нет кандидатов для S1',stored:'Сохранённая подборка'};
  $('#d-status').textContent = (D.view === 'sessions' ? tr('Кандидатов: {{0}} · выбрано {{1}}', [r.suggestions.length, D.selected.size]) : tr('{{0}} документ(ов) · выбрано {{1}} из {{2}}', [r.documents,D.selected.size,r.suggestions.length])) + ' · ' + tr(mode[r.s1_status] || 'S1 не запрашивался') + (r.truncated ? ' · '+tr('Показана часть найденных значений') : '');
}

function renderDiscover() {
  const foundKeys=D.report?.finding_keys||[];
  $('#discover-result-pane').hidden = D.view === 'input' && !D.report && !D.busy;
  $('#d-back-sessions').hidden = D.view !== 'sessions';
  $("#discover-findings").hidden=!foundKeys.length;
  if (datasetAvailable) {
    $("#discover-collect").hidden = !foundKeys.length;
    $("#discover-collect").textContent = tr("В датасет все {{0}}", [foundKeys.length]);
  }
  $("#d-source-summary").textContent=D.scope||"";
  const destination = $("#discover-destination");
  destination.hidden = !D.report || !D.report.suggestions.length;
  if (!destination.hidden) {
    let hint = "Предпросмотр документа. Для создания правила выберите значение и область действия.";
    if (foundKeys.length) hint = datasetAvailable
      ? "Значения сохранены в находках. Откройте их для проверки или добавьте в датасет."
      : "Значения сохранены в находках. Откройте их для проверки.";
    destination.textContent = tr(hint);
  }
  syncDiscoveryActions();
  const list = $('#d-list');
  const report = D.report;
  $('#d-apply').disabled = D.busy || !info.editable || !D.selected.size;
  $('#d-reject').disabled = D.busy || !info.editable || !D.selected.size;
  $('#d-all').disabled = D.busy || !report || !report.suggestions.length;
  $('#d-analyze').disabled = D.busy || D.loadingMethod || ($('#d-mode').value === 'background' && !(D.method?.analysis_enabled && D.method.analysis));
  for (const id of ['d-saved', 'd-input-view', 'd-sessions']) $('#'+id).disabled = D.busy;
  $('#d-none').disabled = !D.selected.size;
  if (!report) {
    $('#d-status').textContent = '';
    list.replaceChildren(h('div', { class: 'empty', text: tr("Здесь появятся найденные значения.") }));
    return;
  }
  updateDiscoverStatus();
  if (!report.suggestions.length) {
    list.replaceChildren(h('div', { class: 'empty', text: tr("Новых значений для проверки нет.") }));
    return;
  }
  list.replaceChildren(h('div', { class: 'table-wrap discover-table' }, h('table', {},
    h('thead', {}, h('tr', {}, ...['', tr("Тип"), tr("Значение"), tr("Вхождений"), tr("Документов"), tr("Причина"), tr("Примеры и оценка S1")].map((x) => h('th', { text: x })))),
    h('tbody', {}, report.suggestions.map((s) => {
      const checkbox = h('input', { type: 'checkbox', disabled:D.busy, 'aria-label': tr("Выбрать ") + s.value });
      checkbox.checked = D.selected.has(s.id);
      checkbox.addEventListener('change', () => {
        if (checkbox.checked) D.selected.add(s.id); else D.selected.delete(s.id);
        updateDiscoverStatus();
        $('#d-apply').disabled = D.busy || !info.editable || !D.selected.size;
        $('#d-reject').disabled = D.busy || !info.editable || !D.selected.size;
        $('#d-none').disabled = !D.selected.size;
      });
      const scores=(s.examples||[]).map(e=>e.s1_score).filter(v=>v!=null);
      const scoreLabel=scores.length ? ' · S1: '+Math.min(...scores).toFixed(2)+'–'+Math.max(...scores).toFixed(2) : '';
      const examples = h('details', {class:'document-examples'},
        h('summary', {}, tr('Фрагменты · {{0}}', [(s.examples || []).length]) + scoreLabel));
      examples.addEventListener('toggle', () => {
        if (examples.open && examples.childElementCount === 1 && s.examples?.length) {
          examples.append(...s.examples.map(e => h('div', {},
            h('p', {class:'hint'}, e.document + ' · ' + e.start + '–' + e.end + ' · S1: ' + (e.s1_score == null ? '—' : e.s1_score.toFixed(2))),
            h('pre', {class:'mono candidate-fragment'}, candidateExcerpt(e.context, s.value, e.context_span)))));
        }
      });
      return h('tr', {},
        h('td', {}, checkbox), h('td', {}, kindBadge(s.kind)), h('td', { class: 'mono', text: s.value }),
        h('td', { class: 'num', text: s.count }), h('td', { class: 'num', text: s.documents }),
        h('td', { text: s.reason.split('; ').map(reason => reason.startsWith('кандидат детектора ') ? tr('Кандидат детектора {{0}}', [reason.slice('кандидат детектора '.length)]) : tr(reason)).join('; ') }), h('td', {}, examples));
    })))));
}

function methodSummary(analysis, category, sessions = false) {
  const display = source => {
    const name = source.provider === 'local' ? modelName(source.model) : source.model;
    const origin = source.connection || (source.provider === 'local' ? 'CPU' : '');
    return [source.provider === 's1' ? 'S1' : '', name, origin].filter(Boolean).join(' · ');
  };
  if (!analysis) return tr('Обнаружение выключено');
  if (sessions) return tr('Анализ сохранённой переписки · {{0}}', [display(analysis)]);
  if (!category) return tr('Поиск · {{0}}. Категоризация выключена.', [display(analysis)]);
  const shared = analysis.model === category.model && analysis.provider === category.provider &&
    analysis.connection_id === category.connection_id;
  return shared ? tr('Поиск и проверка · {{0}}', [display(analysis)]) :
    tr('Поиск · {{0}}. Проверка · {{1}}', [display(analysis), display(category)]);
}
async function loadSearchMethod() {
  const request = D.methodRequest = (D.methodRequest || 0) + 1;
  D.loadingMethod = true;
  showDocumentMethod();
  try {
    const cfg = await panelRead('/api/v1/ui/workspace/model');
    if (request !== D.methodRequest) return;
    D.method = cfg;
    if (!D.overrideMethod) $('#d-mode').value = cfg.analysis_enabled && cfg.analysis ? 'background' : 'fast';
    $('#d-launch-status').replaceChildren();
  } catch (error) {
    if (request !== D.methodRequest || error.name === 'AbortError') return;
    D.method = null;
    $('#d-mode').value = 'fast';
    $('#d-launch-status').replaceChildren(document.createTextNode(tr('Настройки модели недоступны. Доступен поиск детекторами.')), workButton('Повторить', loadSearchMethod));
  } finally {
    if (request === D.methodRequest) { D.loadingMethod = false; showDocumentMethod(); }
  }
}
function showDocumentMethod() {
  const background = $('#d-mode').value === 'background';
  const cfg = D.method, category = cfg?.categorization;
  $('#d-fast-options').hidden = background;
  $('#d-remember').closest('label').hidden = D.view === 'sessions';
  $('#d-remember').closest('label').nextElementSibling.hidden = D.view === 'sessions';
  $('#d-analyze').disabled = D.busy || D.loadingMethod || (background && !(cfg?.analysis_enabled && cfg.analysis));
  $('#d-method-summary').textContent = D.loadingMethod ? tr('Загружаем настройки…') : background
    ? methodSummary(cfg?.analysis_enabled ? cfg.analysis : null, category, D.view === 'sessions')
    : tr($('#d-s1').checked ? 'Быстрые детекторы и оценка S1' : 'Быстрые детекторы');
  const remoteSearch = background && cfg?.analysis_enabled && cfg.analysis?.provider === 'api';
  const remoteReview = background && D.view !== 'sessions' && ['api','s1'].includes(category?.provider);
  $('#d-file-destination').textContent = D.loadingMethod ? '' : remoteSearch
    ? tr('При поиске текст получит {{0}}.', [cfg.analysis.connection])
    : remoteReview ? tr('При проверке данные получит {{0}}.', [category.connection])
      : $('#d-s1').checked && !background ? tr('Для оценки будет вызван настроенный S1.') : tr('Поиск выполняется средствами Kaponir.');
}
$('#d-settings').addEventListener('toggle', showDocumentMethod);
$('#d-mode').addEventListener('change', () => { D.overrideMethod = true; showDocumentMethod(); });
$('#d-s1').addEventListener('change', showDocumentMethod);
$('#analysis-open-document').addEventListener('click', () => {
  showTab('discover');
  if (D.view !== 'input') showDiscoverView('input');
  D.overrideMethod = true;
  $('#d-mode').value = 'background';
  showDocumentMethod();
});
$('#d-analyze').addEventListener('click', async () => {
  const button = $('#d-analyze');
  if (button.disabled || D.busy) return;
  if (D.view === 'sessions' && $('#d-mode').value === 'fast') return analyzeProxySessions(null, $('#d-s1').checked);
  D.busy = true;
  button.disabled = true;
  $('#d-launch-status').replaceChildren();
  try {
    if (D.view === 'sessions') {
      const worker = await api('/api/v1/ui/worker');
      if (!worker.enabled || !worker.online) {
        $('#d-launch-status').replaceChildren(document.createTextNode(tr('Для поиска по сессиям включите службу анализа.')),
          workButton('Открыть службу анализа', () => showTab('worker')));
        return;
      }
      const job = await api('/api/v1/ui/worker/jobs', {method:'POST',body:{mode:'configured',source:'@sessions',
        revision:D.method.analysis.revision}});
      D.overrideMethod = false;
      showTab('jobs/file/'+encodeURIComponent(job.id));
      return;
    }
    D.documents = await discoverDocuments();
    D.scope=D.documents.map(doc=>doc.name).join(", ");
    D.saved = $('#d-remember').checked;
    D.busy = true;
    D.report = null;
    D.selected.clear();
    renderDiscover();
    $('#d-status').textContent = tr($('#d-s1').checked ? 'Анализ и оценка S1…' : 'Локальный анализ…');
    if ($('#d-mode').value === 'background') {
      const queued=await api('/api/v1/ui/analysis/documents',{method:'POST',body:{documents:D.documents, revision:D.method.analysis.revision}});
      D.busy=false;D.overrideMethod=false;renderDiscover();
      $('#d-status').textContent=queued.queued?tr('Поставлено в очередь: {{0}}',[queued.queued]):tr('Документы уже обработаны или находятся в очереди');
      showTab(queued.ids?.length === 1 ? "jobs/learning/" + encodeURIComponent(queued.ids[0]) : "jobs");
      return;
    }
    D.report = await api('/api/v1/ui/discover', { method: 'POST', body: { documents: D.documents, use_s1:$('#d-s1').checked, remember:D.saved } });
    D.overrideMethod = false;
    renderDiscover();
  } catch (e) {
    if (e.messageKey === 'configuration_changed' || e.message === 'configuration_changed') await loadSearchMethod();
    $('#d-launch-status').textContent = $('#d-mode').value === 'background' ? learningError(e.messageKey || e.message) : e.message;
  } finally { D.busy = false; renderDiscover(); showDocumentMethod(); }
});

$('#d-all').addEventListener('click', () => {
  if (!D.report) return;
  D.selected = new Set(D.report.suggestions.map((s) => s.id));
  renderDiscover();
});
$('#d-none').addEventListener('click', () => { D.selected.clear(); renderDiscover(); });
async function decideDiscover(action, ids = new Set(D.selected)) {
  if (!D.report || !ids.size || D.busy) return;
  D.busy = true; renderDiscover();
  try {
    const result = await api('/api/v1/ui/discover/apply', { method:'POST', body:{
      documents:D.saved ? [] : D.documents, ids:[...ids], scope:$('#d-scope').value, saved:D.saved, action,
    }});
    if (D.view === "saved") D.report = result.report;
    else {
      D.report.suggestions = D.report.suggestions.filter(s => !ids.has(s.id));
      if (D.report.finding_keys?.length) {
        const remaining = new Set(result.report.finding_keys);
        D.report.finding_keys = D.report.finding_keys.filter(key => remaining.has(key));
      }
    }
    for (const id of ids) D.selected.delete(id);
    toast(tr(action === 'mask' ? 'Сохранено MASK-правил: {{0}}' : 'Сохранено отрицательных меток: {{0}}', [result.applied]));
    if (action === 'mask') await afterRulesChanged();
  } catch(e) { fail(e.messageKey === 'use_domain_rules' ? new Error(reviewError(e.messageKey)) : e); }
  finally { D.busy=false; renderDiscover(); }
}
$('#d-apply').addEventListener('click', () => {
  const dialog=h('dialog',{class:'review-confirm'});
  const selected=D.report.suggestions.filter(s=>D.selected.has(s.id));
  const ids = new Set(selected.map(s => s.id));
  dialog.append(h('div',{class:'review-confirm-body'},h('h2',{},tr('Проверить изменения')),
    h('p',{},tr('Будут созданы правила маскирования · {{0}}',[ids.size]),' · ',scopeLabel($('#d-scope').value)),
    h('ul',{class:'review-confirm-list'},selected.map(s=>h('li',{},s.value,' · ',s.kind === 'DOM' ? tr('Правила доменов') : kindLabel(s.kind)))),
    workButton('Применить изменения',()=>{dialog.close();return decideDiscover('mask', ids);},'primary',!ids.size),
    workButton('Отмена',()=>dialog.close())));
  dialog.onclose=()=>dialog.remove();document.body.append(dialog);dialog.showModal();
});
$('#d-reject').addEventListener('click', () => decideDiscover('not_sensitive'));
$('#d-saved').addEventListener('click',()=>showDiscoverView('saved'));

async function analyzeProxySessions(target = null, useS1 = false) {
  if (D.busy) { toast(tr("Дождитесь окончания текущего поиска.")); return; }
  const name = target?.session ? tr("Сессия {{0}}", [target.session]) :
    target?.request ? tr("Запрос {{0}}", [target.request]) : tr("Все сохранённые сессии");
  showTab('discover');
  D.sessionTarget = target;
  await showDiscoverView('sessions', true);
  D.busy = true; D.report = null; D.saved = true; D.selected.clear(); D.scope = name;
  renderDiscover();
  $('#d-status').textContent = tr("Ищем значения в сохранённых запросах и ответах…");
  try {
    const res = await api('/api/v1/ui/discover/sessions', {
      method: 'POST', body: {target, use_s1: useS1, remember: true},
    });
    D.report = res.report;
    D.scope = name + ' · ' + tr("Проверено сессий · {{0}}", [res.sessions_analyzed]);
    if (!res.sessions_analyzed) D.scope += ' · ' + tr(res.report.truncated
      ? "Текст превышает лимит одного поиска." : "Сохранённых текстов для поиска нет.");
    await loadInfo();
  } catch (e) { D.scope = name + ' · ' + e.message; fail(e); }
  finally { D.busy = false; renderDiscover(); }
}
window.analyzeProxySessions = analyzeProxySessions;
$('#d-sessions').addEventListener('click', () => {
  if (D.busy) return;
  if (D.sessionTarget) { delete D.views.sessions; if (D.view === 'sessions') { D.report = null; D.scope = ''; D.selected.clear(); } }
  D.sessionTarget = null;
  showDiscoverView('sessions');
});
$('#events-scan-all').addEventListener('click', () => analyzeProxySessions());
if ($('#settings-scan-sessions')) $('#settings-scan-sessions').addEventListener('click', () => analyzeProxySessions());
for (const id of ['d-files','d-text','d-format']) $('#'+id).addEventListener('change', () => {
  if (!D.saved && !D.busy) { D.report=null; D.selected.clear(); renderDiscover(); }
});

// ---------- Правила ----------

const RULE_EXAMPLES = {
  value: ['CedarDesk', 'project=CedarDesk / CedarDesktop',
    'Введите имя целиком. Для CedarDesk совпадёт project=CedarDesk. Внутри CedarDesktop совпадения нет. Регистр задаётся флажком ниже.'],
  template: ['{env:prod|stage}-{SVC}-{num}', 'prod-birch-12',
    'В prod-birch-12 слот {SVC} выделит birch. Строчные слоты задают окружение совпадения: {env:prod|stage} перечисляет варианты, {num} ищет цифры. Есть также {word}, {hash} и {any}.'],
  regex: ['ticket=(REQ-[0-9]{4})', 'ticket=REQ-2048',
    'Используйте синтаксис Rust regex. В ticket=(REQ-[0-9]{4}) выделяется REQ-2048. Группы в скобках выделяются отдельно. Без захватывающих групп берётся всё совпадение. Для группировки без захвата используйте (?:…).'],
};

const rf = $('#rf');
const F = rf.elements;
let rulePatternEdit = null;
let ruleEditorVersion = 0;
const ruleEditor = $('#rule-editor');
const ruleSubmit = rf.querySelector('[type=submit]');
function creatingDomain() {
  return !rulePatternEdit && F.ptype.value === 'value' && usesDomainRules(F.action.value, normKind(F.kind.value));
}
function syncRuleForm() {
  const [ph, sample, hint] = RULE_EXAMPLES[F.ptype.value];
  $('#rf-sample').placeholder = sample;
  const domain = creatingDomain();
  $('#rf-test').hidden = domain;
  F.pattern.placeholder = domain ? 'company.example' : ph;
  $('#rf-hint').textContent = domain ? tr("Маскирование действует и для поддоменов.") : tr(hint);
  const label = rulePatternEdit ? "Сохранить изменения" : domain ? "Добавить домен" : "Создать правило";
  ruleSubmit.dataset.i18n = label;
  ruleSubmit.textContent = tr(label);
  const global = F.scope.value === 'global';
  const editing = rulePatternEdit !== null;
  const patternOnly = Boolean(rulePatternEdit?.finding);
  F.scope.disabled = editing;
  for (const field of [F.action, F.note, F.case_sensitive]) field.disabled = patternOnly;
  F.note.closest('label').hidden = domain;
  F.case_sensitive.closest('label').hidden = domain;
  F.enforced.closest("label").hidden = !global || domain;
  F.enforced.disabled = patternOnly || !global;
  if (!global) F.enforced.checked = false;
  const keep = F.action.value === 'keep';
  // У шаблона тип задают слоты {SVC}.
  const showKind = !keep && F.ptype.value !== 'template';
  F.kind.disabled = patternOnly || !showKind;
  F.strategy.disabled = patternOnly || keep || domain;
  F.kind.closest('label').hidden = !showKind;
  F.strategy.closest('label').hidden = keep || domain;
  F.pattern.setCustomValidity('');
}
for (const n of ['ptype', 'scope', 'action']) rf[n].addEventListener('change', syncRuleForm);
F.kind.addEventListener('input', syncRuleForm);
syncRuleForm();

function openRuleEditor(scope, edit = null) {
  ++ruleEditorVersion;
  rulePatternEdit = edit;
  rf.reset();
  $("#rf-test").open = false;
  resetRulePreview();
  F.scope.value = scope;
  F.action.value = selectedRuleState().value === 'keep' ? 'keep' : 'mask';
  const excerpt = $('#rf-excerpt');
  excerpt.hidden = !edit?.finding;
  excerpt.querySelector('blockquote').replaceChildren();
  if (edit) {
    const {rule, finding} = edit;
    F.action.value = rule.action || 'mask';
    F.kind.value = rule.kind || 'CUSTOM';
    F.ptype.value = rule.value != null ? 'value' : rule.template != null ? 'template' : 'regex';
    F.pattern.value = rule[F.ptype.value] || '';
    F.note.value = rule.note || '';
    F.case_sensitive.checked = Boolean(rule.case_sensitive);
    F.enforced.checked = Boolean(rule.enforced);
    F.strategy.value = rule.strategy || '';
    if (finding) excerpt.querySelector('blockquote').replaceChildren(candidateExcerpt(finding.context, finding.value, finding.context_span));
  }
  const title = $('#rule-editor-title');
  title.dataset.i18n = edit ? "Изменить правило" : "Новое правило";
  title.textContent = tr(title.dataset.i18n);
  $('#rf-error').textContent = '';
  F.kind.setCustomValidity('');
  syncRuleForm();
  ruleEditor.showModal();
}
$('#rules-new').onclick = () => openRuleEditor(ruleScope);
$('#rf-cancel').onclick = () => ruleEditor.close();
F.kind.addEventListener('input', () => F.kind.setCustomValidity(''));
F.pattern.addEventListener('input', () => F.pattern.setCustomValidity(''));
rf.addEventListener('submit', async (event) => {
  event.preventDefault();
  const edit = rulePatternEdit;
  const version = ruleEditorVersion;
  const editorIsCurrent = () => ruleEditor.open && version === ruleEditorVersion;
  const keep = F.action.value === 'keep';
  const scope = F.scope.value;
  const rule = {
    kind: keep && edit?.rule.kind?.toUpperCase() !== 'DOM' ? 'KEEP' :
      edit?.rule.kind === F.kind.value ? edit.rule.kind : normKind(F.kind.value),
    action: F.action.value,
    [F.ptype.value]: F.pattern.value,
    case_sensitive: F.case_sensitive.checked,
    enforced: F.enforced.checked,
    note: F.note.value.trim(),
  };
  if (!keep && F.strategy.value) rule.strategy = F.strategy.value;
  if (!rule.kind && F.kind.disabled) rule.kind = 'CUSTOM';
  F.kind.setCustomValidity(rule.kind ? '' : tr("Укажите тип токена латиницей, например SVC"));
  F.pattern.setCustomValidity(rule[F.ptype.value].trim() ? '' : tr("Введите значение для поиска"));
  const domain = creatingDomain() ? normalizeDomain(F.pattern.value) : null;
  const domainSet = domain === null ? null : catalogSets.find(set => set.scope === scope);
  if (domain !== null && !domainSet) {
    $('#rf-error').textContent = tr("rule_list_changed");
    return;
  }
  if (domainSet) validateDomain(F.pattern, domain, domainSet);
  if (!rf.reportValidity()) return;
  if (ruleSubmit.disabled) return;
  ruleSubmit.disabled = true;
  $('#rf-error').textContent = '';
  try {
    if (edit) {
      await api(`/api/v1/ui/rules/${scope}/${edit.index}`, {
        method:'PATCH', body:{
          revision:edit.revision,
          pattern:{type:F.ptype.value, text:F.pattern.value},
          ...(edit.finding ? {} : {fields:{
            action:rule.action, kind:rule.kind, note:rule.note,
            case_sensitive:rule.case_sensitive, enforced:rule.enforced, strategy:rule.strategy || null,
          }}),
        },
      });
      if (editorIsCurrent()) {
        ruleEditor.close();
        if (!edit.finding && !edit.fromAudit) {
          showRuleSection(rule.kind.toUpperCase() === 'DOM' ? 'domains' : 'rules');
          if (selectedRuleState().value !== 'all') selectRuleState(edit.rule.disabled ? 'disabled' : rule.action);
        }
      }
      edit.onSaved?.();
      toast(tr("Правило обновлено."));
    } else if (domainSet) {
      await writeDomains(domainSet, [...domainSet.file.corp.domains, domain]);
      if (editorIsCurrent()) {
        ruleEditor.close();
        showRuleSection('domains');
        chooseRuleScope(scope);
      }
      toast(tr("Домен добавлен в группу «{{0}}»", [SCOPE_TITLES[scope]]));
    } else {
      await api('/api/v1/ui/rules', {method:'POST', body:{scope, rule}});
      if (editorIsCurrent()) {
        ruleEditor.close();
        showRuleSection(rule.kind.toUpperCase() === 'DOM' ? 'domains' : 'rules');
        chooseRuleScope(scope);
        if (selectedRuleState().value !== 'all') selectRuleState(rule.action);
        if (!ruleSearchText(rule).includes($('#rules-query').value.trim().toLocaleLowerCase())) $('#rules-query').value = '';
      }
      toast(tr("Правило добавлено: {{0}}", [SCOPE_TITLES[scope].toLowerCase()]));
    }
    await afterRulesChanged();
    if (edit && !edit.finding && !edit.fromAudit && !$('#tab-rules').hidden && ruleSection === 'rules' && ruleScope === scope) {
      const updated = revealRule(scope, edit.rule.id || 'index-' + edit.index, edit.index);
      if (document.activeElement === document.body) {
        (updated && !updated.hidden ? $('.rule-edit', updated) : $('#rules-query')).focus({preventScroll:true});
      }
    }
  } catch (error) {
    if (domainSet && error.messageKey === 'rule_list_changed') {
      await loadRules().catch(fail);
      if (editorIsCurrent()) $('#rf-error').textContent = tr("Список доменов обновлён. Проверьте его и повторите действие.");
    } else if (edit && !edit.finding && error.messageKey === 'rule_list_changed') {
      if (editorIsCurrent()) ruleEditor.close();
      await (edit.fromAudit ? loadAudit() : loadRules()).catch(fail);
      if (!$('#tab-rules').hidden && document.activeElement === document.body) $(edit.fromAudit ? '#audit-refresh' : '#rules-query').focus();
      fail(error);
    } else if (editorIsCurrent()) $('#rf-error').textContent = error.message;
    else fail(error);
  } finally {
    ruleSubmit.disabled = false;
  }
});

function rulePattern(r) {
  if (r.match_type === "email") return [tr("Почта"), r.value];
  if (r.value != null) return [tr("значение"), r.value];
  if (r.template != null) return [tr("шаблон"), r.template];
  return [tr("Регулярное выражение"), r.regex];
}

const selectedRuleState = () => $('#rules-state input:checked');
const scopeInputs = [...$('#rules-scope').querySelectorAll('input')];
let ruleScope = sessionStorage.getItem('kaponir-rules-scope');
let ruleSection = 'rules';
let catalogSets = [];

function chooseRuleScope(scope, remember = true) {
  const input = scopeInputs.find(input => input.value === scope);
  if (!input) return;
  ruleScope = input.value;
  input.checked = true;
  if (remember) sessionStorage.setItem('kaponir-rules-scope', ruleScope);
  $('#rule-scope-title').textContent = SCOPE_TITLES[ruleScope];
  $('#rule-scope-title').title = input.parentElement.title;
  renderScopePanel();
  filterRules();
}
$('#rules-scope').addEventListener('change', event => chooseRuleScope(event.target.value));

const sectionTabs = [...$('#rule-sections').querySelectorAll('[role=tab]')];
const nativeFocusGroup = 'focusGroup' in HTMLElement.prototype;
function showRuleSection(section) {
  if (section === ruleSection) return;
  ruleSection = section;
  sessionStorage.setItem('kaponir-rules-section', section);
  for (const tab of sectionTabs) {
    const active = tab.dataset.section === section;
    tab.setAttribute('aria-selected', String(active));
    tab.toggleAttribute('focusgroupstart', active);
    if (nativeFocusGroup) tab.removeAttribute('tabindex');
    else tab.tabIndex = active ? 0 : -1;
    $('#scope-' + tab.dataset.section).hidden = !active;
  }
  $('#rules-new').hidden = section !== 'rules';
  renderScopePanel();
  if (catalogSets.length) filterRules();
}
for (const tab of sectionTabs) {
  tab.addEventListener('focus', () => showRuleSection(tab.dataset.section));
  tab.addEventListener('click', () => showRuleSection(tab.dataset.section));
}
if (!nativeFocusGroup) $('#rule-sections').addEventListener('keydown', event => {
  const index = sectionTabs.indexOf(event.target);
  const n = sectionTabs.length;
  const next = {ArrowLeft:(index+n-1)%n, ArrowRight:(index+1)%n, Home:0, End:n-1}[event.key];
  if (index < 0 || next === undefined) return;
  event.preventDefault();
  sectionTabs[next].focus();
});
if (nativeFocusGroup) for (const tab of sectionTabs) tab.removeAttribute('tabindex');
const savedSection = sessionStorage.getItem('kaponir-rules-section');
if (sectionTabs.some(tab => tab.dataset.section === savedSection)) showRuleSection(savedSection);

function selectRuleState(value) {
  $('#rules-state input[value="' + value + '"]').checked = true;
}
function ruleSearchText(rule) {
  return [rule.id, rulePattern(rule)[1], rule.kind, rule.kind && kindLabel(rule.kind), rule.note]
    .filter(Boolean).join(' ').toLocaleLowerCase();
}
const rulesPage = {offset:0, items:[]};
const rulesSize = $('#rules-size');
rulesSize.value = pageSize('kaponir-rules-page-size');
rulesSize.onchange = () => {
  localStorage.setItem('kaponir-rules-page-size',rulesSize.value);
  rulesPage.offset = 0;
  renderRulesPage();
};
function renderRulesPage() {
  const {items, set} = rulesPage;
  const limit = Number(rulesSize.value);
  const offset = rulesPage.offset = Math.min(rulesPage.offset,
    Math.floor(Math.max(0,items.length-1) / limit) * limit);
  const page = items.slice(offset, offset+limit);
  const table = $('#rules-list table');
  rulesPage.rows?.dispose();
  const body = h('tbody', {dataset:{scope:set.scope}});
  table.replaceChildren(table.tHead, body);
  $('#rules-list .table-wrap').hidden = !items.length;
  rulesPage.rows = pageRows(body, page.length, i => ruleRow(set, page[i].rule, page[i].index),
    {columns:4, estimate:78, virtual:limit>100});
  $('#rules-footer').hidden = !items.length;
  $('#rules-prev').disabled = offset === 0;
  $('#rules-next').disabled = offset+limit >= items.length;
  $('#rules-range').textContent = tr("{{0}}–{{1}} из {{2}}",[offset+1,offset+page.length,items.length]);
}
function goRulesPage(step) {
  rulesPage.offset += step * Number(rulesSize.value);
  renderRulesPage();
  const row = rulesPage.rows.reveal(0);
  row?.querySelector('.rule-edit')?.focus({preventScroll:true});
  row?.scrollIntoView({block:'center'});
}
$('#rules-prev').onclick = () => goRulesPage(-1);
$('#rules-next').onclick = () => goRulesPage(1);

function revealRule(scope, id, index) {
  if (scope !== rulesPage.set?.scope) return;
  const target = rulesPage.items.findIndex(entry =>
    (index == null || entry.index === index) && (entry.rule.id || 'index-'+entry.index) === id);
  if (target < 0) return;
  const limit = Number(rulesSize.value);
  const offset = Math.floor(target/limit)*limit;
  if (rulesPage.offset !== offset) {
    rulesPage.offset = offset;
    renderRulesPage();
  }
  return rulesPage.rows.reveal(target-offset);
}

function filterRules() {
  if (ruleSection !== 'rules' || !catalogSets.length) return;
  const query = $('#rules-query').value.trim().toLocaleLowerCase();
  const state = selectedRuleState().value;
  let count = 0, total = 0;
  const otherMatches = [];
  for (const set of catalogSets) {
    const scope = set.scope;
    const rules = set.file.rule || [];
    let matches = 0;
    if (scope === ruleScope || query) {
      if (set.indexLanguage !== I18N.language) {
        set.searchIndex = rules.map((rule,i) => ({rule, index:set.rule_indices[i], state:ruleState(rule),
          text:ruleSearchText(rule), value:rulePattern(rule)[1]}));
        set.indexLanguage = I18N.language;
      }
      const filter = entry => (state === 'all' || state === entry.state) && entry.text.includes(query);
      if (scope === ruleScope) {
        const signature = JSON.stringify([scope, state, query, ruleSortAscending, I18N.language]);
        if (rulesPage.set !== set || signature !== rulesPage.signature) {
          const collator = new Intl.Collator(I18N.language, {numeric:true, sensitivity:'base'});
          const items = set.searchIndex.filter(filter)
            .sort((a,b) => collator.compare(a.value, b.value) * (ruleSortAscending ? 1 : -1));
          if (signature !== rulesPage.signature) rulesPage.offset = 0;
          Object.assign(rulesPage, {set,signature,items});
          renderRulesPage();
        }
        count = matches = rulesPage.items.length;
        total = rules.length;
      } else {
        matches = set.searchIndex.filter(filter).length;
        if (matches) otherMatches.push([scope, matches]);
      }
    }
    const stats = $('#rules-scope input[value="' + scope + '"]').parentElement.querySelector('small');
    stats.textContent = query
      ? tr("Совпадений · {{0}} из {{1}}", [number(matches), number(rules.length)])
      : tr("Правил {{0}} · доменов {{1}}", [number(rules.length), number(set.file.corp.domains.length + (set.file.corp.rule?.length || 0))]);
  }
  if (ruleSection !== 'rules') return;
  $('#rules-match-count').textContent = tr("Показано {{0}} из {{1}}", [number(count), number(total)]);
  $('#rules-clear').hidden = !query && state === 'mask';
  $('#rules-list .table-wrap').hidden = count === 0;
  const empty = $('#rules-empty');
  empty.hidden = count > 0;
  if (count) return;
  empty.querySelector('strong').textContent = tr(total ? "В этой группе нет правил по выбранным фильтрам" : "В этой группе пока нет правил");
  const links = $('#rules-other-matches');
  links.replaceChildren();
  if (!query && total && state !== 'all') {
    links.append(h('button', {type:'button', class:'text-button', onclick:() => {
      selectRuleState('all'); filterRules(); selectedRuleState().focus();
    }}, tr("Показать все правила группы")));
  }
  if (otherMatches.length) links.append(h('p', {}, tr("Совпадения в других группах")),
    ...otherMatches.map(([scope, matches]) => h('button', {type:'button', class:'text-button', onclick:() => {
      chooseRuleScope(scope); $('#rules-query').focus();
    }}, SCOPE_TITLES[scope] + ' · ' + number(matches))));
}
function resetRuleFilters() {
  $('#rules-query').value = '';
  selectRuleState('mask');
  filterRules();
  $('#rules-query').focus();
}
$('#rules-clear').onclick = resetRuleFilters;
let ruleFilterFrame = 0;
$('#rules-query').addEventListener('input', () => {
  cancelAnimationFrame(ruleFilterFrame);
  ruleFilterFrame = requestAnimationFrame(filterRules);
});
$('#rules-state').addEventListener('change', filterRules);

let ruleSortAscending = true;
$('#rules-sort').onclick = () => {
  ruleSortAscending = !ruleSortAscending;
  $('#rules-sort').closest('th').setAttribute('aria-sort', ruleSortAscending ? 'ascending' : 'descending');
  $('#rules-sort-arrow').textContent = ruleSortAscending ? '↑' : '↓';
  filterRules();
};

function downloadJson(text, name) {
  const url = URL.createObjectURL(new Blob([text], {type:'application/json'}));
  const link = h('a', {href:url, download:name});
  document.body.append(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}
$('#rules-export').onclick = async (event) => {
  const button = event.currentTarget;
  button.disabled = true;
  try {
    const sets = await api('/api/v1/ui/rules');
    const rules = Object.fromEntries(sets.map(({scope, file}) => [scope, file]));
    downloadJson(JSON.stringify({format:'kaponir-rules', version:1, rules}, null, 2) + '\n', 'kaponir-rules.json');
    toast(tr("Файл со всеми правилами готов"));
  } catch (error) { fail(error); }
  finally { button.disabled = !info.editable; }
};

const ruleDelete = $('#rule-delete');
let deleteTarget;
function confirmRuleDelete(set, index, value, fromAudit = false) {
  deleteTarget = {scope:set.scope, index, revision:set.revision, fromAudit};
  const memory = set.scope === 'memory';
  $('#rule-delete-title').textContent = tr(memory ? "Удалить значение из памяти?" : "Удалить правило?");
  ruleDelete.querySelector('[value=delete]').textContent = tr(memory ? "Удалить из памяти" : "Удалить правило");
  $('#rule-delete-scope').textContent = memory
    ? tr("Kaponir забудет это значение во всех сессиях. Старые токены по-прежнему можно раскрыть.")
    : tr("Правило будет удалено из области «{{0}}».", [scopeLabel(set.scope)]);
  $('#rule-delete-value').textContent = value;
  $('#rule-delete-error').textContent = '';
  ruleDelete.showModal();
}
ruleDelete.querySelector('form').addEventListener('submit', async (event) => {
  if (event.submitter?.value !== 'delete') return;
  event.preventDefault();
  const button = event.submitter;
  if (button.disabled) return;
  const {scope, index, revision, fromAudit} = deleteTarget;
  const memory = scope === 'memory';
  const focusList = () => $(fromAudit ? '#audit-refresh' : ruleSection === 'domains' ? '#domain-'+scope : '#rules-query')?.focus({preventScroll:true});
  button.disabled = true;
  try {
    if (memory) {
      await api('/api/v1/ui/rules/audit/memory', {method:'DELETE', body:{ids:[index],revision}});
    } else {
      await api('/api/v1/ui/rules/' + scope + '/' + index + '?revision=' + encodeURIComponent(revision), {method:'DELETE'});
    }
    ruleDelete.close();
    if (!memory) await afterRulesChanged();
    else if (fromAudit) await loadAudit();
    focusList();
    toast(tr(memory ? "Значение удалено из памяти сессий" : "Правило удалено"));
  } catch (error) {
    if (['rule_list_changed', 'memory changed; refresh the audit'].includes(error.messageKey)) {
      ruleDelete.close();
      await (fromAudit ? loadAudit() : loadRules()).catch(fail);
      focusList();
      fail(error);
    } else if (ruleDelete.open) {
      $('#rule-delete-error').textContent = error.message;
    } else {
      fail(error);
    }
  } finally { button.disabled = false; }
});

function ruleState(rule) {
  return rule.disabled ? 'disabled' : rule.action || 'mask';
}

function editRuleOnRowClick(event) {
  if (event.target.closest('button, a, input, select, textarea, label') || !window.getSelection()?.isCollapsed) return;
  const button = $('.rule-edit', event.currentTarget);
  button.focus({preventScroll:true});
  button.click();
}

function ruleEditButton(value, open, content) {
  return h('button', {class:'rule-edit text-button', type:'button', 'aria-label':tr("Изменить правило «{{0}}»", [value]),
    'aria-haspopup':'dialog', 'aria-controls':'rule-editor', onclick:open}, content);
}

function ruleRow(set, rule, index) {
  const [type, value] = rulePattern(rule);
  const action = rule.action || 'mask';
  const state = ruleState(rule);
  const flags = [type];
  if (rule.enforced) flags.push(tr("Запрет переопределения"));
  if (rule.case_sensitive) flags.push(tr("Учитывать регистр"));
  if (rule.strategy) flags.push(rule.strategy === 'variable' ? tr("Переменная") : rule.strategy.toUpperCase());
  const source = /^(learn-|review-|discovery-)/.test(rule.id || '');
  const edit = () => rule.match_type === "email" ? showRuleSection("mail") : openRuleEditor(set.scope, {rule, index, revision:set.revision});
  return h('tr', {id:'rule-'+set.scope+'-'+(rule.id || 'index-'+index), tabindex:-1,
      dataset:{ruleSearch:ruleSearchText(rule), value, scope:set.scope, state, ruleIndex:index},
      onclick:editRuleOnRowClick},
    h('td', {class:'rule-subject'}, ruleEditButton(value, edit, h('strong', {class:'mono', title:rule.id || ''}, value)),
      h('small', {}, flags.join(' · ')), rule.note ? h('span', {class:'rule-note'}, rule.note) : null,
      source ? workButton('Исходные находки', () => openRuleFindings(rule.id, set.scope), 'text-button') : null),
    h('td', {}, h('span', {class:'rule-action '+state}, tr(action === 'keep' ? 'Оставлять открытым' : 'Маскировать')),
      rule.disabled ? h('small', {class:'rule-off'}, tr('Отключено')) : null),
    h('td', {}, action === 'mask' ? kindBadge(rule.kind) : '—'),
    h('td', {class:'rule-row-actions'}, h('button', {class:'text-button rule-remove', type:'button',
      'aria-label':tr("Удалить правило «{{0}}»", [value]), onclick:() => confirmRuleDelete(set, index, value)}, tr("Удалить"))));
}
let previewSequence = 0;
function resetRulePreview() {
  ++previewSequence;
  $('#rf-test-status').textContent = '';
  $('#rf-test-result').replaceChildren();
  $('#rf-test-result').hidden = true;
}
rf.addEventListener('input', resetRulePreview);
rf.addEventListener('change', resetRulePreview);
$('#rf-example').onclick = () => {
  const [pattern, sample] = RULE_EXAMPLES[F.ptype.value];
  F.pattern.value = pattern;
  $('#rf-sample').value = sample;
  F.pattern.setCustomValidity('');
  resetRulePreview();
};
$('#rf-try').onclick = async () => {
  resetRulePreview();
  const request = previewSequence;
  const status = $('#rf-test-status');
  const sample = $('#rf-sample').value;
  if (!sample || !F.pattern.value.trim()) {
    status.textContent = tr('Введите правило и текст для проверки или подставьте пример.');
    return;
  }
  status.textContent = tr('Проверяем…');
  try {
    const rule = {[F.ptype.value]:F.pattern.value, kind:F.kind.value.trim() || 'CUSTOM',
      action:F.action.value, case_sensitive:F.case_sensitive.checked};
    const {spans} = await api('/api/v1/ui/rules/preview', {method:'POST', body:{scope:F.scope.value, rule, text:sample}});
    if (request !== previewSequence) return;
    status.textContent = spans.length ? tr('Участков, на которые действует это правило: {{0}}', [spans.length]) : tr('Совпадений нет');
    if (!spans.length) return;
    const bytes = new TextEncoder().encode(sample);
    const decoder = new TextDecoder();
    const slice = (a,b) => decoder.decode(bytes.subarray(a,b));
    const output = $('#rf-test-result');
    let at = 0;
    for (const [begin,end] of spans) {
      if (end <= at) continue;
      if (at < begin) output.append(slice(at,begin));
      output.append(h('mark', {}, slice(Math.max(begin,at),end)));
      at = end;
    }
    output.append(slice(at));
    output.hidden = false;
  } catch (error) { if (request === previewSequence) status.textContent = error.message; }
};

let rulesLoad = 0;
async function loadRules() {
  const request = ++rulesLoad;
  const table = $('#rules-list table');
  const notice = $('#rules-notice');
  if (!info.editable) {
    catalogSets = [];
    rulesPage.rows?.dispose();
    Object.assign(rulesPage,{set:null, items:[], offset:0});
    table.replaceChildren(table.tHead);
    $('#rules-domains').replaceChildren();
    $('#rules-workspace').hidden = true;
    notice.textContent = tr("Этот сервер не управляет правилами (запущен без каталога правил).");
    notice.hidden = false;
    return;
  }
  const list = $('#rules-list');
  rulesPage.rows?.refresh?.();
  const placeholder = !catalogSets.length && skeleton('rows', 10);
  if (placeholder) {
    $('#rules-workspace').hidden = false;
    list.append(placeholder);
  }
  list.setAttribute('aria-busy','true');
  let sets;
  try {
    sets = await panelRead('/api/v1/ui/rules');
  } catch (error) {
    if (request !== rulesLoad || error.name === 'AbortError') return;
    notice.replaceChildren(error.message, h('button',{class:'text-button',onclick:loadRules},tr('Повторить')));
    notice.hidden = false;
    return;
  } finally {
    if (placeholder) placeholder.remove();
    if (request === rulesLoad) list.setAttribute('aria-busy','false');
  }
  if (request !== rulesLoad || $('#tab-rules').hidden || rulesView !== 'list') return;
  const groups = scopeInputs.map(input => {
    const scope = input.value;
    const set = sets.find(set => set.scope === scope) || {scope, file:{rule:[], corp:{domains:[]}}, rule_indices:[], domain_indices:[], domain_hosts:[]};
    input.parentElement.title = set.location || '';
    const previous = catalogSets.find(group => group.scope === scope);
    return set.revision && previous?.revision === set.revision ? previous : set;
  });
  catalogSets = groups;
  if (!groups.some(set => set.scope === ruleScope)) {
    const initial = groups.find(set => set.file.rule?.some(r => !r.disabled && r.action !== 'keep')) ||
      groups.find(set => set.file.rule?.length || set.file.corp.domains.length || set.file.corp.rule?.length);
    ruleScope = initial?.scope || 'personal';
  }
  chooseRuleScope(ruleScope, false);
  notice.hidden = true;
  $('#rules-workspace').hidden = false;
}

function renderScopePanel() {
  if (ruleSection === 'mail') {
    const set = catalogSets.find(s => s.scope === ruleScope);
    const host = $('#scope-mail');
    if (set && (host.dataset.scope !== ruleScope || host.dataset.revision !== set.revision || host.dataset.language !== I18N.language)) {
      host.replaceChildren(mailPanel(set));
      Object.assign(host.dataset, {scope:ruleScope,revision:set.revision || "",language:I18N.language});
    }
    return;
  }
  if (ruleSection !== 'domains') return;
  const set = catalogSets.find(set => set.scope === ruleScope);
  if (!set) return;
  const container = $('#rules-domains');
  const panel = container.querySelector('[data-scope="' + ruleScope + '"]');
  if (!panel || !set.revision || panel.dataset.revision !== set.revision || panel.dataset.language !== I18N.language) {
    const next = domainPanel(set, panel);
    Object.assign(next.dataset, {revision:set.revision || '', language:I18N.language});
    if (panel) panel.replaceWith(next); else container.append(next);
  }
  for (const group of container.children) group.hidden = group.dataset.scope !== ruleScope;
}

async function saveMailRules(scope, values, options = {}) {
  const result = await api('/api/v1/ui/rules/'+scope+'/emails', {method:'POST', body:{values, ...options}});
  if (options.preview == null) {
    await afterRulesChanged();
    toast(tr("Правила почты сохранены · {{0}}", [SCOPE_TITLES[scope]]));
  }
  return result;
}

function mailPanel(set) {
  const values = h("textarea", {rows:4, spellcheck:false, placeholder:"@example.net\nalerts@example.org"});
  const sample = h("textarea", {rows:2, spellcheck:false}, "monitor@example.net, alerts@example.org");
  const mandatory = h("input",{type:"checkbox"});
  const preview = h("output",{class:"mono","aria-live":"polite"});
  const panel = h("fieldset", {class:"domain-editor mail-editor"});
  async function submit(test) {
    const list = values.value.split(/[\s,;]+/).filter(Boolean);
    const options = {revision:set.revision, enforced:mandatory.checked};
    if (test) options.preview = sample.value;
    panel.disabled = true;
    try {
      const result = await saveMailRules(set.scope,list,options);
      if (test) preview.textContent = result.text;
      else values.value = "";
    } catch (e) {
      if (e.messageKey === "invalid_email_rule") preview.textContent = tr("Укажите до 1000 адресов или доменов с @, по одному в строке.");
      else throw e;
    } finally { panel.disabled = false; }
  }
  const list = h("ul", {class:"scope-domain-list"});
  for (const [offset,rule] of (set.file.rule || []).entries()) {
    if (rule.match_type !== "email") continue;
    const index = set.rule_indices[offset];
    list.append(h("li", {}, h("code", {class:"domain-name"},rule.value),
      rule.enforced ? h("small",{},tr("Запрет переопределения")) : null,
      workButton(rule.disabled ? "Включить" : "Отключить",async () => {
        await api("/api/v1/ui/rules/audit", {method:"PUT",body:{scope:set.scope,indices:[index],revision:set.revision,disabled:!rule.disabled}});
        await afterRulesChanged();
      }), workButton("Удалить",()=>confirmRuleDelete(set,index,rule.value))));
  }
  panel.append(h("p",{class:"hint"},tr("Укажите адрес или @домен в каждой строке. Правило скрывает адрес целиком. Поддомены и сайты не затрагиваются.")),
    h("label",{class:"field"},tr("Адреса и домены"),values),
    h("label",{class:"check",hidden:set.scope!=="global"},mandatory,tr("Запрет переопределения")),
    h("label",{class:"field"},tr("Текст для проверки"),sample),
    h("div",{class:"decision-actions"},workButton("Проверить",()=>submit(true),"secondary"),
      workButton("Добавить правила",()=>submit(false),"primary")),preview,list);
  values.oninput = sample.oninput = () => { preview.textContent = ""; };
  return panel;
}

function normalizeDomain(value) {
  return value.trim().replace(/^\.+|\.+$/g, '').toLowerCase();
}

function validateDomain(input, domain, set, original = null) {
  let error = '';
  if (!domain.includes('.') || /[\s/:@"']/.test(domain)) {
    error = tr("Введите домен без протокола и пути, например company.example");
  } else if (domain !== normalizeDomain(original || '') &&
      [...set.file.corp.domains, ...set.domain_hosts].some(saved => normalizeDomain(saved) === domain)) {
    error = tr("Этот домен уже есть в выбранной группе");
  }
  input.setCustomValidity(error);
}

function writeDomains(set, domains) {
  const query = set.revision ? '?revision=' + encodeURIComponent(set.revision) : '';
  return api('/api/v1/ui/rules/' + set.scope + '/domains' + query, {method:'PUT', body:{domains}});
}

function domainPanel(set, previous) {
  const domains = set.file.corp.domains;
  const id = 'domain-' + set.scope;
  const inputAttrs = {name:'domain', required:true, spellcheck:'false', autocapitalize:'none', autocorrect:'off'};
  const input = h('input', {...inputAttrs, id, placeholder:'company.example', value:previous?.querySelector('.domain-add input').value || ''});
  const preview = h('div', {class:'domain-preview'});
  function updatePreview() {
    input.setCustomValidity('');
    const sample = normalizeDomain(input.value.trim() || domains[0] || set.domain_hosts[0] || 'company.example');
    preview.hidden = !sample.includes('.') || /[\s/:@]/.test(sample);
    preview.replaceChildren(h('span', {}, tr("Пример маскирования")), h('code', {}, 'git.' + sample),
      h('span', {}, '→'), h('code', {class:'masked'}, 'anon-sub-1.anon-dom-1'));
  }
  input.addEventListener('input', updatePreview);
  updatePreview();
  const form = h('form', {class:'domain-add', onsubmit:event => {
    event.preventDefault();
    const domain = normalizeDomain(input.value);
    validateDomain(input, domain, set);
    if (input.reportValidity()) save([...domains, domain], "Домен добавлен в группу «{{0}}»", () => {
      input.value = '';
      updatePreview();
    });
  }}, h('label', {class:'field', for:id}, h('span', {}, tr("Домен")), input),
    h('button', {class:'primary', type:'submit'}, tr("Добавить домен")));

  let editing;
  const previousEdit = previous?.querySelector('.domain-rename');
  const list = h('ul', {class:'scope-domain-list'});
  for (const domain of domains) {
    const row = h('li', {});
    const edit = h('button', {type:'button', class:'domain-name text-button',
      'aria-label':tr("Изменить домен «{{0}}»", [domain]), onclick:() => startEdit(domain, true)}, h('code', {}, domain));
    const remove = h('button', {type:'button', class:'domain-remove', title:tr("Удалить ") + domain, 'aria-label':tr("Удалить ") + domain,
      onclick:() => save(domains.filter(d => d !== domain), "Домен удалён из группы «{{0}}»")}, "×");
    function closeEdit(focus) {
      editing = null;
      row.replaceChildren(edit, remove);
      if (focus) edit.focus();
    }
    function startEdit(draft, focus) {
      editing?.(false);
      editing = closeEdit;
      const field = h('input', {...inputAttrs, value:draft, 'aria-label':tr("Изменить домен «{{0}}»", [domain])});
      field.addEventListener('input', () => field.setCustomValidity(''));
      const rename = h('form', {class:'domain-rename', dataset:{original:domain}, onsubmit:event => {
        event.preventDefault();
        const next = normalizeDomain(field.value);
        validateDomain(field, next, set, domain);
        if (!field.reportValidity()) return;
        if (next === domain) return closeEdit(true);
        save(domains.map(d => d === domain ? next : d), "Домен обновлён в группе «{{0}}»", () => closeEdit(false), next);
      }, onkeydown:event => {
        if (event.key === 'Escape') { event.preventDefault(); closeEdit(true); }
      }}, field, h('button', {class:'primary', type:'submit'}, tr("Сохранить изменения")),
        h('button', {type:'button', class:'secondary', onclick:() => closeEdit(true)}, tr("Отмена")));
      row.replaceChildren(rename);
      if (focus) { field.focus(); field.select(); }
    }
    row.append(edit, remove);
    list.append(row);
    if (previousEdit?.dataset.original === domain) startEdit(previousEdit.elements.domain.value, false);
  }
  for (const [offset, rule] of (set.file.corp.rule || []).entries()) {
    const index = set.domain_indices[offset];
    const [type, value] = rulePattern(rule);
    const edit = h('button', {type:'button', class:'domain-name text-button', 'aria-label':tr("Изменить правило «{{0}}»", [value]),
      'aria-haspopup':'dialog', title:rule.note || value, onclick:() => openRuleEditor(set.scope, {rule, index, revision:set.revision})},
      h('code', {}, value));
    const state = rule.disabled ? tr("Отключено") : rule.action === 'keep' ? tr("Оставлять открытым") : null;
    const detail = [rule.regex || rule.template ? type : null, state].filter(Boolean).join(' · ');
    list.append(h('li', {dataset:{ruleIndex:index}}, edit, detail ? h('small', {class:'hint'}, detail) : null,
      h('button', {type:'button', class:'domain-remove', title:tr("Удалить ") + value, 'aria-label':tr("Удалить ") + value,
        onclick:() => confirmRuleDelete(set, index, value)}, "×")));
  }
  const panel = h('fieldset', {class:'domain-editor', dataset:{scope:set.scope}},
    h('legend', {class:'sr-only'}, tr("Правила доменов")), form,
    list.childElementCount ? list : h('p', {class:'hint'}, tr("В этой группе пока нет доменов")), preview);
  async function save(next, message, onSaved, renamed) {
    if (panel.disabled) return;
    panel.disabled = true;
    try {
      await writeDomains(set, next);
      onSaved?.();
      await afterRulesChanged();
      toast(tr(message, [SCOPE_TITLES[set.scope]]));
    } catch (error) {
      if (error.messageKey === 'rule_list_changed') {
        await loadRules().catch(fail);
        toast(tr("Список доменов обновлён. Проверьте его и повторите действие."), true);
      } else fail(error);
    } finally {
      panel.disabled = false;
      if (document.activeElement === document.body && ruleScope === set.scope && ruleSection === 'domains' &&
          !$('#tab-rules').hidden && !$('#rules-catalog').hidden) {
        const currentInput = document.getElementById(id);
        const current = currentInput?.closest('.domain-editor');
        const target = renamed && [...(current?.querySelectorAll('.domain-name') || [])].find(button => button.textContent === renamed);
        (current?.querySelector('.domain-rename input') || target || currentInput)?.focus({preventScroll:true});
      }
    }
  }
  return panel;
}

const PUBLIC_PACKS = {
  'effect-dist-paths-v2': ['Файлы Effect', 'Одно исключение для всех путей к файлам внутри node_modules/effect/dist/. Каталоги выше node_modules и секреты проверяются как раньше.', 'folder'],
  'effect-types-v1': ['Файлы типов Effect (старый список)', 'Пропускает опубликованные файлы типов в node_modules/effect/dist/. Домашний каталог и путь проекта проверяются отдельно.', 'folder'],
  'effect-nested-types-v1': ['Вложенные модули Effect (старый список)', 'Распознаёт файлы типов во вложенных каталогах Effect по точному пути. Можно включить независимо от основного пакета.', 'folder'],
  'developer-docs-v1': ['Домены документации разработчика', 'Распознаёт домены из списка как публичные. Корпоративное правило домена имеет приоритет. Путь и параметры URL проверяются отдельно.', 'globe'],
  'filename-extensions-v1': ['Расширения файлов', 'Пропускает только эвристическое совпадение по имени файла выбранного формата. Содержимое, другие части пути и явные правила проверяются как обычно.', 'file-code'],
  'linux-commands-v1': ['Стандартные команды Linux', 'Фоновый анализ пропускает соседние строки списка известных команд /usr/bin. Отдельная команда или путь в аргументе остаются на проверке.', 'terminal'],
};
const DATA_PACK_NAMES = {
  'secrets':'Секреты', 'lang-en':'Английский язык', 'lang-ru':'Русский язык', 'domain-tech':'Техническая лексика',
  'domain-web':'Доменные зоны и адреса', 'region-ru':'Российские реквизиты',
};
let packsRequest = 0;
let packSaving = false;

function packCard(pack, isPublic, expanded, editable) {
  const key = isPublic ? 'public/' + pack.id : pack.key;
  const [title, description, symbol] = isPublic ? PUBLIC_PACKS[pack.id] || [] : [DATA_PACK_NAMES[pack.key], pack.description];
  const name = tr(title || pack.id);
  const button = h('button', {type:'button', class:'pack-switch', role:'switch',
    'aria-checked':String(pack.enabled), 'aria-label':name, disabled:!editable || packSaving,
    onclick:() => savePack(key, !pack.enabled)},
    h('span', {class:'pack-switch-state'}, tr(pack.enabled ? 'Включён' : 'Выключен')),
    h('span', {class:'pack-switch-track', 'aria-hidden':'true'}));
  const card = h('article', {class:'panel pack-card', dataset:{key}},
    h('header', {class:'pack-card-heading'}, h('h3', {}, symbol && icon(symbol), name), button),
    h('p', {}, tr(description || 'Пользовательский словарь из каталога пакета.')));
  if (isPublic) {
    const selected = Array.isArray(pack.selected) ? pack.entries.filter(ext => pack.selected.includes(ext)) : null;
    const count = selected ? tr('{{0}} из {{1}}', [selected.length, pack.entries.length]) : pack.entries.length;
    const details = h('details', {}, h('summary', {}, tr('Состав пакета'),
      h('span', {class:'pack-count'}, count), h('span', {class:'sr-only'}, name), icon('chevron')));
    const render = () => {
      if (!details.open || details.children.length > 1) return;
      if (selected) {
        const options = h('fieldset', {class:'pack-extensions'}, h('legend', {class:'sr-only'}, tr('Форматы файлов')));
        for (const ext of pack.entries) {
          const input = h('input', {type:'checkbox', checked:selected.includes(ext),
            disabled:!editable || packSaving, 'data-pack-extension':ext,
            onchange:ev => savePack(key, ev.target.checked, ext)});
          options.append(h('label', {class:'check'}, input, h('code', {}, '.' + ext)));
        }
        details.append(options);
      } else {
        const prefix = pack.legacy ? 'node_modules/' : '';
        details.append(h('ul', {class:'pack-entries', tabindex:pack.legacy ? 0 : null},
          pack.entries.map(entry => h('li', {}, h('code', {}, prefix + entry)))));
      }
    };
    details.addEventListener('toggle', render);
    details.open = expanded;
    render();
    card.append(details);
  } else if (pack.version) card.append(h('small', {class:'pack-meta'}, pack.id + ' · v' + pack.version));
  return card;
}

async function loadPackCatalog() {
  const request = ++packsRequest;
  const status = $('#packs-status');
  const placeholder = !$('#data-pack-list').childElementCount && skeleton('jobs',5);
  if (placeholder) status.after(placeholder);
  $('#rules-packs').setAttribute('aria-busy','true');
  try {
    const data = await panelRead('/api/v1/ui/rule-packs');
    if (request !== packsRequest) return;
    // Keep the long legacy lists together, below the current exceptions.
    data.public.sort((a, b) => Number(a.legacy) - Number(b.legacy));
    for (const [list, packs, section, isPublic] of [
      [$('#public-pack-list'), data.public, $('#public-pack-section'), true],
      [$('#data-pack-list'), data.data, $('#data-pack-section'), false],
    ]) {
      const expanded = new Set([...list.querySelectorAll('details[open]')].map(el => el.closest('article').dataset.key));
      const focused = document.activeElement;
      const focusKey = focused.closest('.pack-card')?.dataset.key;
      const focusPart = focused.matches('summary') ? 'summary' : packControlSelector(focused.dataset.packExtension);
      list.replaceChildren(...packs.map(p => packCard(p, isPublic, expanded.has('public/' + p.id), data.editable)));
      section.hidden = !packs.length;
      if (focusKey && document.activeElement === document.body)
        [...list.children].find(el => el.dataset.key === focusKey)?.querySelector(focusPart)?.focus({preventScroll:true});
    }
    status.textContent = data.editable ? '' : tr('Этот сервер показывает загруженные пакеты в режиме просмотра.');
  } catch (error) {
    if (request !== packsRequest || error.name === 'AbortError') return;
    status.textContent = error.message;
    for (const b of $('#rules-packs').querySelectorAll('[role=switch], [data-pack-extension]')) b.disabled = true;
    status.append(' ', h('button', {type:'button', class:'text-button', onclick:loadPackCatalog}, tr('Повторить')));
  } finally {
    if (placeholder) placeholder.remove();
    if (request === packsRequest) $('#rules-packs').setAttribute('aria-busy','false');
  }
}

function packControlSelector(extension) {
  return extension ? '[data-pack-extension="' + CSS.escape(extension) + '"]' : '[role=switch]';
}

async function savePack(key, enabled, extension) {
  if (packSaving) return;
  packSaving = true;
  const root = $('#rules-packs');
  for (const b of root.querySelectorAll('[role=switch], [data-pack-extension]')) b.disabled = true;
  try {
    await api('/api/v1/ui/rule-packs', {method:'PUT', body:{key:extension ? key + '/' + extension : key, enabled}});
    await afterRulesChanged();
  } catch (error) { fail(error); }
  finally {
    packSaving = false;
    await loadPackCatalog();
    if (!root.hidden && !$('#tab-rules').hidden && document.activeElement === document.body)
      [...root.querySelectorAll('.pack-card')].find(c => c.dataset.key === key)?.querySelector(packControlSelector(extension))?.focus({preventScroll:true});
  }
}

// ---------- старт ----------

function refreshFilePickers() {
  for (const input of document.querySelectorAll('input[type="file"]')) {
    let picker = input.closest('.file-picker');
    if (!picker) {
      picker = h('span', {class: 'file-picker'}, h('span', {class: 'file-button', 'aria-hidden': 'true'}),
        h('span', {class: 'file-name', 'aria-hidden': 'true'}));
      input.before(picker); picker.append(input);
      input.addEventListener('change', refreshFilePickers);
    }
    picker.querySelector('.file-button').textContent = tr(input.multiple ? 'Выбрать файлы' : 'Выбрать файл');
    const names = Array.from(input.files, file => file.name);
    const caption = picker.querySelector('.file-name');
    caption.textContent = names.length > 1 ? tr('Выбрано файлов: {{0}}', [names.length]) : names[0] || tr(input.multiple ? 'Файлы не выбраны' : 'Файл не выбран');
    caption.title = names.join(', ');
  }
}

async function startApp() {
  refreshFilePickers();
  initialInfo = loadInfo().catch(fail).finally(() => { initialInfo = null; });
  const tab = location.hash.slice(1);
  const ready = showTab(tab || 'overview', false);
  renderAdhoc();
  renderMask();
  await ready;
}


// ---------- мониторинг ----------
async function loadMetrics() {
  const button = $('#metrics-refresh');
  button.disabled = true;
  try {
    const m = await panelRead('/api/v1/ui/metrics');
    const e = m.engine;
    const rows = [[tr("Операция"), tr("Вызовы"), tr("Ошибки"), tr("Среднее время, мс"),
      ...["p50", "p95", "p99"].map(key => key + ", " + tr("мс"))]];
    const duration = new Intl.NumberFormat(I18N.language, { minimumFractionDigits: 2, maximumFractionDigits: 2 });
    for (const [name, op] of [[tr("HTTP до заголовков ответа"), m.http], [tr("Маскирование"), e.mask], [tr("Восстановление фрагментов"), e.restore], [tr("Батчи S1"), e.s1]]) {
      rows.push([
        name,
        number(op.calls),
        number(op.errors),
        op.calls ? duration.format(op.duration_us / op.calls / 1000) : '—',
        ...[op.p50_us, op.p95_us, op.p99_us].map(us => op.calls && us != null ? duration.format(us / 1000) : '—'),
      ]);
    }
    const table = ([head, ...body]) => h('table', {},
      h('thead', {}, h('tr', {}, ...head.map(label => h('th', { scope: 'col' }, label)))),
      h('tbody', {}, ...body.map(([name, ...values]) => h('tr', {},
        h('th', { scope: 'row' }, name),
        ...values.map((v, i) => h('td', { dataset: { label: head[i + 1] } },
          typeof v === 'number' ? number(v) : v))))));
    $('#metrics-content').replaceChildren(table(rows));
    $('#metrics-counters').replaceChildren(table([
      [tr("Показатель"), tr("Количество")], [tr("Замены"), e.replacements], [tr("Восстановленные значения"), e.restored],
      [tr("Неизвестные токены"), e.unknown_tokens], [tr("Отказы доступа к токенам"), e.denied_tokens],
      [tr("Кандидаты S1"), e.s1_candidates], [tr("Сбои потока провайдера"), m.stream_errors]
    ]));
    const codes = { timeout: tr("Истёк срок ожидания"), provider_error: tr("Ошибка провайдера"), invalid_response: tr("Некорректные оценки") };
    $('#metrics-events').replaceChildren(e.recent_s1_failures.length
      ? table([[tr("Время"), tr("Причина")], ...e.recent_s1_failures.slice().reverse().map(x => [new Date(x.unix_ms).toLocaleString(I18N.language), codes[x.code] || x.code])])
      : h('div', { class: 'empty-state' }, icon('shield'), h('strong', {}, tr("Сбоев S1 с запуска сервера не зарегистрировано."))));
    $('#metrics-status').textContent = tr("Обновлено: {{0}}. Сервер работает {{1}} с.", [new Date().toLocaleTimeString(I18N.language), m.uptime_seconds]);
  } catch (e) {
    if (e.name === 'AbortError') return;
    $('#metrics-status').textContent = tr("Не удалось обновить данные. Показанные ранее значения могут быть устаревшими.");
    throw e;
  } finally { button.disabled = false; }
}
$('#metrics-refresh').addEventListener('click', () => loadMetrics().catch(fail));

function relocalizeConstants() {
  Object.assign(SCOPE_NAMES, { global: tr("корпоративный"), team: tr("команда"), personal: tr("личный") });
  Object.assign(SCOPE_TITLES, { global: tr("Корпоративные правила"), team: tr("Правила команды"), personal: tr("Личные правила") });
  Object.assign(VERDICTS, { mask: tr("маскировать"), keep: tr("оставить"), uncertain: tr("спорно") });

}
