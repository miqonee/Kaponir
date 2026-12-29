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
