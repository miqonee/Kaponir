// Same-origin, lazy settings editor for the Community console and the Enterprise team page.
// Only capability results returned by the server can enable a route.
export function mountDocuments(
  root,
  { locale, request, editable = true, team = false, changed = () => {}, saved = () => {} },
) {
  const t = (ru, en) => (locale === 'ru' ? ru : en);
  const style = new URL('documents.css', import.meta.url);
  if (!document.querySelector('link[data-kpn-docs]')) {
    const link = document.createElement('link');
    link.rel = 'stylesheet';
    link.href = style.href;
    link.dataset.kpnDocs = '';
    document.head.append(link);
  }
  function el(name, cls, ...children) {
    const node = document.createElement(name);
    if (cls) node.className = cls;
    node.append(...children);
    return node;
  }
  const button = (label, click, cls = '') => {
    const node = el('button', cls, label);
    node.type = 'button';
    node.onclick = click;
    return node;
  };
  const field = (label, input) => el('label', 'kd-field', el('span', '', label), input);
  const select = (entries, value, update) => {
    const node = el('select');
    entries.forEach(([key, name]) => node.add(new Option(name, key)));
    node.value = value;
    node.onchange = () => {
      update(node.value);
      mark();
      render();
    };
    return node;
  };
  function number(value, min, max, update) {
    const n = el('input');
    n.type = 'number';
    n.min = min;
    n.max = max;
    n.value = value;
    n.required = true;
    n.oninput = () => {
      update(n.valueAsNumber);
      mark();
    };
    return n;
  }
  const modes = [
    ['disabled', t('Выключена', 'Disabled')],
    ['auto', 'Auto'],
    ['tools', 'Tools'],
    ['native', 'Native'],
  ];
  const modeName = (key) => (key === 'native' ? 'Native' : 'Tools');
  const errors = {
    document_tool_not_called: t(
      'Модель ответила без вызова функции',
      'Model replied without a function call',
    ),
    document_refused: t('Модель отказалась обработать пример', 'Model refused the sample'),
    document_incomplete: t('Модель не завершила ответ', 'Model response was truncated'),
    invalid_document_reply: t(
      'Правка не подтверждена. Проверьте ответ модели.',
      'Could not confirm the requested edit. Check the model response.',
    ),
    document_provider_error: t(
      'Провайдер не принял запрос или не ответил',
      'Provider rejected the request or did not respond',
    ),
    document_provider_auth: t(
      'Проверьте ключ и доступ к модели',
      'Check provider credentials and model access',
    ),
    document_provider_busy: t('Провайдер ограничил частоту запросов', 'Provider rate limit reached'),
    document_worker_unavailable: t(
      'Обработчик недоступен. Проверьте Python и версию шлюза.',
      'Worker unavailable. Check Python and the gateway version.',
    ),
    document_isolation_unavailable: t(
      'Для изоляции нужны Linux и libseccomp2',
      'Isolation requires Linux and libseccomp2',
    ),
    document_policy_invalid: t('Проверьте внешнюю политику установки', 'Check the installation policy'),
    document_capacity: t('Все обработчики заняты', 'All workers are busy'),
    document_route_denied: t(
      'Маршрут запрещён политикой установки',
      'Installation policy blocks this route',
    ),
    document_mode_unavailable: t(
      'Проверьте разрешения режима и лимит Native',
      'Check mode permissions and the Native size limit',
    ),
    invalid_document_settings: t(
      'Проверьте подключение, модель и форматы. Не дублируйте один формат для той же модели и подключения.',
      'Check connection, model and formats. Each format can only occur once per connection and model.',
    ),
    document_settings_changed: t(
      'Настройки изменились. Обновите данные.',
      'Settings changed. Reload the page.',
    ),
    document_check_busy: t('Проверка уже выполняется', 'A check is already in progress'),
    probe_worker_timeout: t(
      'Истекло время проверки. Попробуйте повторить позже.',
      'Check timed out. Please retry later.',
    ),
    probe_worker_unavailable: t('Нет доступной HTTP-реплики', 'No HTTP replica is available'),
  };
  let live = true,
    state,
    testing = false,
    dirty = false,
    busy = false,
    stop = false;
  const editor = el('div', 'kd-editor');
  const status = el('div', 'kd-status');
  status.setAttribute('role', 'status');
  const form = el('fieldset', 'kd-form');
  const reload = button(t('Обновить', 'Reload'), () => {
    if (!dirty || confirm(t('Сбросить несохранённые изменения?', 'Discard unsaved changes?'))) load();
  });
  const save = button(t('Сохранить настройки', 'Save settings'), persist, 'kd-primary');
  const stopBtn = button(t('Остановить после текущей проверки', 'Stop after this check'), () => {
    stop = true;
    stopBtn.disabled = true;
  });
  const actions = el('div', 'kd-actions', status, stopBtn, reload, save);
  editor.append(form, actions);
  root.replaceChildren(editor);
  const info = (msg, error = false) => {
    status.textContent = msg;
    status.classList.toggle('kd-error', error);
  };
  function controls() {
    save.disabled = busy || !editable || !dirty;
    reload.disabled = busy;
    stopBtn.hidden = !busy || !testing;
    form.disabled = busy || !editable;
    form.querySelectorAll('[data-check]').forEach((b) => (b.disabled = dirty));
  }
  function mark() {
    dirty = true;
    changed(true);
    controls();
    info(t('Сохраните изменения перед проверкой', 'Save changes before testing'));
  }
  function accept(next) {
    state = next;
    dirty = false;
    changed(false);
    render();
  }
  async function perform(task, isCheck = false) {
    if (busy || !live) return;
    busy = true;
    testing = isCheck;
    stop = false;
    stopBtn.disabled = false;
    controls();
    try {
      await task();
    } catch (e) {
      if (live)
        info(
          errors[e.code || e.messageKey || e.message] ||
            t(
              'Не удалось выполнить запрос. Обновите данные и повторите.',
              'Request failed. Reload and try again.',
            ),
          true,
        );
    } finally {
      busy = false;
      if (live) controls();
    }
  }
  function load() {
    return perform(async () => {
      info(t('Загружаем настройки…', 'Loading settings…'));
      const result = await request('');
      if (!live) return;
      accept(result);
      info(editable ? '' : t('Доступно только чтение', 'Read only'));
    });
  }
  function persist() {
    if (![...form.querySelectorAll('input, select')].every((n) => n.reportValidity())) return;
    const { mode, jobs, revision, routes } = state.settings;
    const rules = routes.map((r) => r.rule);
    if (
      rules.some((r) => !r.formats.length || !r.allow.length || !r.model.trim()) ||
      (!rules.length && mode !== 'disabled')
    )
      return info(
        t(
          'Укажите подключение, модель, форматы и способы обработки',
          'Choose a connection, model, formats and methods',
        ),
        true,
      );
    return perform(async () => {
      const result = await request('', { mode, jobs, revision, rules });
      if (!live) return;
      accept(result);
      saved(mode);
      info(t('Настройки сохранены', 'Settings saved'));
    });
  }
  function checkButton(text, tasks) {
    const btn = button(
      text,
      () =>
        perform(async () => {
          const count = tasks.reduce((n, p) => n + (p.mode === 'tools' ? 2 : 1), 0);
          if (
            count > 2 &&
            !confirm(
              t(
                'Отправить до ' + count + ' платных тестовых запросов?',
                'Send up to ' + count + ' potentially billable test requests?',
              ),
            )
          )
            return;
          let passed = 0,
            done = 0;
          for (const task of tasks) {
            if (!live || stop || !root.isConnected) break;
            info(
              t('Проверяем ', 'Testing ') +
                task.format.toUpperCase() +
                ' · ' +
                modeName(task.mode) +
                '  (' +
                (done + 1) +
                '/' +
                tasks.length +
                ')',
            );
            const next = await request('/check', { ...task, revision: state.settings.revision });
            if (!live) return;
            accept(next);
            const proof = state.settings.routes[task.index].checks.find(
              (c) => c.format === task.format && c.mode === task.mode,
            );
            done++;
            if (proof?.ok) passed++;
          }
          info(
            t('Подтверждено ', 'Verified ') +
              passed +
              ' / ' +
              done +
              (stop ? t(' · Остановлено', ' · Stopped') : ''),
            passed !== done,
          );
        }, true),
      'kd-test',
    );
    btn.dataset.check = '';
    return btn;
  }
  function routePanel(binding, index) {
    const r = binding.rule,
      { connections, formats } = state;
    const conn = connections.find((c) => c.id === r.connection);
    const panel = el('section', 'kd-card');
    const title = el('h3', '', t('Маршрут ', 'Route ') + (index + 1));
    const del = button(
      t('Удалить', 'Remove'),
      () => {
        state.settings.routes.splice(index, 1);
        mark();
        render();
      },
      'kd-delete',
    );
    panel.append(el('div', 'kd-row', title, del));
    const choices = connections.map((c) => [c.id, c.name === c.id ? c.name : c.name + ' · ' + c.id]);
    if (!conn) choices.unshift([r.connection, r.connection + ' · ' + t('Недоступно', 'Unavailable')]);
    const connection = select(choices, r.connection, (id) => {
      r.connection = id;
      r.model = '';
      binding.checks = [];
    });
    const model = el('input');
    model.required = true;
    model.maxLength = 240;
    model.value = r.model;
    model.placeholder = t('Выберите или введите ID модели', 'Select or enter model ID');
    const list = el('datalist');
    list.id = 'kd-models-' + index;
    for (const id of conn?.models || []) list.append(new Option(id, id));
    model.setAttribute('list', list.id);
    model.oninput = () => {
      r.model = model.value.trim();
      model.setCustomValidity(
        conn && !conn.all_models && !conn.models.includes(r.model)
          ? t('Выберите доступную модель', 'Select an available model')
          : '',
      );
      mark();
      panel.querySelectorAll('.kd-proof').forEach((n) => {
        n.textContent = '—';
        n.className = 'kd-proof';
      });
    };
    const modelField = field(t('Модель', 'Model'), model);
    modelField.append(list);
    panel.append(el('div', 'kd-grid', field(t('Подключение', 'Connection'), connection), modelField));
    if (conn) panel.append(el('div', 'kd-endpoint', conn.endpoint));
    const stale = binding.endpoint && binding.endpoint !== conn?.endpoint;
    if (stale)
      panel.append(
        el(
          'div',
          'kd-error',
          t(
            'Адрес изменился. Сохраните настройки и повторите проверку.',
            'Endpoint changed. Save and test again.',
          ),
        ),
      );
    if (conn && !conn.all_models && !conn.models.includes(r.model) && r.model)
      panel.append(
        el(
          'div',
          'kd-error',
          t(
            'Модель недоступна. Выберите модель из списка.',
            'Model unavailable. Choose a listed model.',
          ),
        ),
      );
    const methods = el('div', 'kd-list');
    function toggle(key, label, group) {
      const box = el('input');
      box.type = 'checkbox';
      box.checked = group.includes(key);
      box.onchange = () => {
        if (box.checked) group.push(key);
        else group.splice(group.indexOf(key), 1);
        if (!r.allow.includes(r.prefer)) r.prefer = r.allow[0] || 'tools';
        mark();
        render();
      };
      return el('label', 'kd-check', box, label);
    }
    const allowed = el('div', 'kd-list');
    for (const m of ['tools', 'native']) allowed.append(toggle(m, modeName(m), r.allow));
    const preference = select(
      r.allow.map((m) => [m, modeName(m)]),
      r.prefer,
      (v) => (r.prefer = v),
    );
    preference.disabled = r.allow.length < 2;
    const limit = number(r.native_max_bytes / 1024, 0, 2048, (v) => (r.native_max_bytes = v * 1024));
    limit.disabled = !r.allow.includes('native');
    const formatRow = el('div', 'kd-list');
    for (const f of formats) formatRow.append(toggle(f, f.toUpperCase(), r.formats));
    panel.append(el('div', 'kd-field', el('span', '', t('Форматы', 'Formats')), formatRow));
    methods.append(
      el('div', 'kd-field', el('span', '', t('Разрешённые способы', 'Allowed methods')), allowed),
      field(t('Приоритет Auto', 'Auto preference'), preference),
      field(t('Лимит Native, КиБ', 'Native limit, KiB'), limit),
    );
    panel.append(methods);
    const matrix = el('div', 'kd-matrix'),
      tasks = [];
    const toolsOff = conn?.no_tools.includes(r.model);
    if (toolsOff && r.allow.includes('tools'))
      panel.append(
        el(
          'div',
          'kd-error',
          t(
            'В каталоге модели выключены функции. Отключите Tools или обновите каталог.',
            'The model catalog disables tools. Disable Tools or update the catalog.',
          ),
        ),
      );
    for (const format of r.formats)
      for (const mode of r.allow) {
        const task = { index, format, mode };
        tasks.push(task);
        const proof =
          stale || dirty ? null : binding.checks.find((c) => c.mode === mode && c.format === format);
        const label = el('strong', '', format.toUpperCase() + ' · ' + modeName(mode));
        const result = el(
          'span',
          'kd-proof',
          !proof
            ? t('Не проверено', 'Not tested')
            : proof.ok
              ? t('Совместимо', 'Compatible')
              : errors[proof.error] || t('Не подтверждено', 'Unconfirmed'),
        );
        if (proof) {
          result.classList.add(proof.ok ? 'kd-ok' : 'kd-error');
          result.append(
            el(
              'small',
              '',
              String(proof.latency_ms) +
                t(' мс · ', ' ms · ') +
                new Date(proof.at * 1000).toLocaleString(locale),
            ),
          );
        }
        const check = checkButton(t('Проверить', 'Test'), [task]);
        check.setAttribute('aria-label', check.textContent + ' ' + label.textContent);
        matrix.append(el('div', 'kd-result', label, result, check));
      }
    if (tasks.length) {
      const all = checkButton(t('Проверить совместимость', 'Check compatibility'), tasks);
      panel.append(
        el('div', 'kd-row', el('h4', '', t('Совместимость модели', 'Model compatibility')), all),
        matrix,
      );
    }
    return panel;
  }
  function render() {
    const { settings, connections } = state;
    const mode = select(modes, settings.mode, (v) => (settings.mode = v));
    const jobs = number(settings.jobs, 1, state.max_jobs, (v) => (settings.jobs = v));
    const intro = el(
      'section',
      'kd-card',
      el(
        'h2',
        '',
        team
          ? t('Обработка документов', 'Document processing')
          : t('Режим обработки', 'Processing mode'),
      ),
      el(
        'div',
        'kd-grid',
        field(t('Режим', 'Mode'), mode),
        field(
          (team
            ? t('Заданий команды на реплику', 'Team jobs per replica')
            : t('Параллельные задания', 'Concurrent jobs')) +
            ' (1–' +
            state.max_jobs +
            ')',
          jobs,
        ),
      ),
      el(
        'p',
        '',
        t(
          'Auto выбирает подтверждённый способ для выбранной модели и формата. Tools применяет правки локально. Native отправляет упрощённую замаскированную копию.',
          'Auto picks a verified method for the model and format. Tools applies edits locally. Native sends a simplified masked copy.',
        ),
      ),
      el(
        'p',
        '',
        t(
          'Формулы и изображения остаются локально и требуют Tools. Один файл без стриминга, до 2 МиБ целиком или до 4 МиБ при выборе диапазона Word или Excel.',
          'Formulas and images remain local and require Tools. One file without streaming, up to 2 MiB or 4 MiB with a Word or Excel range.',
        ),
      ),
    );
    if (!settings.revision && state.external)
      intro.append(
        el(
          'p',
          'kd-notice',
          t(
            'Пока действуют правила из файла. Первое сохранение применит и эти настройки. Проверьте выбранный режим.',
            'The file policy is active. Saving for the first time will apply these settings too. Review the mode.',
          ),
        ),
      );
    else if (team)
      intro.append(
        el(
          'p',
          'kd-notice',
          t(
            'Действуют разрешения команды и ограничения HTTP-реплики. При наличии внешней политики её ограничения сохраняются.',
            'Team access and HTTP replica limits apply. An installed policy remains in effect.',
          ),
        ),
      );
    else if (state.external)
      intro.append(
        el(
          'p',
          'kd-notice',
          t(
            'Установлена внешняя политика. Сохранённые правила могут только сузить её разрешения.',
            'An external policy is installed. Saved rules may only narrow its permissions.',
          ),
        ),
      );
    if (
      settings.mode !== 'disabled' &&
      !settings.routes.some(
        (b) =>
          connections.some((c) => c.id === b.rule.connection && c.endpoint === b.endpoint) &&
          b.checks.some((c) => c.ok && (settings.mode === 'auto' || c.mode === settings.mode)),
      )
    ) {
      intro.append(
        el(
          'p',
          'kd-notice',
          t(
            'Нет подтверждённых маршрутов для этого режима. Сохраните настройки и проверьте модель.',
            'No verified routes for this mode. Save settings and test the model.',
          ),
        ),
      );
    }
    const add = button(t('Добавить маршрут', 'Add route'), () => {
      const c = connections[0];
      settings.routes.push({
        checks: [],
        rule: {
          connection: c.id,
          model: '',
          formats: ['docx', 'xlsx'],
          allow: ['tools'],
          prefer: 'tools',
          native_max_bytes: 1048576,
        },
      });
      mark();
      render();
    });
    add.disabled = !connections.length || settings.routes.length >= 64;
    form.replaceChildren(
      intro,
      el('div', 'kd-row', el('h3', '', t('Подключения и модели', 'Connections and models')), add),
    );
    if (!connections.length)
      form.append(
        el(
          'p',
          'kd-notice',
          t(
            'Сначала разрешите подключение OpenAI Chat Completions с доступной моделью.',
            'Enable an OpenAI Chat Completions connection with an accessible model first.',
          ),
        ),
      );
    else if (!settings.routes.length)
      form.append(
        el(
          'p',
          'kd-notice',
          t(
            'Добавьте маршрут, выберите форматы и сохраните. Проверять модель можно при выключенной обработке.',
            'Add a route, select formats and save. You can test a model while processing is disabled.',
          ),
        ),
      );
    form.append(
      el(
        'p',
        'kd-hint',
        t(
          'Проверка использует только синтетические данные. Для каждого формата Tools отправит до двух запросов, Native один. Поставщик может списать оплату.',
          'Checks use synthetic data only. Per format, Tools sends up to two requests and Native sends one. Provider charges may apply.',
        ),
      ),
    );
    settings.routes.forEach((b, i) => form.append(routePanel(b, i)));
    controls();
  }
  load();
  return () => {
    live = false;
    stop = true;
  };
}
