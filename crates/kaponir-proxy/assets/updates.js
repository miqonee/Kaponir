'use strict';

const CommunityUpdates = (() => {
  const endpoint = '/api/v1/ui/updates';
  const active = new Set(['queued', 'installing', 'restarting']);
  const reasons = {
    source: 'Для обновления сборки из исходников перейдите на подписанный выпуск.',
    manual: 'Эту установку нужно обновить способом, которым она была установлена.',
    agent: 'Подключите службу обновления на хосте Docker Compose.',
    migration: 'Для этой версии нужна миграция данных.',
    current: 'Установлена актуальная версия.',
    check_failed: 'Не удалось проверить релиз.',
    disabled: 'Обновления через веб-интерфейс выключены.',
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
  function render() {
    if (!state) return;
    const job = state.operation;
    const running = active.has(job?.phase);
    const offer = state.enabled && state.can_install && !running && job?.phase !== 'recovery_required';
    const sidebar = $('#sidebar-update'), install = $('#update-install');
    const version = 'v' + state.installed;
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
    text('#update-installed', state.official ? 'v' + state.installed : tr('Сборка из исходников · {{0}}', [state.installed]));
    text('#update-latest', state.latest ? 'v' + state.latest : '—');
    text('#update-last', state.last_success ? new Date(state.last_success * 1000).toLocaleString(I18N.language) : '—');
    if (!busy) {
      $('#update-mode').value = state.mode;
      $('#update-enabled').checked = state.enabled;
    }
    $('#update-enabled').disabled = busy;
    $('#update-mode').disabled = busy || !state.enabled;
    $('#update-progress').hidden = !(state.checking || running);
    $('#update-check').disabled = busy || !state.enabled || state.checking;
    $('#update-guide').hidden = !['source', 'manual', 'agent', 'migration'].includes(state.reason) &&
      job?.phase !== 'recovery_required';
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
      const result = state.error ? tr(reasons.check_failed)
        : state.latest ? tr('Доступна версия v{{0}}.', [state.latest]) : tr(reasons.current);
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
  function start(version) {
    if (started) return;
    started = true;
    const sidebar = $('#sidebar-update');
    text('#sidebar-update', 'v' + version);
    sidebar.hidden = false;
    $('#update-check').addEventListener('click', () => change('/check', 'POST', {}));
    $('#update-mode').addEventListener('change', e => change('', 'PUT', {mode: e.target.value}));
    $('#update-enabled').addEventListener('change', e => change('', 'PUT', {enabled: e.target.checked}));
    sidebar.addEventListener('click', () => {
      if (state.can_install && state.operation?.phase !== 'recovery_required') {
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
