const Discovery = (() => {
  // Поиск и подтверждение значений в выбранных источниках.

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

  return Object.freeze({
    get busy() { return D.busy; },
    get findingKeys() { return [...(D.report?.finding_keys || [])]; },
    showDiscoverView, renderDiscover, methodSummary, loadSearchMethod, analyzeProxySessions,
  });
})();
