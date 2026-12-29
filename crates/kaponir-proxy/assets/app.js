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
  if (!$('#tab-overview').hidden) $('#welcome-banner').hidden = info.provider_configured === true || SetupWizard.complete;
  if (!$('#tab-review').hidden && ReviewUI.data && !ReviewUI.stale && !ReviewUI.busy && initialInfo) renderReviewSelection();
}

const TABS = { mask: () => maskRulesDirty ? runMask() : null, restore: () => {}, review: () => Promise.all([loadJournal(), loadInfo()]), rules: () => RuleCatalog.loadRules(), discover: () => { Discovery.renderDiscover(); return Discovery.loadSearchMethod(); }, metrics: () => loadMetrics() };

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
  if (!$('#tab-rules').hidden && RuleAudit.view === 'list') refreshes.push(RuleCatalog.loadRules());
  if (!$('#tab-rules').hidden && RuleAudit.view === 'audit') refreshes.push(RuleAudit.loadAudit());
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
