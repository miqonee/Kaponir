const RuleCatalog = (() => {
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
        await (edit.fromAudit ? RuleAudit.loadAudit() : loadRules()).catch(fail);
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
      else if (fromAudit) await RuleAudit.loadAudit();
      focusList();
      toast(tr(memory ? "Значение удалено из памяти сессий" : "Правило удалено"));
    } catch (error) {
      if (['rule_list_changed', 'memory changed; refresh the audit'].includes(error.messageKey)) {
        ruleDelete.close();
        await (fromAudit ? RuleAudit.loadAudit() : loadRules()).catch(fail);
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
    if (request !== rulesLoad || $('#tab-rules').hidden || RuleAudit.view !== 'list') return;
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

  return Object.freeze({
    get scope() { return ruleScope; },
    get section() { return ruleSection; },
    setForScope(scope) { return catalogSets.find(set => set.scope === scope); },
    syncRuleForm, openRuleEditor, rulePattern, chooseRuleScope, showRuleSection,
    selectRuleState, revealRule, downloadJson, confirmRuleDelete, editRuleOnRowClick,
    ruleEditButton, loadRules, saveMailRules, normalizeDomain, loadPackCatalog,
  });
})();
