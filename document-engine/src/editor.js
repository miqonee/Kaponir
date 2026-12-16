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
  let guideOpen = false;
  function modeGuide(mode) {
    const methods = el('div', 'kd-guide');
    for (const [key, label, text] of [
      [
        'auto',
        'Auto',
        t(
          'Kaponir учитывает результаты проверки модели, формат, размер и содержимое файла. Если подходят и Tools, и Native, действует приоритет маршрута.',
          'Kaponir considers the model checks, file format, size and contents. If both Tools and Native qualify, the route preference decides.',
        ),
      ],
      [
        'tools',
        'Tools',
        t(
          'Модель получает замаскированные поля без файла и вызывает функцию со списком правок.',
          'The model receives masked fields without the file and calls a function with a list of edits.',
        ),
      ],
      [
        'native',
        'Native',
        t(
          'Kaponir маскирует данные и создаёт новый файл того же формата. Модель редактирует этот файл и возвращает его в Kaponir.',
          'Kaponir masks the data and builds a new file in the same format. The model edits that file and sends it back to Kaponir.',
        ),
      ],
    ]) {
      methods.append(
        el('div', key === mode ? 'kd-current' : '', el('h4', '', label), el('p', '', text)),
      );
    }
    const details = el(
      'details',
      'kd-details',
      el('summary', '', t('Как Auto выбирает способ', 'How Auto chooses a method')),
      el(
        'ol',
        '',
        el(
          'li',
          '',
          t(
            'До отправки Kaponir оставляет только разрешённые способы, которые прошли проверку для этого подключения, модели и формата.',
            'Before sending anything, Kaponir keeps only methods allowed and verified for this connection, model and format.',
          ),
        ),
        el(
          'li',
          '',
          t(
            'Native подходит для простых файлов, если оригинал и копия укладываются в лимит. Для Excel с формулами, файлов с изображениями, выбранных диапазонов и обработки по частям доступен только Tools, даже при приоритете Native.',
            'Excel formulas, embedded images, selected ranges and multi-part edits require Tools, even if Native is preferred. Native requires a simple layout and both files must fit the size limit.',
          ),
        ),
        el(
          'li',
          '',
          t(
            'Если подходит один способ, Kaponir использует его. Если ни один не подходит, Kaponir отклоняет запрос до отправки документа.',
            'If just one method qualifies, Kaponir uses it. If neither qualifies, Kaponir rejects the request before sending the document.',
          ),
        ),
      ),
      el(
        'p',
        '',
        t(
          'После ошибки у провайдера Kaponir не отправляет документ повторно. В режимах Tools и Native используется только указанный способ.',
          'Kaponir never resends the document after a provider error. Tools and Native modes use only the specified method.',
        ),
      ),
    );
    details.open = guideOpen;
    details.ontoggle = () => {
      if (details.isConnected) guideOpen = details.open;
    };
    return el(
      'div',
      'kd-explainer',
      methods,
      el(
        'p',
        'kd-local',
        t(
          'Оригинал остаётся в Kaponir. В обоих режимах шлюз проверяет правки и вносит их в оригинал, сохраняя защищённые данные, форматирование, формулы и изображения.',
          'The original stays in Kaponir. With either method, Kaponir validates the edits and applies them to the original, preserving protected data, formatting, formulas and images.',
        ),
      ),
      details,
    );
  }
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
    document_provider_busy: t(
      'Провайдер ограничил частоту запросов',
      'Provider rate limit reached',
    ),
    document_worker_unavailable: t(
      'Обработчик недоступен. Проверьте Python и версию шлюза.',
      'Worker unavailable. Check Python and the gateway version.',
    ),
    document_isolation_unavailable: t(
      'Для изоляции нужны Linux и libseccomp2',
      'Isolation requires Linux and libseccomp2',
    ),
    document_policy_invalid: t(
      'Проверьте внешнюю политику установки',
      'Check the installation policy',
    ),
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
    provider_auth_failed: t('Проверьте ключ подключения', 'Check the connection credentials'),
    provider_models_unsupported: t(
      'У провайдера нет каталога. Введите ID модели для проверки.',
      'No provider catalog. Enter a model ID to test.',
    ),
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
  // Catalogs and the model being inspected are UI state, never route permissions.
  const catalogs = new Map();
  const inspecting = new Map();
  const validModel = (id) =>
    id &&
    id !== '*' &&
    id.trim() === id &&
    !/[\u0000-\u001f\u007f-\u009f]/.test(id) &&
    new TextEncoder().encode(id).length <= 240;
  const editor = el('div', 'kd-editor');
  const status = el('div', 'kd-status');
  status.setAttribute('role', 'status');
  const form = el('fieldset', 'kd-form');
  const reload = button(t('Обновить', 'Reload'), () => {
    if (!dirty || confirm(t('Сбросить несохранённые изменения?', 'Discard unsaved changes?')))
      load();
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
    form
      .querySelectorAll('[data-check]')
      .forEach((b) => (b.disabled = dirty || b.dataset.check === 'blocked'));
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
  async function perform(task, isCheck = false, fallback) {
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
            fallback ||
            t(
              'Не удалось выполнить запрос. Обновите данные и повторите.',
              'Request failed. Reload and try again.',
            ),
          true,
        );
    } finally {
      if (live && isCheck) render();
      busy = false;
      if (live) controls();
    }
  }
  function load() {
    return perform(async () => {
      info(t('Загружаем настройки…', 'Loading settings…'));
      const result = await request('');
      if (!live) return;
      catalogs.clear();
      inspecting.clear();
      accept(result);
      info(editable ? '' : t('Доступно только чтение', 'Read only'));
    });
  }
  function persist() {
    if (![...form.querySelectorAll('input, select')].every((n) => n.reportValidity())) return;
    const { mode, jobs, revision, routes, limits } = state.settings;
    const rules = routes.map((r) => r.rule);
    if (
      rules.some(
        (r) => !r.formats.length || !r.allow.length || (!r.all_models && !validModel(r.model)),
      ) ||
      (!rules.length && mode !== 'disabled')
    )
      return info(
        t(
          'Укажите подключение, модель, форматы и способы обработки',
          'Choose a connection, model, formats and methods',
        ),
        true,
      );
    for (const [index, r] of rules.entries()) {
      const other = rules.findIndex(
        (s, i) =>
          i < index &&
          s.connection === r.connection &&
          (s.all_models || r.all_models || s.model === r.model) &&
          r.formats.some((f) => s.formats.includes(f)),
      );
      if (other >= 0)
        return info(
          t(
            'Маршруты ' +
              (other + 1) +
              ' и ' +
              (index + 1) +
              ' пересекаются. Оставьте каждый формат для одной модели только в одном маршруте.',
            'Routes ' +
              (other + 1) +
              ' and ' +
              (index + 1) +
              ' overlap. Use only one route per connection, model and format.',
          ),
          true,
        );
    }
    return perform(async () => {
      const result = await request('', { mode, jobs, revision, rules, limits });
      if (!live) return;
      accept(result);
      saved(mode);
      info(t('Настройки сохранены', 'Settings saved'));
    });
  }
  function checkButton(text, tasks, bulk = false) {
    const btn = button(
      text,
      () =>
        perform(async () => {
          const count = tasks.reduce((n, p) => n + (p.mode === 'tools' ? 2 : 1), 0);
          if (
            (bulk || count > 2) &&
            !confirm(
              t(
                (bulk
                  ? 'Моделей в проверке — ' + new Set(tasks.map((p) => p.model)).size + '. '
                  : '') +
                  'Отправить до ' +
                  count +
                  ' тестовых запросов? Провайдер может списать оплату.',
                (bulk ? 'Models to test — ' + new Set(tasks.map((p) => p.model)).size + '. ' : '') +
                  'Send up to ' +
                  count +
                  ' potentially billable test requests?',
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
                (task.model ? task.model + ' · ' : '') +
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
            state = next;
            const proof = state.settings.routes[task.index].checks.find(
              (c) =>
                (!task.model || c.model === task.model) &&
                c.format === task.format &&
                c.mode === task.mode,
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
    btn.dataset.check = tasks.length ? '' : 'blocked';
    return btn;
  }
  function loadCatalog(conn) {
    return perform(
      async () => {
        info(t('Запрашиваем список моделей…', 'Loading model catalog…'));
        const catalog = await request('/models', { connection: conn.id });
        if (!live) return;
        if (catalog.endpoint !== conn.endpoint) throw new Error('document_settings_changed');
        catalogs.set(conn.id, catalog);
        render();
        info(
          catalog.models.length
            ? t('Моделей в каталоге — ', 'Catalog size — ') + catalog.models.length
            : t(
                'Каталог пуст. Введите ID модели для проверки.',
                'Catalog empty. Enter a model ID to test.',
              ),
        );
      },
      false,
      t(
        'Не удалось получить список. Введите ID модели для проверки.',
        'Could not load the list. Enter a model ID to test.',
      ),
    );
  }
  function compatibility(binding, index, conn, ids, stale) {
    const r = binding.rule;
    const container = el('div', 'kd-compat');
    const tests = el('div', 'kd-tests');
    const title = el(
      'h4',
      '',
      r.all_models
        ? t('Совместимость моделей', 'Model compatibility')
        : t('Совместимость модели', 'Model compatibility'),
    );
    const noTools = new Set(conn?.no_tools);
    const pairs = r.formats.flatMap((format) => r.allow.map((mode) => ({ index, format, mode })));
    const canCheck = (model, mode) => mode !== 'tools' || !noTools.has(model);
    const catalog = new Set(ids);
    const usable = (id) =>
      !!conn && !stale && validModel(id) && (conn.all_models || catalog.has(id));
    const tasksFor = (model) =>
      pairs.filter((p) => canCheck(model, p.mode)).map((p) => (r.all_models ? { ...p, model } : p));
    const proofs = new Map();
    if (!dirty && !stale)
      for (const check of binding.checks) {
        const id = check.model || (r.all_models ? '' : r.model);
        if (!id) continue;
        if (!proofs.has(id)) proofs.set(id, []);
        proofs.get(id).push(check);
      }
    let model = r.model;
    if (r.all_models) {
      const row = el('div', 'kd-row', title);
      if (!team && conn?.all_models)
        row.append(button(t('Загрузить модели', 'Load models'), () => loadCatalog(conn)));
      const checked = [...proofs.keys()].filter(usable);
      const choices = [...new Set([...ids, ...checked])];
      const last = inspecting.get(index);
      model = usable(last) ? last : choices[0] || '';
      if (model) inspecting.set(index, model);
      const picker = el('select');
      for (const id of choices) {
        const count = (proofs.get(id) || []).filter((c) => c.ok && canCheck(id, c.mode)).length;
        const total = pairs.filter((p) => canCheck(id, p.mode)).length;
        picker.add(
          new Option(
            id +
              ' · ' +
              (total ? count + '/' + total : t('Нет доступных способов', 'No eligible methods')),
            id,
          ),
        );
      }
      const manual = el('input');
      manual.type = 'text';
      manual.maxLength = 240;
      manual.placeholder = t('Введите ID модели для проверки', 'Enter a model ID to test');
      if (conn?.all_models) picker.add(new Option(t('Ввести ID модели', 'Enter a model ID'), ''));
      picker.value = choices.includes(model) ? model : '';
      const controlsRow = el('div', 'kd-list kd-inspect');
      const manualField = field(t('ID модели для проверки', 'Model ID to test'), manual);
      manualField.hidden = !conn?.all_models || !!picker.value;
      manual.value = manualField.hidden ? '' : model;
      function inspect(id) {
        model = id;
        inspecting.set(index, id);
        showResults();
      }
      picker.onchange = () => {
        manualField.hidden = !!picker.value;
        inspect(picker.value || manual.value.trim());
        if (!picker.value) manual.focus();
      };
      manual.oninput = () => inspect(manual.value.trim());
      if (choices.length)
        controlsRow.append(field(t('Результаты по модели', 'Results by model'), picker));
      controlsRow.append(manualField);
      if (ids.length && !stale) {
        const bulk = ids.flatMap(tasksFor);
        const count = new Set(bulk.map((task) => task.model)).size;
        controlsRow.append(
          checkButton(
            t('Проверить все модели', 'Test all models') + ' (' + count + ')',
            bulk,
            true,
          ),
        );
      }
      container.append(row, controlsRow);
      if (!ids.length && conn?.all_models)
        container.append(
          el(
            'p',
            '',
            t(
              'Загрузите список у провайдера для общей проверки или введите ID одной модели. Загрузка списка не запускает тесты.',
              'Load the provider catalog to test all models or enter a single ID. Loading the list does not run tests.',
            ),
          ),
        );
      if (noTools.size && r.allow.includes('tools'))
        container.append(
          el(
            'p',
            '',
            t(
              'Для моделей без поддержки функций проверка Tools пропускается.',
              'Tools checks skip models with function calling disabled.',
            ),
          ),
        );
    }
    function showResults() {
      const ready = usable(model);
      const tasks = ready ? tasksFor(model) : [];
      const check = checkButton(t('Проверить совместимость', 'Check compatibility'), tasks);
      const subtitle = r.all_models ? el('strong', 'kd-model-name', model) : title;
      const matrix = el('div', 'kd-matrix');
      for (const { format, mode } of pairs) {
        const task = tasks.find((p) => p.mode === mode && p.format === format);
        const proof =
          task && proofs.get(model)?.find((c) => c.mode === mode && c.format === format);
        const label = el('strong', '', format.toUpperCase() + ' · ' + modeName(mode));
        const result = el(
          'span',
          'kd-proof',
          !canCheck(model, mode)
            ? t('Функции отключены', 'Tools disabled')
            : !proof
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
        const one = checkButton(t('Проверить', 'Test'), task ? [task] : []);
        one.setAttribute('aria-label', one.textContent + ' ' + label.textContent);
        matrix.append(el('div', 'kd-result', label, result, one));
      }
      tests.replaceChildren(el('div', 'kd-row', subtitle, check), matrix);
      tests
        .querySelectorAll('[data-check]')
        .forEach((b) => (b.disabled = dirty || b.dataset.check === 'blocked'));
    }
    showResults();
    container.append(tests);
    return container;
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
        inspecting.clear();
        mark();
        render();
      },
      'kd-delete',
    );
    panel.append(el('div', 'kd-row', title, del));
    const choices = connections.map((c) => [
      c.id,
      c.name === c.id ? c.name : c.name + ' · ' + c.id,
    ]);
    if (!conn)
      choices.unshift([r.connection, r.connection + ' · ' + t('Недоступно', 'Unavailable')]);
    const connection = select(choices, r.connection, (id) => {
      inspecting.delete(index);
      r.connection = id;
      r.model = '';
      binding.checks = [];
    });
    const cached = catalogs.get(r.connection);
    const ids = (
      cached && cached.endpoint === conn?.endpoint ? cached.models : conn?.models || []
    ).filter(validModel);
    const all = el('input');
    all.type = 'checkbox';
    all.checked = !!r.all_models;
    all.onchange = () => {
      if (all.checked && r.model) inspecting.set(index, r.model);
      r.all_models = all.checked;
      r.model = all.checked ? '' : inspecting.get(index) || '';
      mark();
      render();
    };
    const modelField = el('div', 'kd-field');
    const scope = el(
      'label',
      'kd-check',
      all,
      t('Все модели подключения', 'All models on this connection'),
    );
    if (r.all_models) {
      modelField.append(
        scope,
        el(
          'p',
          '',
          t(
            'Маршрут охватывает и новые доступные модели. Для каждой нужна отдельная успешная проверка.',
            'This includes newly available models. Each must pass its own compatibility check.',
          ),
        ),
      );
    } else {
      const model = el('input');
      model.required = true;
      model.maxLength = 240;
      model.value = r.model;
      model.placeholder = t('Выберите или введите ID модели', 'Select or enter model ID');
      const list = el('datalist');
      list.id = 'kd-models-' + index;
      for (const id of ids) list.append(new Option(id, id));
      model.setAttribute('list', list.id);
      model.oninput = () => {
        r.model = model.value.trim();
        model.setCustomValidity(
          (conn && !conn.all_models && !ids.includes(r.model)) || !validModel(r.model)
            ? t('Выберите доступную модель', 'Select an available model')
            : '',
        );
        mark();
        panel.querySelectorAll('.kd-proof').forEach((n) => {
          n.textContent = '—';
          n.className = 'kd-proof';
        });
      };
      modelField.append(
        el('div', 'kd-row', el('label', '', t('Модель', 'Model')), scope),
        model,
        list,
      );
      model.id = 'kd-model-' + index;
      modelField.querySelector('label').htmlFor = model.id;
    }
    panel.append(
      el('div', 'kd-grid kd-target', field(t('Подключение', 'Connection'), connection), modelField),
    );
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
    const limit = number(
      r.native_max_bytes / 1024,
      0,
      2048,
      (v) => (r.native_max_bytes = v * 1024),
    );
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
    if (!r.all_models && conn?.no_tools.includes(r.model) && r.allow.includes('tools'))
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
    if (r.formats.length && r.allow.length)
      panel.append(compatibility(binding, index, conn, ids, stale));
    return panel;
  }
  function limitPanel(settings) {
    const ceiling = state.max_file_mib;
    const limits = (settings.limits ??= {
      enabled: false,
      file_mib: ceiling,
      chunk_kib: 16,
      chunk_fields: 256,
      max_parts: 32,
    });
    const toggle = el('input');
    toggle.type = 'checkbox';
    toggle.checked = limits.enabled;
    toggle.onchange = () => {
      limits.enabled = toggle.checked;
      mark();
      render();
    };
    const panel = el(
      'section',
      'kd-card',
      el('h3', '', t('Большие документы', 'Large documents')),
      el(
        'label',
        'kd-row',
        el('span', '', t('Обрабатывать по частям', 'Process in parts')),
        toggle,
      ),
    );
    if (!limits.enabled) {
      panel.append(
        el(
          'p',
          '',
          t(
            'Без разбиения принимается один файл до 2 МиБ или до 4 МиБ при выборе диапазона Word или Excel. В один запрос помещается до 30 КиБ текста и 2 048 полей.',
            'With splitting off, upload one file up to 2 MiB or 4 MiB with a Word or Excel range. A single request can include up to 30 KiB of text and 2,048 fields.',
          ),
        ),
      );
      return panel;
    }
    const grid = el('div', 'kd-grid');
    for (const [key, max, label] of [
      ['file_mib', ceiling, t('Размер файла, МиБ', 'File size, MiB')],
      ['chunk_kib', 30, t('Текст в части, КиБ', 'Text per part, KiB')],
      ['chunk_fields', 2048, t('Полей в части', 'Fields per part')],
      ['max_parts', 4096, t('Запросов на файл', 'Requests per file')],
    ]) {
      grid.append(
        field(
          label + ' (1–' + max + ')',
          number(limits[key], 1, max, (v) => (limits[key] = v)),
        ),
      );
    }
    panel.append(
      el(
        'p',
        '',
        t(
          'Kaponir делит текст по целым абзацам, строкам или ячейкам. Модель видит одну замаскированную часть за раз. Выбирайте этот режим для независимых правок.',
          'Kaponir keeps each paragraph, line or cell intact. The model sees one masked part at a time. Use this for independent edits.',
        ),
      ),
      grid,
      el(
        'p',
        'kd-notice',
        t(
          'Для каждой части выполняется отдельный запрос Tools. Поставщик может взимать плату. Если частей больше лимита, запросы не начнутся. При ошибке итоговый файл не выдаётся, уже выполненные запросы могут быть оплачены.',
          'Each part is a separate, potentially billable Tools request. If the request limit would be exceeded, no requests are sent. On failure, no file is returned and completed requests may incur charges.',
        ),
      ),
      el(
        'p',
        '',
        t(
          'Для разбиения нужен проверенный Tools. Auto выбирает его автоматически. Лимит Native остаётся прежним. Размер файла считается до распаковки, текст — в UTF-8 до маскирования. Лимиты модели и время ожидания действуют отдельно.',
          'Splitting requires verified Tools. Auto selects it automatically. The Native limit stays the same. File size is measured before unpacking, text in UTF-8 before masking. Model limits and timeouts still apply.',
        ),
      ),
    );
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
      modeGuide(settings.mode),
      el(
        'p',
        '',
        t('Один файл на запрос без потокового ответа.', 'One file per request with streaming off.'),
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
      !settings.routes.some((b) => {
        const conn = connections.find(
          (c) => c.id === b.rule.connection && c.endpoint === b.endpoint,
        );
        return (
          conn &&
          b.checks.some((c) => {
            const id = c.model || b.rule.model;
            return (
              c.ok &&
              id &&
              (b.rule.all_models || b.rule.model === id) &&
              (conn.all_models || conn.models.includes(id)) &&
              (c.mode !== 'tools' || !conn.no_tools.includes(id)) &&
              b.rule.formats.includes(c.format) &&
              b.rule.allow.includes(c.mode) &&
              (settings.mode === 'auto' || c.mode === settings.mode)
            );
          })
        );
      })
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
      limitPanel(settings),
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
