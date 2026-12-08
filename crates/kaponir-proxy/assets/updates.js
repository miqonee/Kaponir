'use strict';

const CommunityUpdates = (() => {
  const endpoint = '/api/v1/ui/updates';
  const repository = 'https://github.com/miqonee/Kaponir';
  const releases = repository + '/releases';
  const active = new Set(['queued', 'installing', 'restarting']);
  const reasons = {
    source: 'Обновите исходники, пересоберите Kaponir и перезапустите его. Чтобы устанавливать будущие обновления кнопкой, перейдите на официальный подписанный релиз.',
    manual: 'Эту установку нужно обновить способом, которым она была установлена.',
    agent: 'Подключите службу обновления на хосте Docker Compose.',
    migration: 'Для этой версии нужна миграция данных.',
    current: 'Установлена актуальная версия.',
    check_failed: 'Не удалось проверить релиз.',
    disabled: 'Обновления через веб-интерфейс выключены.',
  };
  const guideSections = {
    source: 'сборка-из-исходников',
    manual: 'самостоятельный-бинарник',
    agent: 'docker-compose',
    migration: 'обновить-установку',
  };
  const phases = {
    queued: 'Запрос передан службе обновления.',
    cancelled: 'Обновление отменено до начала установки.',
    installing: 'Идёт установка версии {{0}}.',
    restarting: 'Сервис перезапускается.',
    succeeded: 'Версия {{0}} установлена.',
    rolled_back: 'Предыдущая версия восстановлена и работает.',
    failed: 'Установить обновление не удалось.',
    recovery_required: 'Проверьте журнал восстановления на хосте.',
  };
  let state, timer, started = false, busy = false, generation = 0, networkIssue = false, notifyCheck = false;
  const text = (selector, value) => {
    const el = $(selector);
    if (el.textContent !== value) el.textContent = value;
  };
  const releaseUrl = version => releases + '/tag/v' + encodeURIComponent(version);
  const noteLink = path => /^(?:(?:pull|issues)\/\d+|compare\/[A-Za-z0-9._-]+|commit\/[a-f0-9]{7,40}|releases\/tag\/v\d+\.\d+\.\d+)$/.test(path);

  // A small preview of GitHub's Markdown. Release notes never become HTML,
  // images or arbitrary destinations. The real release page has full Markdown.
  function inlineNotes(value) {
    const parts = [];
    let start = 0;
    const markup = /\x60([^\x60\n]{1,256})\x60|\*\*([^*\n]{1,256})\*\*|\[([^\[\]\n]{1,256})\]\(([^()\s]{1,512})\)|(https:\/\/github\.com\/miqonee\/Kaponir\/[^\s<>]{1,512})/g;
    for (const match of value.matchAll(markup)) {
      parts.push(value.slice(start, match.index));
      const [, code, bold, label, linked, bare] = match;
      if (code) parts.push(h('code', {}, code));
      else if (bold) parts.push(h('strong', {}, bold));
      else {
        const url = linked || bare.replace(/[.,;!?)]*$/, '');
        const path = url.startsWith(repository + '/') ? url.slice(repository.length + 1) : '';
        if (noteLink(path)) {
          const name = label || (/^(?:pull|issues)\//.test(path) ? '#' + path.split('/')[1] : path.split('/').at(-1));
          parts.push(h('a', {href: url, target: '_blank', rel: 'noopener noreferrer'}, name));
          if (bare) parts.push(bare.slice(url.length));
        } else {
          parts.push(label || bare);
        }
      }
      start = match.index + match[0].length;
    }
    parts.push(value.slice(start));
    return parts;
  }

  function noteBlocks(markdown) {
    const blocks = [];
    let paragraph = [], list, fence, code = [];
    function finishParagraph() {
      if (paragraph.length) blocks.push(h('p', {}, inlineNotes(paragraph.join(' '))));
      paragraph = [];
    }
    function finishCode() {
      blocks.push(h('pre', {}, h('code', {}, code.join('\n'))));
      fence = null;
      code = [];
    }
    for (const raw of markdown.split('\n')) {
      const line = raw.trim();
      if (fence) {
        if (line.startsWith(fence) && [...line].every(ch => ch === fence[0])) finishCode();
        else code.push(raw);
        continue;
      }
      if (/^<!-- kaponir-community [a-f0-9]{40} -->$/.test(line)) continue;
      const codeStart = line.match(/^(\x60{3,}|~{3,})(?:\s*[\w+-]+)?$/);
      const heading = line.match(/^#{1,6}\s+(.+)$/);
      const item = line.match(/^([-*+]|\d+[.)])\s+(.+)$/);
      if (codeStart || heading || item || !line) finishParagraph();
      if (!item) list = null;
      if (codeStart) fence = codeStart[1];
      else if (heading) blocks.push(h('h4', {}, inlineNotes(heading[1])));
      else if (item) {
        const tag = /^\d/.test(item[1]) ? 'ol' : 'ul';
        if (!list || list.localName !== tag) {
          list = h(tag);
          blocks.push(list);
        }
        list.append(h('li', {}, inlineNotes(item[2])));
      } else if (line) paragraph.push(line);
    }
    if (fence) finishCode();
    finishParagraph();
    return blocks;
  }

  let shownNotes;
  function renderChangelog() {
    const target = state?.latest || (state?.official ? state.installed : null);
    const valid = typeof target === 'string' && /^(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)$/.test(target);
    const notes = valid && state?.changelog?.version === target ? state.changelog : null;
    const body = typeof notes?.body === 'string' ? notes.body : null;
    const el = $('#update-notes-body');
    if (shownNotes !== body) {
      el.replaceChildren(...noteBlocks(body || ''));
      shownNotes = body;
    }
    const version = state?.latest
      ? 'Доступный релиз · v{{0}}'
      : 'Установленный релиз · v{{0}}';
    text('#update-notes-version', valid ? tr(version, [target]) : '');
    $('#update-notes-version').hidden = !valid;
    const link = $('#update-notes-link');
    link.href = valid ? releaseUrl(target) : releases;
    text('#update-notes-link', tr(valid ? 'Релиз на GitHub' : 'Все релизы на GitHub'));
    const cached = notes?.cached || (networkIssue && body !== null);
    let message = '';
    if (el.childElementCount) {
      if (cached) message = 'Показана сохранённая копия заметок.';
    } else if (body !== null) {
      message = cached ? 'В сохранённой записи для этого релиза нет заметок.' : 'К этому релизу нет заметок.';
    } else if (state && !state.enabled) {
      message = 'Чтобы загрузить заметки, включите проверки релизов.';
    } else if (networkIssue || state?.error || (state?.last_success && !state.checking)) {
      message = 'Не удалось загрузить заметки. Их можно открыть на GitHub.';
    } else {
      message = 'Заметки появятся после проверки релиза.';
    }
    text('#update-notes-status', message ? tr(message) : '');
  }

  function render() {
    renderChangelog();
    if (!state) return;
    const job = state.operation;
    const running = active.has(job?.phase);
    const recovery = job?.phase === 'recovery_required';
    const offer = state.enabled && state.can_install && !running && !recovery;
    const sidebar = $('#sidebar-update'), install = $('#update-install');
    const version = installedVersionLabel(state.installed, state.official);
    const label = tr('Обновить до v{{0}}', [state.latest]);
    let caption = version, name = tr('{{0}} — проверить обновления', [version]);
    if (running) caption = name = tr('Идёт обновление');
    else if (!state.enabled) name = version + ' · ' + tr(reasons.disabled);
    else if (state.checking) caption = name = tr('Проверяем обновления…');
    else if (offer) caption = name = label;
    text('#sidebar-update', caption);
    sidebar.title = name;
    sidebar.setAttribute('aria-label', name);
    sidebar.classList.toggle('available', offer && !state.checking);
    sidebar.disabled = !state.enabled || running || busy || state.checking;
    install.hidden = !offer;
    install.disabled = busy || state.checking;
    text('#update-install', label);
    text('#update-installed', version);
    text('#update-latest-label', tr(state.official ? 'Доступная версия' : 'Релиз на GitHub'));
    text('#update-latest', state.latest ? 'v' + state.latest : '—');
    const release = $('#update-latest');
    if (state.latest) release.href = releaseUrl(state.latest);
    else release.removeAttribute('href');
    text('#update-last', state.last_success ? new Date(state.last_success * 1000).toLocaleString(I18N.language) : '—');
    if (!busy) {
      $('#update-mode').value = state.mode;
      $('#update-enabled').checked = state.enabled;
    }
    $('#update-enabled').disabled = busy;
    $('#update-mode').disabled = busy || !state.enabled;
    $('#update-progress').hidden = !(state.checking || running);
    $('#update-check').disabled = busy || !state.enabled || state.checking;
    const section = guideSections[state.reason];
    const guide = $('#update-guide');
    guide.hidden = !section && !recovery;
    guide.hash = recovery ? '' : section || '';
    const sidebarGuide = $('#sidebar-update-guide');
    sidebarGuide.hidden = !state.enabled || running || !(recovery || (section && state.latest));
    if (!sidebarGuide.hidden) {
      const caption = recovery ? tr('Восстановление обновления') : tr('Как обновить · v{{0}}', [state.latest]);
      text('#sidebar-update-guide', caption);
    }
    const messages = [];
    if (job && phases[job.phase]) messages.push(tr(phases[job.phase], [job.version]));
    if (!running && reasons[state.reason]) messages.push(tr(reasons[state.reason]));
    if (state.error) {
      const at = state.last_check ? new Date(state.last_check * 1000).toLocaleString(I18N.language) + ' · ' : '';
      messages.push(at + state.error);
    }
    if (job?.detail) messages.push(job.detail);
    if (networkIssue) messages.push(tr('Ожидаем подключения к сервису.'));
    text('#update-message', messages.join(' '));
  }
  function receive(next) {
    state = next;
    networkIssue = false;
    if (notifyCheck && !state.checking) {
      notifyCheck = false;
      if (!state.enabled) return;
      let result = tr(reasons.current);
      if (state.error) result = tr(reasons.check_failed);
      else if (state.operation?.phase === 'recovery_required') result = tr(phases.recovery_required);
      else if (state.latest) {
        result = tr(state.official ? 'Доступна версия v{{0}}.' : 'Опубликован релиз v{{0}}.', [state.latest]);
        if (guideSections[state.reason]) result += ' ' + tr(reasons[state.reason]);
      }
      toast(result, Boolean(state.error));
    }
  }
  function schedule() {
    clearTimeout(timer);
    if (document.hidden) return;
    const fast = state?.checking || active.has(state?.operation?.phase) || networkIssue;
    timer = setTimeout(refresh, fast ? 1500 : 30000);
  }
  async function refresh() {
    if (busy || document.hidden) return;
    const request = ++generation;
    try {
      const next = await api(endpoint, {timeoutMs: 6000});
      if (request !== generation) return;
      if (state && state.installed !== next.installed && next.official) {
        location.reload();
        return;
      }
      receive(next);
    } catch {
      if (request !== generation) return;
      networkIssue = true;
      if (!state) text('#update-message', tr('Ожидаем подключения к сервису.'));
    } finally {
      if (request === generation) { render(); schedule(); }
    }
  }
  async function change(path, method, body) {
    if (busy) return;
    ++generation;
    busy = true;
    render();
    clearTimeout(timer);
    try {
      receive(await api(endpoint + path, {method, body}));
    } catch (error) {
      if (path === '/check') notifyCheck = false;
      toast(error.message, true);
    }
    finally { busy = false; render(); schedule(); }
  }
  function install() {
    if (state?.can_install) void change('/install', 'POST', {version: state.latest});
  }
  function start(version, official) {
    if (started) return;
    started = true;
    const sidebar = $('#sidebar-update');
    text('#sidebar-update', installedVersionLabel(version, official));
    sidebar.disabled = true;
    sidebar.hidden = false;
    $('#update-check').addEventListener('click', () => change('/check', 'POST', {}));
    $('#update-mode').addEventListener('change', e => change('', 'PUT', {mode: e.target.value}));
    $('#update-enabled').addEventListener('change', e => change('', 'PUT', {enabled: e.target.checked}));
    sidebar.addEventListener('click', () => {
      if (state?.can_install && state.operation?.phase !== 'recovery_required') {
        install();
      } else {
        notifyCheck = true;
        void change('/check', 'POST', {});
      }
    });
    $('#update-install').addEventListener('click', install);
    document.addEventListener('visibilitychange', () => { if (!document.hidden) void refresh(); });
    window.addEventListener('hashchange', () => { if (location.hash === '#admin') void refresh(); });
    void refresh();
  }
  return {start, render};
})();
