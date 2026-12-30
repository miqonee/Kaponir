"use strict";
const ReviewUI = { data: null, view: "pending", selected: new Map(), excluded: new Set(), resolvedPicks: new Map(), drafts: new Map(), offset: 0, busy: false,
  request: 0, selectionVersion: 0, groups: false, jobs: new Map(), modelSource: "", selectionKey: "", keys: new URLSearchParams(location.search).get("review_keys") || "" };
const reviewReasons = {
  email_component: "Модель выделила часть адреса. Проверьте адрес целиком.",
  review_unknown_kind: "В ответе модели неизвестный тип значения.",
  review_invalid_action: "В ответе модели не указано допустимое решение.",
  review_invalid_confidence: "В ответе модели отсутствует оценка уверенности от 0 до 1.",
  review_invalid_scope: "В ответе модели не указана допустимая область правила.",
  review_invalid_reason: "Обоснование решения отсутствует или превышает допустимую длину.",
  review_response_ids: "Не удалось сопоставить ответы модели с находками по идентификаторам.",
  invalid_classification_response: "Ответ модели не соответствует формату проверки.",
  human_keep: "Пользователь оставил значение открытым.",
  git_id_corrected: "Значение совпало с идентификатором в выводе Git. Публичность требует подтверждения.",
  numeric_type_corrected: "Числовой формат исправлен на финансовое значение. Исходный тип модели сохранён в подробностях. Требуется подтверждение.",
  type_format_conflict: "Предложенный тип противоречит формату значения. Автоматическое применение запрещено.",
  type_rechecked: "Исходный тип противоречил формату значения и был перепроверен категоризатором.",
  protected_credential: "Защищённые учётные данные не передаются модели для пересмотра.",
  use_domain_rules: "Не удалось определить полный домен по фрагменту. Укажите его в разделе «Правила доменов».",
  review_inconclusive: "Модели недостаточно данных. Выберите решение вручную или повторите пересмотр.",
  review_partial_failure: "Часть ответов модели некорректна. Остальные рекомендации сохранены; записи с ошибками можно пересмотреть отдельно.",
  review_stale: "Рекомендация устарела. Пересмотрите запись заново.",
  interrupted_review: "Пересмотр прерван перезапуском. Его можно запустить заново.",
  automatic_rule_failed: "Не удалось создать правило. Рекомендация сохранена.",
  automatic_review_stopped: "Автопроверка остановлена.",
  review_busy: "Уже выполняются задания пересмотра. Дождитесь их завершения.",
  select_up_to_64: "Выберите от 1 до 64 записей.",
  entry_not_found: "Запись больше недоступна. Обновите очередь.",
  rule_misses_occurrence: "Действующее правило пропускает выделение в этом фрагменте.",
  directory_rule_misses_occurrence: "Правило каталога пропускает этот фрагмент. Проверьте границы пути.",
  directory_rule_conflict: "Действующее правило перекрывает маску каталога.",
  rule_action_conflict: "Действующее правило задаёт другое действие. Откройте его во вкладке «Разобранные».",
  entry_not_pending: "По записи уже принято решение. Обновите очередь.",
  event_not_found: "Подробности события больше не хранятся.",
  job_not_found: "Задание пересмотра больше не хранится.",
  invalid_action: "Действие недоступно для этого состояния записи.",
  invalid_kind: "Выберите допустимый тип значения.",
  path_group_changed: "Состав группы изменился. Обновите находки и проверьте каталог ещё раз.",
  invalid_scope: "Выберите контур правила.",
};
function reviewError(code) { return tr(reviewReasons[code] || learningErrors[code] || ({
  review_mask_edit_rule:"Действующее правило имеет приоритет. Откройте его для проверки; ничего не было изменено.",
  review_memory_full:"Список запомненных решений заполнен. Удалите ненужные отметки в «Разобранных».",
  review_repeat_inspect:"Откройте этот запрос отдельно. Отклонение или исключение для всего значения здесь недоступно.",
})[code] || code); }
function reviewState(item) {
  if (item.structure === "tokenized") return tr("Уже содержит токен");
  if (item.state === "remembered_conflict") return tr("Разобрано по запомненному решению");
  if (item.document_rule?.path_prefix && item.value.startsWith(item.document_rule.path_prefix)) return tr("Скрывается начало пути");
  if (item.state === "rejected" && item.reason === "human_keep") return tr("Оставлено открытым");
  if (["effect-types-v1","effect-nested-types-v1"].includes(item.public_pack)) return tr("Учтено пакетом Effect");
  if (item.state === "covered") return tr(item.document_rule?.action === "keep" ? "Оставляется по правилу" : "Скрывается по правилу");
  return tr(({ open: "На проверку", pending: "На проверку", masked: "Создано правило маскирования", kept: "Создано исключение",
    dismissed: "Закрыто без правила", rejected: "Находка отклонена", rolled_back: "Правило отменено", active: "Правило действует", covered: "Правило действует" })[item.state] || learningStates[item.state] || item.state);
}
const reviewPercent = (score) => score == null ? tr("Не сохранено") : `${(score * 100).toFixed(1)}%`;
function categoryStage(item) {
  if (item.categorization_state) return item.categorization_state;
  if (item.reason === "categorization_disabled") return "disabled";
  return item.classification_confidence != null ? "succeeded" : "unknown";
}
function reviewedKind(item) {
  const rec = item.recommendation;
  if (!rec?.kind || rec.verdict_only || item.proposal_conflict) return null;
  if (rec.state === "succeeded" || rec.state === "needs_review" && rec.reason === "configured_categorizer") return rec.kind;
  return null;
}
function sessionRuleHint() {
  return tr("Harness 126.3 не выдаёт числовую оценку уверенности. Подтвердите правило вручную. Для применения порога требуется доработка Harness.");
}
function stageText(item) {
  const stage = categoryStage(item);
  if (["not_run", "disabled", "unknown"].includes(stage)) {
    const kind = reviewedKind(item);
    if (kind) return tr("Тип определён при пересмотре · {{0}}", [kindLabel(kind)]);
    if (stage === "not_run" || item.recommendation) return tr("Тип не подтверждён");
  }
  return tr(({ disabled: "Категоризация выключена — тип не проверен",
    running: "Категоризация выполняется", verdict_only: "Тип остаётся на ручной проверке", failed: "Категоризация завершилась ошибкой", unknown: "Состояние категоризации не сохранено старой версией" })[stage]
    || "Тип проверен категоризацией");
}
function detectorReason(item) {
  const sources = (item.evidence || []).map((e) => e.source);
  if (sources.includes("private-path-root")) return tr("Неизвестная часть пути в частном каталоге. Название проекта не подтверждено.");
  if (sources.includes("name:pair")) return tr("Слова похожи на сочетание имени и фамилии. Детектор не подтвердил, что это человек.");
  return tr("Тип предложен детектором по признакам текста. Приватность значения нужно подтвердить по контексту.");
}
function showReview(keys = [], view = "pending", source = "all") {
  const returning = ReviewUI.failureKey && ReviewUI.failureKey === ReviewUI.keys;
  clearPicking(); ReviewUI.filterSet=null; ReviewUI.browseSet=null; ReviewUI.jobId=null; ReviewUI.learningJob=null; ReviewUI.detailKey=null;
  // The scoped recovery view has its own one-item selection; leaving it
  // must not discard unrelated errors from the original bulk operation.
  if (!returning) setReviewFeedback("");
  ReviewUI.failureKey = null;
  $("#review-advice-all").checked = true;
  for(const [id,value] of [["review-source",source],["review-query",""],["review-action",""],["review-kind",""]]) $("#"+id).value=value;
  ReviewUI.keys = keys.join(","); ReviewUI.offset = 0; ReviewUI.view = view; ReviewUI.selected.clear();
  const url = new URL(location.href);
  if (keys.length) url.searchParams.set("review_keys", ReviewUI.keys); else url.searchParams.delete("review_keys");
  url.hash = "review";
  if(url.href!==location.href)history.pushState(null, "", url);
  showTab("review");
}
async function queueEventReview(eventId,index,dialog) {
  try { const result=await api("/api/v1/ui/review/from-event",{method:"POST",body:{event_id:eventId,indexes:[index]}});dialog.close();showReview(result.keys); }
  catch(error){fail(new Error(reviewError(error.messageKey||error.message)));}
}
function reviewDraft(item) {
  if (!ReviewUI.drafts.has(item.key)) {
    const proposal = item.proposal?.declined ? null : item.proposal;
    const kind = proposal?.kind || item.kind;
    ReviewUI.drafts.set(item.key, {kind, scope:proposal?.scope || item.scope || item.recommended_scope || defaultScopeForKind(kind), scopeChanged:false});
  }
  return ReviewUI.drafts.get(item.key);
}
function selectReviewItem(item, checked) {
  if (ReviewUI.stale || !ReviewUI.data) return;
  ++ReviewUI.selectionVersion;
  updateReviewPick(item,checked,explicitReviewMembership());
  if (ReviewUI.snapshot && !pickedCount()) clearPicking();
  refreshReviewChecks(); renderReviewSelection();
}
function findingOrigin(item) {
  if (item.detector_match) return tr("Быстрый детектор и модель");
  if (item.origin === "detector") return tr("Быстрый детектор");
  if (item.job_id?.startsWith("document/")) return tr("Поиск по документам и сессиям");
  return tr("Модель обнаружения");
}
function activeReview(item) {
  return ReviewUI.activeJobs?.get(item.key);
}
function reviewIssue(item) {
  const rec = item.recommendation;
  if (rec?.state === "failed") return rec.detail || rec.error || "review_failed";
  if (rec?.state === "needs_review" && ["type_format_conflict","protected_credential","invalid_classification_response"].includes(rec.reason)) return rec.reason;
  if (!rec && categoryStage(item) === "failed") return item.reason || "categorization_failed";
  return null;
}
function decisionStatus(item) {
  if (item.folder_group) return tr("Файлов в папке · {{0}}",[number(item.folder_group.files)]);
  if (item.path_group) return tr("Проверить общий каталог");
  if (!pendingFinding(item)) return reviewState(item);
  if (item.repeat_review === "requires_review") return tr("Повтор требует проверки");
  const job = activeReview(item);
  if (job) return tr(job.state === "queued" ? "В очереди на проверку ИИ" : "Идёт проверка ИИ");
  if (item.proposal_conflict) return tr("Предложения ИИ различаются");
  if (item.proposal?.declined) return tr("Предложение отклонено");
  if (item.proposal) return tr(item.proposal.action === "mask" ? "ИИ предлагает скрыть" : "ИИ предлагает оставить");
  const rec = item.recommendation;
  if (rec?.state === "stale") return tr("Предложение устарело");
  const issue = reviewIssue(item);
  if (issue === "type_format_conflict") return tr("Нужно уточнить тип");
  if (issue === "protected_credential") return tr("Возможный секрет · вручную");
  if (rec?.state === "failed") return tr("Проверка не завершена");
  if (!rec && categoryStage(item) === "failed") return tr("Ошибка определения типа");
  if (rec?.state === "needs_review" && rec.reason === "configured_categorizer") return tr("Нет решения о маскировании");
  if (rec?.state === "needs_review" || item.scenario_result?.verdict === "review") return tr("ИИ просит решить вручную");
  if (categoryStage(item) === "succeeded") return tr("ИИ проверил только тип");
  if (item.origin === "learning" && item.model) return tr("ИИ нашёл значение");
  return tr("Без проверки ИИ");
}
function directoryTarget(item, action, kind) {
  return action === "mask" && kind === "PATH" ? item.account_directory : null;
}
function defaultDirectory(item) {
  if (item.folder_group) return null;
  const proposal = item.proposal?.declined ? null : item.proposal;
  return directoryTarget(item, proposal?.action || "mask", proposal?.kind || reviewDraft(item).kind);
}
function directoryPreview(item, prefix) {
  return h("div", {class:"directory-preview"},
    h("span", {}, tr("Каталог для правила")), h("code", {}, prefix),
    h("span", {}, tr("После маскирования")), h("code", {},
      h("mark", {class:"dialogue-mark masked"}, ReviewUI.data.path_token_example), item.value.slice(prefix.length - 1)));
}
function decisionEffect(item, action, prefix) {
  if (prefix) return tr("Правило скроет каталог учётной записи во всех путях. Имена вложенных папок и файлов останутся видны.");
  if (action === "mask") return tr("В будущих запросах это значение будет заменяться токеном.");
  if (action === "keep" && item.origin === "detector")
    return tr("Будет создано точное исключение для будущих запросов. Обязательная защита секретов сохранится.");
  if (action === "keep") return reviewActionLabel("keepLearning");
  if (action === "reject") return reviewActionLabel("rejectLearning");
  if (action === "dismiss") return reviewActionLabel("detectorDismiss");
  return tr("Созданное правило отключится. Сохранённые токены останутся доступны.");
}
const reviewActionLabels = Object.freeze({
  later: ["Разобрать позже", "Review later"],
  laterHint: ["Находка останется открытой. Правила не изменятся.", "The finding stays open. Rules will not change."],
  laterDone: ["Находка осталась открытой и перенесена в конец очереди.", "The finding stays open and moves to the end of the queue."],
  closedCount: ["Закрыто находок", "Findings closed"],
  keepLearning: ["Фоновый поиск запомнит это значение без учёта регистра, типа и области. Правила не изменятся.","Background search remembers this value regardless of case, type or scope. No rules change."],
  rejectLearning: ["При отклонении фоновый поиск запомнит значение без учёта регистра, типа и области. Маскирование не изменится.","Rejecting the finding affects background search regardless of case, type or scope. Masking stays unchanged."],
  declineOnly: ["Можно отклонить только предложение ИИ и оставить находку на проверке.","You can decline just the AI suggestion and leave the finding open."],
  batchClose: ["При закрытии фоновый поиск запомнит отклонённые значения без учёта регистра, типа и области. Правила не изменятся.","Closing makes background search remember rejected values regardless of case, type or scope. No rules change."],
  batchMixed: ["При закрытии детектор закроет записи журнала, а фоновый поиск запомнит отклонённые значения без учёта регистра, типа и области.","Closing dismisses detector log entries. Background search remembers rejected values regardless of case, type or scope."],
  compare: ["Сравнить вхождения","Compare occurrences"],
  compareHelp: ["Оценки относятся к отдельным фрагментам. Сравнивайте действие, тип и область, а не выбирайте самый высокий процент.","Scores refer to individual excerpts. Compare the action, type and scope rather than picking the highest score."],
  compareError: ["Не удалось сравнить вхождения. Решения и правила не изменились.","Could not compare occurrences. No decisions or rules changed."],
  compareStale: ["Состав группы изменился. Откройте находку заново перед решением.","This group has changed. Reopen the finding before deciding."],
  retryCompare: ["Повторить сравнение","Retry comparison"],
  openOne: ["Открыть вхождение","Open occurrence"],
  noAdvice: ["Нет актуального предложения","No current suggestion"],
  suggestion: ["Предложение ИИ","AI suggestion"],
  appliedRule: ["Действует","Active rule"],
  accountedFor: ["Учтено настройками","Covered by current settings"],
  approvalNone: ["Модель не дала оценок","No model scores"],
  groupClose: ["«Отклонить находку» относится ко всей группе.","Rejecting the finding applies to the entire group."],
  groupProposal: ["В карточке показано предложение для одного фрагмента. Правило затронет и другие совпадения.","The suggestion refers to one excerpt. A rule will also affect other matches."],
  detectorDismiss: ["Закрывается запись журнала, не создаётся исключение. Запись можно вернуть на проверку.","The log entry is dismissed, not exempted. You can reopen it."],
});
function reviewActionLabel(key) {
  return reviewActionLabels[key][I18N.language === "en" ? 1 : 0];
}
function closeFindingAction(item) {
  return item.origin === "detector" ? "dismiss" : "reject";
}
function domainEffect(item) {
  return item.domain_target
    ? tr("«{{0}}» будет добавлен в правила доменов.", [item.domain_target])
    : reviewError("use_domain_rules");
}

async function openDomainFinding(domain, scope, edit = false) {
  RuleAudit.showRulesView("list", false);
  RuleCatalog.showRuleSection("domains");
  RuleCatalog.chooseRuleScope(scope);
  await showTab("rules");
  if (location.hash !== "#rules" || RuleCatalog.section !== "domains" || RuleCatalog.scope !== scope) return;
  const input = document.getElementById("domain-" + scope);
  if (!input) return;
  if (edit) {
    const button = [...input.closest(".domain-editor").querySelectorAll(".domain-name")]
      .find(button => RuleCatalog.normalizeDomain(button.textContent) === RuleCatalog.normalizeDomain(domain));
    if (!button) throw new Error(tr("rule_list_changed"));
    button.click();
    return;
  }
  // Do not overwrite an unsubmitted draft; focus it and let the user replace it.
  if (domain && !input.value.trim()) {
    input.value = domain;
    input.dispatchEvent(new Event("input"));
  }
  input.focus();
  input.select();
}

// Each direct decision is bound to the current server row, never a previously
// edited/cancelled draft. Accepting advice still uses its versioned endpoint.
function exactReviewContext(item) {
  const text = item.context, value = item.value;
  if (!text || !value || item.path_suffix) return false;
  let start, end;
  if (item.context_span != null) {
    const span = item.context_span;
    if (!Array.isArray(span) || span.length !== 2 || !span.every(Number.isSafeInteger) || span[0] < 0 || span[1] <= span[0]) return false;
    const index = byteMap(text);
    start = index(span[0]); end = index(span[1]);
    const bytes = new TextEncoder();
    if (bytes.encode(text.slice(0,start)).length !== span[0] || bytes.encode(text.slice(0,end)).length !== span[1]
        || text.slice(start,end).toLowerCase() !== value.toLowerCase()) return false;
  } else {
    start = text.indexOf(value); end = start + value.length;
    if (start < 0 || text.indexOf(value,start + 1) !== -1) return false;
  }
  // An exact-value rule isn't restricted to a substring of the surrounding identifier.
  return !(/[\p{L}\p{M}\p{N}_]$/u.test(text.slice(0,start)) && /^[\p{L}\p{M}\p{N}_]/u.test(value))
    && !(/[\p{L}\p{M}\p{N}_]$/u.test(value) && /^[\p{L}\p{M}\p{N}_]/u.test(text.slice(end)));
}
const findingScopes = ["personal", "team", "global"];
function storedFindingScope(item) {
  const scope = item.scope ?? item.recommended_scope;
  return findingScopes.includes(scope) ? scope : "";
}
function isRuleDecision(item, action) {
  return action === "mask" || action === "keep" && item.origin === "detector";
}
function findingDecision(item, action, proposal) {
  const advised = proposal?.action === action ? proposal : null;
  const kind = advised?.kind || item.kind;
  const baseScope = storedFindingScope(item);
  const rule = isRuleDecision(item, action);
  const suggestedScope = advised?.scope ?? baseScope;
  // A recommendation may narrow a known scope, but must not choose a new or broader one.
  const needsScope = rule && (!baseScope || !findingScopes.includes(suggestedScope)
    || findingScopes.indexOf(suggestedScope) > findingScopes.indexOf(baseScope));
  const scope = needsScope ? "" : suggestedScope;
  const accepted = needsScope ? null : advised;
  const domain = usesDomainRules(action, kind);
  const prefix = directoryTarget(item, action, kind);
  const protectedKeep = action === "keep" && (item.protected || reviewIssue(item) === "protected_credential");
  const typeConflict = reviewIssue(item) === "type_format_conflict";
  const clarify = rule && (!kind || needsScope || typeConflict);
  const confirmScope = rule && !domain && !prefix && !exactReviewContext(item);
  return {action, kind, scope, rule, domain, prefix, accepted, protectedKeep, clarify, confirmScope};
}
function decisionChoice(item, choice, ro) {
  const {action, kind, scope, rule, domain, prefix, accepted, protectedKeep, clarify} = choice;
  const label = domain ? (item.domain_target ? "Добавить домен" : "Указать домен")
    : prefix ? "Скрывать каталог" : action === "mask" ? "Маскировать" : "Оставить открытым";
  const submit = () => {
    if (protectedKeep) return;
    if (clarify) return manualDecision(item, choice);
    if (domain && !item.domain_target) return openDomainFinding(null, scope);
    if (choice.confirmScope || ReviewUI.mixedScopeSet && ReviewUI.mixedScopeSet === ReviewUI.filterSet)
      return confirmReview([item], accepted ? "proposal" : action, true, choice);
    if (accepted) return decideProposal(item, true);
    if (item.validation_reason && action === "mask") return confirmReview([item], action, true, choice);
    return applyReview([{item, action, kind, scope}], true);
  };
  const button = workButton(label, submit, accepted || (!item.proposal && action === "mask") ? "primary" : "secondary", ro || protectedKeep);
  button.dataset.decision = action;
  if (accepted && !protectedKeep && !clarify && (!domain || item.domain_target)) button.dataset.acceptProposal = "";
  const effect = protectedKeep ? tr("Обязательную защиту учётных данных нельзя отключить этим решением.") : domain ? domainEffect(item)
    : decisionEffect(item, action, prefix);
  const meta = rule && scope ? [kindLabel(kind), scopeLabel(scope)].filter(Boolean).join(" · ") : "";
  const hint = h("small", {class:"hint",id:"finding-effect-" + action}, [meta, effect].filter(Boolean).join(". "));
  button.setAttribute("aria-describedby", hint.id);
  return h("div", {class:"finding-choice"}, button, hint, prefix ? directoryPreview(item, prefix) : null);
}
// Read-only comparison. Do not change the active filters, current selection
// or unresolved batch errors. Only fetch a small explicit page on demand.
function conflictOccurrences(item) {
  const keys = item.occurrence_keys;
  if (item.path_group || !item.key || !item.excerpt_id || !Array.isArray(keys) || keys.length < 2) return null;
  const label = reviewActionLabel;
  const summary = h("summary", {}, label("compare") + " · " + number(keys.length));
  const status = h("p", {class:"hint",role:"status"});
  const body = h("div", {});
  const details = h("details", {class:"review-comparison"}, summary, status, body);
  let version = 0;
  const action = a => tr(a === "mask" ? "Маскировать" : "Оставлять открытым");
  const valid = a => a === "mask" || a === "keep";
  const leave = () => { details.open = false; };
  async function load(offset) {
    const token = ++version, ids = keys.slice(offset, offset + 10);
    const current = () => version === token && details.open && details.isConnected;
    body.replaceChildren();
    status.textContent = tr("Загружаем находки…");
    try {
      const result = await api("/api/v1/ui/review/compare", {
        method:"POST", body:{key:item.key, expected_excerpt:item.excerpt_id, keys:ids}
      });
      if (!current()) return;
      if (!Array.isArray(result.items) || result.items.length !== ids.length) throw new Error("incomplete");
      const list = h("ol", {start:offset+1});
      const card = details.closest(".review-failure");
      result.items.forEach((row,i) => {
        const p = row.proposal;
        const status = row.state === "covered" && !valid(row.rule) ? label("accountedFor")
          : reviewState({state:row.state, document_rule:{action:row.rule},
            reason:row.human_keep ? "human_keep" : undefined});
        const issue = {stale:"Предложение устарело", failed:"Проверка не завершена",
          needs_review:"ИИ просит решить вручную"}[row.review_state];
        const proposal = issue ? tr(issue) : valid(p?.action)
          ? label("suggestion") + ": " + [action(p.action), kindLabel(p.kind), scopeLabel(p.scope)].filter(Boolean).join(" · ")
          : label("noAdvice");
        const scores = [["Оценка детектора", row.detector], ["Оценка обнаружения", row.detection],
          ["Оценка категоризации", row.classification], ["Оценка пересмотра", row.review]]
          .filter(([,value]) => Number.isFinite(value) && value >= 0 && value <= 1)
          .map(([key,value]) => tr(key) + ": " + reviewPercent(value));
        list.append(h("li", {},
          h("div", {}, pendingFinding(row) ? proposal : status),
          valid(row.rule) ? h("div", {}, label("appliedRule") + ": " + action(row.rule)) : null,
          h("small", {class:"hint"}, scores.join(" · ") || label("approvalNone")),
          card && typeof inspectReviewFailure === "function" && workButton(
            label("openOne") + " " + number(offset+i+1),
            () => inspectReviewFailure({key:ids[i],fromGroup:true},card), "text-button")));
      });
      const end = offset + ids.length;
      status.textContent = tr("{{0}}–{{1}} из {{2}}", [offset+1,end,keys.length]);
      const move = next => { summary.focus(); return load(next); };
      body.replaceChildren(h("p", {class:"hint"}, label("compareHelp")), list);
      if (offset || end < keys.length) body.append(h("div", {class:"form-actions"},
        workButton("Назад", () => move(offset-10), "secondary", !offset),
        workButton("Далее", () => move(end), "secondary", end >= keys.length)));
    } catch (e) {
      if (!current()) return;
      const stale = e.messageKey === "review_stale";
      status.textContent = label(stale ? "compareStale" : "compareError");
      if (!stale) body.replaceChildren(workButton(label("retryCompare"), () => { summary.focus(); return load(offset); }, "secondary"));
    }
  }
  details.addEventListener("toggle", () => {
    const dialog = details.closest("dialog");
    if (details.open) {
      dialog?.addEventListener("close", leave, {once:true});
      void load(0);
    } else {
      ++version;
      dialog?.removeEventListener("close", leave);
      body.replaceChildren();
      status.textContent = "";
    }
  });
  return details;
}

async function openFindingOccurrences(item) {
  const nav = findingNavigation;
  const snap = await api("/api/v1/ui/review/selection", {method:"POST", body:{keys:item.occurrence_keys.join(","), status:"all"}});
  if (location.hash !== "#review" || nav !== findingNavigation || ReviewUI.detailKey !== item.key) return;
  ReviewUI.mixedScopeSet = item.proposal_conflict ? snap.snapshot : null;
  openFindingSet(snap);
}
function datasetMark(item) {
  return tr(item.dataset_status === "checked" ? "Проверено в датасете" : "Черновик в датасете");
}
function pathGroupCounts(paths) {
  const plural=new Intl.PluralRules(I18N.language);
  const count=(n,labels)=>tr(labels[plural.select(n)] || labels.other,[number(n)]);
  return [count(paths.length,{one:"{{0}} путь",few:"{{0}} пути",other:"{{0}} путей"}),
    count(paths.reduce((n,p)=>n+p.count,0),{one:"{{0}} вхождение",few:"{{0}} вхождения",other:"{{0}} вхождений"})].join(" · ");
}
function pathGroupCard(item) {
  const group=item.path_group;
  const directory=h("select",{"aria-label":tr("Каталог для правила")},group.choices.map(prefix=>h("option",{value:prefix},prefix)));
  const summary=h("p",{class:"hint","aria-live":"polite"}), examples=h("ul",{class:"path-examples",role:"list"});
  const keys=()=>group.paths.filter(p=>p.value.startsWith(directory.value)).flatMap(p=>p.keys);
  const separate=workButton("Разобрать по одному",async()=>{
    const set=await api("/api/v1/ui/review/selection",{method:"POST",body:{status:"all",keys:keys().join(",")}});
    openFindingSet(set);
  },"secondary");
  const apply=workButton("Скрывать этот каталог",()=>applyReview([{item,action:"mask",prefix:directory.value,
    keys:keys(),scope:item.scope,kind:"PATH"}],true,null),"primary",!ReviewUI.data.editable);
  const explanation=h("p",{class:"hint"},tr("Это правило заменяет выбранный каталог во всех путях, включая новые."));
  function render() {
    const prefix=directory.value, paths=group.paths.filter(p=>p.value.startsWith(prefix));
    summary.textContent=pathGroupCounts(paths);
    const sample=ReviewUI.data.path_token_example;
    examples.replaceChildren(...paths.map(path=>h("li",{},h("code",{},h("mark",{class:"dialogue-mark masked"},sample),path.value.slice(prefix.length-1)),
      path.count>1 ? h("small",{class:"hint"},"×"+number(path.count)) : null)));
  }
  directory.value=group.prefix; directory.onchange=render; render();
  return h("article",{class:"panel review-card path-group-card","data-review-key":item.key},
    h("header",{class:"decision-heading"},h("div",{class:"finding-meta"},kindLabel("PATH")," / ",scopeLabel(item.scope)),
      h("h2",{tabindex:-1},tr("Общий каталог"))),
    group.choices.length>1 ? h("label",{class:"field"},tr("Каталог для правила"),directory) : h("code",{class:"review-value"},group.prefix),
    explanation,h("div",{class:"decision-actions"},apply,separate),
    h("div",{class:"path-preview-heading"},h("h3",{},tr("Пример действия правила")),summary),examples);
}

function reviewCard(item, selectedPane) {
  if (item.path_group) return pathGroupCard(item);
  if (item.folder_group) return h("article",{class:"panel review-card","data-review-key":item.key},
    h("h2",{class:"review-value",tabindex:-1},item.folder_group.parent),
    h("p",{},decisionStatus(item)), h("p",{class:"hint"},tr("Группировка не создаёт правило для папки.")),
    workButton("Разобрать по одному",()=>openFindingOccurrences(item),"secondary"));
  const pending = pendingFinding(item), proposal = item.proposal, rec = item.recommendation;
  const ro = !ReviewUI.data.editable, currentJob = activeReview(item);
  const hasProposal = pending && proposal && !proposal.declined && !item.proposal_conflict && !currentJob;
  const unmatched = pending && item.unmatched_rule;
  const canAsk = pending && !item.protected && reviewIssue(item) !== "protected_credential" && ReviewUI.data.sources.some(source => source.provider !== "none");
  const article = h("article", {class:"panel review-card", "data-review-key":item.key,
    "data-learning-id":item.origin === "learning" ? item.id : null});
  const displayKind = pending && item.origin === "learning" ? reviewedKind(item) || item.kind : item.kind;
  const heading = h("header", {class:"decision-heading"},
    h("div", {class:"finding-meta"}, findingOrigin(item), h("span", {}, kindLabel(displayKind))),
    h("h2", {class:"review-value", tabindex:-1}, item.value));
  const verdict = h("section", {class:"decision-summary", "data-tone":hasProposal ? "proposal" : "neutral"},
    h("h3", {tabindex:-1}, decisionStatus(item)));
  if (pending && item.detector_match?.extension)
    verdict.append(h("p",{class:"hint"},tr("Модель предлагает расширить границы маски. До подтверждения действует прежняя защита.")));
  if (item.deferred_at) heading.append(h("small", {class:"hint"}, tr("Отложено")));
  const primary = h("div", {class:"decision-actions"});
  if (pending && !ro && !unmatched && !currentJob && !item.protected && item.kind === "EMAIL" && /^[^@\s]+@[^@\s]+\.[^@\s]+$/u.test(item.value)) {
    const domain = item.value.slice(item.value.indexOf("@"));
    const apply = value => RuleCatalog.saveMailRules("personal",[value]);
    const options = h("div",{class:"decision-actions"},
      workButton("Скрыть адрес",()=>apply(item.value),"secondary"),
      workButton(tr("Скрывать все адреса {{0}}",[domain]),()=>apply(domain),"secondary"));
    verdict.append(h("p",{class:"hint"},tr("Личные правила почты")),options);
  }
  if (item.structure === "email_component" || item.structure === "tokenized") {
    if (item.original_component) verdict.append(h("p",{class:"hint"},
      tr("Исходный фрагмент · {{0}}",[item.original_component.value])));
    article.append(heading,verdict,h("p",{class:"mono review-value"},item.context));
    if (item.event_id) article.append(workButton(tr("Открыть запрос {{0}}",[item.event_id]), () => openInspector(item.event_id,"review")));
    if (item.occurrence_keys) article.append(workButton("Разобрать по одному",()=>openFindingOccurrences(item)));
    return article;
  }
  const choices = pending && !unmatched && !item.proposal_conflict && !currentJob
    ? (item.repeat_review === "requires_review" ? ["mask"] : ["mask", "keep"])
      .map(action => findingDecision(item, action, hasProposal ? proposal : null)) : [];
  if (unmatched) {
    verdict.append(h("p", {}, reviewError("rule_misses_occurrence")), ruleConflict(unmatched, item, ro));
  } else if (hasProposal) {
    const why = proposal.reason;
    if (why && why !== "configured_categorizer") verdict.append(h("p", {class:"decision-reason"}, learningError(why)));
    verdict.append(h("p", {class:"hint"}, [reviewModelName(proposal.model), kindLabel(proposal.kind), scopeLabel(proposal.scope)].filter(Boolean).join(" · ")));
  } else if (pending) {
    let note;
    if (currentJob) {
      note = tr("Результат появится здесь после ответа модели.");
      primary.append(workButton("Открыть задание", () => showTab("jobs/review/"+encodeURIComponent(currentJob.id)), "secondary"));
    } else if (item.proposal_conflict) note = tr("Откройте вхождения и сравните предложения по исходным фрагментам.");
    else if (proposal?.declined) note = tr("Правила не менялись. Можно принять ручное решение или запросить новое предложение.");
    else if (rec?.state === "failed" || rec?.state === "stale") note = reviewError(rec.detail || rec.error || "review_stale");
    else if (rec?.state === "needs_review" && rec.reason === "configured_categorizer")
      note = tr("Категоризатор вернул тип значения. Проверьте фрагмент и выберите действие вручную.");
    else if (rec?.state === "needs_review" || item.scenario_result?.verdict === "review")
      note = reviewError(rec?.reason || item.scenario_result?.reason || "review_inconclusive");
    else if (categoryStage(item) === "failed") note = learningError(item.reason || "categorization_failed");
    else if (item.protected) note = reviewError("protected_credential");
    else note = tr(canAsk ? "Решения о маскировании пока нет. Проверьте фрагмент или запросите предложение модели." : "Проверьте фрагмент и выберите ручное решение.");
    verdict.append(h("p", {}, note));
    if (!currentJob && reviewIssue(item) === "type_format_conflict" && canAsk) {
      primary.append(workButton("Уточнить тип моделью", () => requestReview(item), "primary", ro));
    }
    if (item.proposal_conflict && item.occurrence_keys?.length)
      primary.append(workButton("Разобрать по одному", () => openFindingOccurrences(item), "secondary"));
  } else if (item.document_rule || item.state === "active" || item.state === "masked" || item.state === "kept") {
    primary.append(workButton("Открыть правило", () => openFindingRule(item), "secondary"));
  }
  if (pending && !item.proposal_conflict &&
      (rec?.harness === "126.3" || (!rec && item.classifier === "v126.3"))) {
    verdict.append(h("p", {class:"hint"}, sessionRuleHint()));
  }
  const comparison = conflictOccurrences(item);
  if (comparison) {
    if (hasProposal) verdict.append(h("p", {class:"hint"}, reviewActionLabel("groupProposal")));
    verdict.append(comparison);
  }
  if (choices.length) verdict.append(h("div", {class:"finding-choices"},
    choices.map(choice => decisionChoice(item, choice, ro))));
  let closeEffect;
  if (pending) {
    const later = workButton(reviewActionLabel("later"), () => applyReview([{item, action:"defer"}], true), "secondary", ro);
    later.title = reviewActionLabel("laterHint");
    if (item.repeat_review === "requires_review") {
      if (item.event_id) primary.append(workButton(tr("Открыть запрос {{0}}", [item.event_id]), () => openInspector(item.event_id,"request"), "secondary"));
      if (item.document_rule) primary.append(workButton("Открыть правило", () => openFindingRule(item), "secondary"));
      primary.append(workButton("Исправить", () => manualDecision(item), "secondary", ro), later);
      closeEffect = h("p", {class:"hint"}, reviewError("review_repeat_inspect"));
    } else if (item.proposal_conflict) primary.append(later);
    else {
      const action = closeFindingAction(item);
      const close = workButton(action === "dismiss" ? "Закрыть без правила" : "Отклонить находку",
        () => applyReview([{item, action}], true), "text-button", ro);
      const hint = [action === "reject" && item.occurrence_keys?.length > 1 && reviewActionLabel("groupClose"),
        decisionEffect(item, action), hasProposal && reviewActionLabel("declineOnly")].filter(Boolean);
      closeEffect = h("p", {id:"finding-close-effect", class:"hint"}, hint.join(" "));
      close.setAttribute("aria-describedby", closeEffect.id);
      primary.append(workButton("Исправить", () => manualDecision(item), "secondary", ro), later, close);
    }
  }
  if (rec?.state === "failed" && ["invalid_classification_response","invalid_model_json","model_response_truncated"].includes(rec.error))
    verdict.append(h("p", {class:"hint"}, tr("При повторной проверке Kaponir отправит эту находку отдельно.")));
  if (rec?.redacted_git_revision) verdict.append(h("p", {class:"hint"}, tr("Хеш ревизии заменён на [GIT_REVISION] в примере для модели.")));
  if (rec?.type_recheck) verdict.append(h("p", {class:"hint"}, tr("Исходный тип не подходил. Для этой находки использована стандартная проверка типа и решения.")));
  if (primary.childElementCount) verdict.append(primary);
  if (closeEffect) verdict.append(closeEffect);
  if (!pending && item.in_dataset) verdict.append(h("p", {class:"hint"}, datasetMark(item)));
  const fragment=candidateExcerpt(item.context,item.value,item.context_span);
  const prefix=item.document_rule?.path_prefix;
  if (prefix) {
    for (const mark of fragment.querySelectorAll("mark")) {
      if (mark.textContent.startsWith(prefix)) {
        const surface=mark.textContent, length=prefix.length-1;
        mark.textContent=surface.slice(0,length); mark.after(surface.slice(length));
      }
    }
    verdict.append(h("code",{},prefix));
  }
  const quote = h("blockquote", {class:"candidate-fragment"}, fragment);
  const excerpt = item.path_suffix
    ? h("figure", {class:"finding-fragment"},
        h("figcaption", {}, tr("Начало пути уже скрыто. Решение касается только «{{0}}».", [item.value])), quote)
    : item.journal_count > 1
      ? h("figure", {class:"finding-fragment"}, h("figcaption", {}, tr("В журнале показан последний пример. Всего наблюдений · {{0}}.", [number(item.journal_count)])), quote)
      : quote;
  const origin = h("div", {class:"origin-reading"});
  const fields = h("dl", {class:"origin-fields"});
  function field(label, value) { if (value) fields.append(h("dt", {}, tr(label)), h("dd", {}, value)); }
  field("Источник", item.source || findingOrigin(item));
  if (item.origin === "detector") {
    field("В исходном запросе", tr(item.applied === "mask" ? "Замаскировано" : "Оставлено в тексте"));
    field("Оценка детектора", reviewPercent(item.probability));
    field("Основание", detectorReason(item));
    field("Детектор", item.recognizer);
    field("Признаки", (item.evidence || []).map(e => e.source+" · "+e.logit.toFixed(2)).join(", "));
  } else {
    field("Модель обнаружения", modelName(item.model));
    if (item.extraction_confidence != null) field("Оценка обнаружения", reviewPercent(item.extraction_confidence));
    field("Категоризация", stageText(item));
    field("Модель категоризации", reviewModelName(item.classifier));
    if (item.classification_confidence != null) field("Оценка категоризации", reviewPercent(item.classification_confidence));
    if (item.proposed_kind && item.proposed_kind !== displayKind) field("Исходный тип модели", kindLabel(item.proposed_kind));
    if (item.classification_proposed_kind && item.classification_proposed_kind !== item.kind)
      field("Тип до проверки формата", kindLabel(item.classification_proposed_kind));
    if (item.reason) field("Основание", reviewError(item.reason));
  }
  if (item.validation_reason) field("Проверка формата", reviewError(item.validation_reason));
  if (rec?.model) field("Модель пересмотра", modelName(rec.model));
  if (rec?.confidence != null) field("Оценка пересмотра", reviewPercent(rec.confidence));
  origin.append(fields);
  const sourceLinks = h("div", {class:"source-links"});
  if (item.event_id) sourceLinks.append(workButton(tr("Открыть запрос {{0}}",[item.event_id]), () => openInspector(item.event_id,"review")));
  if (item.job_id && !item.job_id.startsWith("document/"))
    sourceLinks.append(workButton("Открыть задание", () => showTab("jobs/learning/"+encodeURIComponent(item.job_id))));
  if (rec?.job_id && rec.job_id !== item.job_id) {
    const family = rec.job_id.startsWith("learning:job:question:") ? "learning" : "review";
    sourceLinks.append(workButton("Задание пересмотра", () => showTab(`jobs/${family}/`+encodeURIComponent(rec.job_id))));
  }
  if (hasProposal && canAsk) sourceLinks.append(workButton("Запросить повторную проверку", () => requestReview(item), "text-button", ro));
  if (sourceLinks.childElementCount || item.origin === "detector") origin.append(sourceLinks);
  if (item.origin === "detector" && /^\d+$/.test(item.id)) {
    api("/api/v1/ui/ocr/review-links/" + item.id).then(links=>{
      if (!sourceLinks.isConnected) return;
      for (const link of links) sourceLinks.append(workButton(tr("Открыть область изображения · запрос {{0}}",[link.event_id]),
        ()=>openLinkedSession({id:link.event_id,session_id:link.session_id,turn_id:link.turn_id,imageLocation:link})));
    }).catch(()=>{});
  }
  if (!item.proposal_conflict && item.occurrence_keys?.length) heading.append(workButton(tr("Показать вхождения · {{0}}", [number(item.occurrence_keys.length)]),
    () => openFindingOccurrences(item), "text-button"));
  const tabs = contentTabs("Подробности находки", [
    {key:"excerpt", title:"Фрагмент", content:excerpt}, {key:"origin", title:"Происхождение", content:origin}], selectedPane);
  const footer = h("footer", {class:"decision-footer"});
  if (hasProposal) footer.append(workButton("Отклонить предложение", () => decideProposal(item, false), "text-button", ro));
  else if (!currentJob && canAsk && reviewIssue(item) !== "type_format_conflict") {
    const issue = reviewIssue(item);
    const label = issue ? "Повторить проверку" : "Получить предложение ИИ";
    footer.append(workButton(label, () => requestReview(item), "text-button", ro));
  }
  if (item.state === "dismissed") footer.append(workButton("Вернуть на проверку", () => applyReview([{item,action:"reopen"}]), "secondary", ro));
  if (item.state === "active" || item.decision?.rule_id && ["masked","kept"].includes(item.state))
    footer.append(workButton("Отменить правило", () => confirmReview([item],"rollback"), "secondary", ro));
  if (datasetAvailable) footer.append(item.in_dataset
    ? workButton("Открыть в датасете", () => openFindingExample(item.dataset_id), "text-button")
    : workButton("В датасет", async () => collectFindings(await selectedPayload([item], true)), "text-button", ro));
  article.append(heading, tabs, verdict, footer);
  return article;
}
function reviewField(id, label, control) {
  control.id = id;
  return h("div", {class:"field"}, h("label", {for:id}, tr(label)), control);
}
function displayedExcerpt(item) {
  return ReviewUI.detailKey === item.key && $("#finding-detail [data-pane=excerpt][aria-selected=true]") &&
    $("#finding-detail .candidate-fragment mark") ? item.excerpt_id : null;
}
function manualDecision(item, choice) {
  const seen = displayedExcerpt(item);
  const dialog = $("#review-confirm");
  const initialScope = choice ? choice.scope : storedFindingScope(item);
  const kind = makeKindSelect(choice?.kind || item.kind), scope = makeScopeSelect(initialScope);
  scope.prepend(h("option", {value:"", disabled:true}, reviewError("invalid_scope")));
  scope.value = initialScope;
  const kindField = reviewField("decision-kind", "Тип значения", kind);
  const scopeField = reviewField("decision-scope", "Область правила", scope);
  const dismiss = closeFindingAction(item);
  const options = [["mask","Скрывать значение"], ["keep",item.origin === "detector" ? "Создать исключение" : "Оставить открытым"],
    [dismiss, item.origin === "detector" ? "Закрыть без правила" : "Отклонить находку"]].filter(([value]) =>
      (item.repeat_review !== "requires_review" || value === "mask")
      && (value !== "keep" || !(item.protected || reviewIssue(item) === "protected_credential")));
  const action = h("select", {autofocus:true}, options.map(([value,label]) => h("option", {value}, tr(label))));
  const target = h("select", {}, h("option", {value:"directory"}, tr("Каталог учётной записи")),
    h("option", {value:"whole"}, tr("Весь путь")));
  const targetField = reviewField("decision-target", "Что скрывать", target);
  const preview = h("div");
  const effect = h("p", {class:"decision-effect"});
  const scopeError = h("p", {id:"decision-scope-error",class:"hint",hidden:true}, reviewError("invalid_scope"));
  scopeField.append(scopeError);
  function markScopeError(invalid) {
    scopeError.hidden = !invalid;
    scope.setAttribute("aria-invalid", String(invalid));
    if (invalid) scope.setAttribute("aria-describedby", scopeError.id);
    else scope.removeAttribute("aria-describedby");
  }
  scope.addEventListener("invalid", () => markScopeError(true));
  function update() {
    kindField.hidden = action.value === dismiss;
    scopeField.hidden = !isRuleDecision(item, action.value);
    scope.required = !scopeField.hidden;
    scope.disabled = scopeField.hidden;
    if (scopeField.hidden) markScopeError(false);
    const directory = directoryTarget(item, action.value, kind.value);
    targetField.hidden = !directory;
    const prefix = directory && target.value === "directory" ? directory : null;
    const domain = usesDomainRules(action.value, kind.value);
    effect.textContent = domain ? domainEffect(item) : decisionEffect(item, action.value, prefix);
    submit.textContent = tr(domain ? (item.domain_target ? "Добавить домен" : "Указать домен") : "Применить решение");
    preview.replaceChildren(...(prefix ? [directoryPreview(item, prefix)] : []));
  }
  // The type changes the rule format, not the selected authority boundary.
  kind.onchange = update;
  scope.onchange = () => { markScopeError(false); update(); };
  if (choice) action.value = choice.action;
  else if (!item.proposal?.declined && item.proposal?.action === "keep" && options.some(([value]) => value === "keep")) action.value = "keep";
  const submit = h("button", {id:"review-confirm-apply",class:"primary",type:"submit"});
  target.onchange = action.onchange = update; update();
  const cancel = h("button", {type:"button",class:"secondary",onclick:()=>dialog.close()}, tr("Отмена"));
  const form = h("form", {class:"review-confirm-body",method:"dialog","aria-labelledby":"review-confirm-title"},
    h("h2",{id:"review-confirm-title"},tr("Ручное решение")),
    h("code", {class:"decision-value"}, item.value), reviewField("decision-action", "Действие", action),
    h("div", {class:"manual-fields"}, kindField,scopeField), targetField, effect, preview,
    h("div", {class:"dialog-actions"},cancel,submit));
  form.addEventListener("submit", event => {
    event.preventDefault();
    if (submit.disabled || !dialog.open || ReviewUI.busy || ReviewUI.stale) return;
    const rule = isRuleDecision(item, action.value);
    if (rule && !findingScopes.includes(scope.value)) {
      markScopeError(true);
      scope.focus();
      return;
    }
    submit.disabled = true;
    dialog.close();
    if (usesDomainRules(action.value, kind.value) && !item.domain_target) return openDomainFinding(null, scope.value).catch(fail);
    applyReview([{item, action:action.value, kind:kind.value, scope:rule ? scope.value : undefined,
      whole_path:!targetField.hidden && target.value === "whole"}], true, seen);
  });
  dialog.replaceChildren(form);
  dialog.showModal();
}
function decideProposal(item, accept) {
  if (accept && ["type_format_conflict","numeric_type_corrected","type_rechecked","git_id_corrected"].includes(item.validation_reason))
    return confirmReview([item], "proposal", true);
  return applyReview([{item,action:accept ? "accept-proposal" : "decline-proposal",proposal_id:item.proposal.id}], true);
}
function scopeLabel(scope) { return tr({ personal: "Личные", team: "Команда", global: "Корпоративные" }[scope] || scope); }
function inferenceDetails(job) {
  if (!job.inference?.length) return null;
  return h("details",{class:"inference-details"},h("summary",{},tr("Диагностика модели"),` · ${job.inference.length}`),
    h("p",{class:"hint"},tr("Расход токенов и причины завершения обращений. Обрывы, после которых фрагмент проверен частями, остаются в журнале.")),
    h("div",{class:"table-wrap"},h("table",{},h("thead",{},h("tr",{},...["Обращение","Вход","Ответ","Бюджет контекста","Завершение"].map(key=>h("th",{},tr(key))))),
      h("tbody",{},...job.inference.map((trace,index)=>h("tr",{},h("td",{},String(index+1)),h("td",{},trace.prompt_tokens??"—"),
        h("td",{},`${trace.completion_tokens??"—"} / ${trace.max_output_tokens??"—"}`),h("td",{},trace.context_tokens??"—"),
        h("td",{},trace.finish_reason||"—",trace.finish_reason==="length"?" · "+tr(trace.token_count_method==="runtime_tokenizer"&&(trace.total_tokens??0)>=(trace.context_tokens??Infinity)?"Исчерпан контекст":(trace.completion_tokens??0)>=(trace.max_output_tokens??Infinity)?"Достигнут лимит ответа":"Провайдер остановил ответ по лимиту"):"",trace.http_status>=400?` · HTTP ${trace.http_status}`:"",trace.runtime_exit_code!=null?` · exit ${trace.runtime_exit_code}`:"",trace.error?" · "+learningError(trace.error):"",trace.structured_output?h("div",{class:"hint"},tr(trace.structured_output==="json_prompt"?"JSON по инструкции":"Ограничение JSON Schema")):null)))))));
}
function reviewStatus() {
  return ReviewUI.view === "pending" ? $("#review-advice-filter input:checked").value : ReviewUI.view;
}
function reviewFilters() {
  const query = {status: reviewStatus(), source: $("#review-source").value, sort: $("#review-sort").value,
    q: $("#review-query").value, kind: $("#review-kind").value, action: $("#review-action").value};
  if (ReviewUI.view !== "all" && !ReviewUI.filterSet && $("#review-compact")) query.compact = $("#review-compact").checked;
  if (ReviewUI.learningJob) query.learning_job=ReviewUI.learningJob;
  if (ReviewUI.keys) query.keys = ReviewUI.keys;
  if (ReviewUI.filterSet || ReviewUI.browseSet) query.snapshot = ReviewUI.filterSet || ReviewUI.browseSet;
  if (ReviewUI.jobId) { query.job_id = ReviewUI.jobId; query.outcome = ReviewUI.outcome; }
  return query;
}
function clearPicking() {
  ++ReviewUI.selectionVersion;
  ReviewUI.snapshot = null; ReviewUI.excluded = new Set(); ReviewUI.selected.clear(); ReviewUI.resolvedPicks.clear();
}
function reviewMembers(row) { return row.occurrence_keys || [row.key]; }
function explicitReviewMembership() {
  const owners=new Map();
  for (const [key,row] of ReviewUI.selected)
    for (const id of reviewMembers(row))
      if (!ReviewUI.resolvedPicks.get(key)?.has(id)) owners.set(id,key);
  return owners;
}
function reviewPick(row, owners) {
  const groups=new Set();
  let selected=0;
  if(ReviewUI.snapshot) {
    for (const [key,group] of Object.entries(row.selection_groups || {})) {
      const count=group.ids.filter(id=>!ReviewUI.resolvedPicks.get(key)?.has(id)).length;
      if (!count) continue;
      groups.add(key);
      if (!ReviewUI.excluded.has(key)) selected+=count;
    }
  } else {
    for (const id of reviewMembers(row)) {
      if (!owners.has(id)) continue;
      groups.add(owners.get(id)); selected++;
    }
  }
  return {groups,selected,enabled:!ReviewUI.snapshot || groups.size>0,partial:selected>0 && selected<reviewMembers(row).length};
}
function updateReviewPick(row, checked, owners) {
  const {groups}=reviewPick(row,owners);
  if(ReviewUI.snapshot) {
    for (const key of groups) {
      if (checked) ReviewUI.excluded.delete(key); else ReviewUI.excluded.add(key);
    }
  } else if(checked && !groups.size) {
    ReviewUI.selected.set(row.key,row); ReviewUI.resolvedPicks.delete(row.key);
    for (const id of reviewMembers(row)) owners.set(id,row.key);
  } else if(!checked) {
    for (const key of groups) {
      for (const id of reviewMembers(ReviewUI.selected.get(key))) owners.delete(id);
      ReviewUI.selected.delete(key); ReviewUI.resolvedPicks.delete(key);
    }
  }
}
function reconcileReviewPick(row, actedIds, snapshot) {
  if (snapshot !== ReviewUI.snapshot) return;
  const applied = new Set(actedIds);
  const groups = snapshot ? Object.entries(row.selection_groups || {}) :
    [...ReviewUI.selected].map(([key,item])=>[key,{ids:reviewMembers(item),size:reviewMembers(item).length}]);
  for (const [key,{ids,size}] of groups) {
    if (snapshot && ReviewUI.excluded.has(key)) continue;
    const matched=ids.filter(id=>applied.has(id));
    if (!matched.length) continue;
    const resolved=ReviewUI.resolvedPicks.get(key) || new Set();
    for (const id of matched) resolved.add(id);
    if (resolved.size===size) {
      if (snapshot) ReviewUI.excluded.add(key); else ReviewUI.selected.delete(key);
      ReviewUI.resolvedPicks.delete(key);
    } else ReviewUI.resolvedPicks.set(key,resolved);
  }
}
function pickedCount() {return ReviewUI.snapshot ? ReviewUI.snapshot.total-ReviewUI.excluded.size : ReviewUI.selected.size;}
async function selectedPayload(items, includeOccurrences = false) {
  function explicit(rows, frozen=false) {
    const keys=[],prefixes={};
    for (const item of rows) {
      const resolved=frozen ? ReviewUI.resolvedPicks.get(item.key) : null;
      const remaining=reviewMembers(item).filter(id=>!resolved?.has(id));
      const prefix = item.path_group?.prefix || defaultDirectory(item);
      if (includeOccurrences && prefix) for (const id of remaining) prefixes[id]=prefix;
      const ids=includeOccurrences ? remaining : item.folder_group?.targets?.filter(id=>!resolved?.has(id)) || item.path_group?.paths.map(path=>path.keys.find(id=>!resolved?.has(id))) || [remaining.includes(item.key) ? item.key : remaining[0]];
      keys.push(...ids.filter(Boolean));
    }
    return Object.keys(prefixes).length ? {keys,prefixes} : {keys};
  }
  if (items) return explicit(items);
  if (ReviewUI.snapshot) return {snapshot:ReviewUI.snapshot.snapshot,excluded:[...ReviewUI.excluded]};
  if (ReviewUI.selected.size) return explicit(ReviewUI.selected.values(),true);
  if(ReviewUI.data?.snapshot)return {snapshot:ReviewUI.data.snapshot};
  const snapshot = await api("/api/v1/ui/review/selection",{method:"POST",body:reviewFilters()});
  return {snapshot:snapshot.snapshot};
}
async function selectAllByFilter() {
  const {data, request, selectionVersion} = ReviewUI;
  // A snapshot reply belongs to the displayed result, not to a later refresh.
  const current = () => data && ReviewUI.data === data && !ReviewUI.stale && location.hash === "#review" &&
    request === ReviewUI.request && selectionVersion === ReviewUI.selectionVersion;
  if (!current()) return;
  let snap;
  try {
    snap = await api("/api/v1/ui/review/selection", {method:"POST", body:reviewFilters()});
  } catch (error) {
    if (current()) throw error;
    return;
  }
  if (!current()) return;
  clearPicking(); ReviewUI.snapshot = snap.total ? snap : null;
  await loadReview();
}
function findingSource(item) {
  if (item.path_group?.source_count>1) return tr("Источников · {{0}}",[number(item.path_group.source_count)]);
  if (item.event_id) return tr("Запрос {{0}}", [item.event_id]);
  return item.source || (item.session ? tr("Сессия · {{0}}",[item.session]) : null) || tr(item.origin === "detector" ? "Быстрый детектор" : "Фоновый анализ");
}
async function openFindingRule(item) {
  const rule=item.document_rule || item.unmatched_rule;
  const domain = rule?.domain || (!rule && (item.decision?.domain || item.domain));
  if (domain) return openDomainFinding(domain, rule?.scope || item.decision?.scope || item.scope, true);
  const id=rule ? (rule.id || "index-"+rule.index) : item.decision?.rule_id || item.rule_id;
  const scope=rule?.scope || item.decision?.scope || item.scope;
  $("#rules-query").value = "";
  RuleCatalog.selectRuleState("all");
  RuleCatalog.chooseRuleScope(scope);
  RuleCatalog.showRuleSection("rules");
  RuleAudit.showRulesView("list", false);
  await showTab("rules");
  const set = RuleCatalog.setForScope(scope);
  const offset = (set?.file.corp.rule || []).findIndex((r, i) => rule?.index != null
    ? set.domain_indices[i] === rule.index && (!rule.id || rule.id === r.id) : r.id === id);
  if (offset >= 0) {
    RuleCatalog.showRuleSection("domains");
    const button = document.querySelector('#rules-domains [data-scope="'+scope+'"] [data-rule-index="'+set.domain_indices[offset]+'"] .domain-name');
    button.focus();
    button.click();
    return;
  }
  RuleCatalog.revealRule(scope, id, rule?.index);
  const rowId = "rule-" + scope + "-" + id;
  const row = rule?.index == null ? document.getElementById(rowId) :
    [...$("#rules-list").querySelectorAll("[data-rule-index]")].find(row =>
      row.id === rowId && row.dataset.ruleIndex === String(rule.index));
  if (!row && rule) throw new Error(tr("rule_list_changed"));
  if (row && location.hash === "#rules" && RuleCatalog.scope === scope && RuleCatalog.section === "rules" && RuleAudit.view === "list") {
    const edit = row.querySelector(".rule-edit");
    edit.focus();
    edit.click();
  }
}

function reviewRuleInfo(rule) {
  return h("span", {class:"hint"}, scopeLabel(rule.scope), " · ",
    tr(rule.action === "keep" ? "Оставлять открытым" : "Маскировать"));
}

function ruleConflict(rule, finding, disabled = false) {
  return h("div", {class:"rule-conflict"},
    reviewRuleInfo(rule),
    h("code", {}, rule.value),
    workButton("Изменить правило", () => editFindingRule(rule, finding), "secondary", disabled));
}

async function editFindingRule(target, finding) {
  const sets = await api("/api/v1/ui/rules");
  const set = sets.find(set => set.scope === target.scope);
  const rule = set?.file.rule?.[set.rule_indices.indexOf(target.index)] || set?.file.corp.rule?.[set.domain_indices.indexOf(target.index)];
  if (!rule || rule.disabled || (rule.id || "") !== target.id || rule.value !== target.value ||
      rule.kind !== target.kind || rule.action !== target.action) {
    await loadReview(true);
    throw new Error(tr("rule_list_changed"));
  }
  RuleCatalog.openRuleEditor(target.scope, {rule, finding, index:target.index, revision:set.revision, onSaved:() => {
    const failures = [...$("#review-error-list").children].filter(failure =>
      failure.dataset.ruleAddress === `${target.scope}/${target.index}`);
    failures.forEach(failure => failure.remove());
    if (failures.length) syncReviewFeedback();
  }});
}

const reviewErrors = $("#review-errors");
$("#review-open-errors").onclick = () => reviewErrors.showModal();
$("#review-close-errors").onclick = () => reviewErrors.close();

function setReviewFeedback(summary, failures = [], correction = "") {
  ReviewUI.inspectedFailure = null;
  $("#review-error-list").replaceChildren(...failures);
  $("#review-errors-summary").textContent = summary;
  $("#review-error-note").textContent = correction;
  $("#review-error-note").hidden = !correction;
  syncReviewFeedback();
}

function syncReviewFeedback() {
  const count = $("#review-error-list").childElementCount;
  $("#review-open-errors").hidden = !count;
  if (!count && reviewErrors.open) {
    reviewErrors.close();
    $("#review-query").focus({preventScroll:true});
  }
  const summary = $("#review-errors-summary").textContent;
  const status = $("#review-result");
  status.textContent = [$("#review-error-note").textContent, summary, count ? tr("Ошибок · {{0}}", [number(count)]) : ""].filter(Boolean).join(" · ");
  status.title = status.textContent;
  status.classList.remove("err");
}

async function inspectReviewFailure(item, card) {
  if (!item.key || !reviewErrors.open || !card.isConnected || location.hash !== "#review") return;
  reviewErrors.close();
  // Read only the requested key; creating a persisted bulk selection first
  // would duplicate the server work and lose the original receipt.
  ReviewUI.failureKey = item.key;
  const data = await openFindingSet(null, item.key);
  if (location.hash !== "#review" || ReviewUI.keys !== item.key || !card.isConnected || data !== ReviewUI.data) return;
  const current = data?.items?.find(row => row.key === item.key);
  if (!current) {
    if (data) throw new Error(reviewError("entry_not_found"));
    return;
  }
  ReviewUI.inspectedFailure = {card, key:item.key, grouped:item.fromGroup || item.occurrence_keys?.length > 1};
  revealReviewRow(current.key);
  showFinding(current);
}

let rememberHintSequence = 0;
const rememberDialog = $("#review-remembered");
$("#review-close-remembered").onclick = () => rememberDialog.close();
$("#review-open-remembered").onclick = () => {
  rememberDialog.showModal();
  void loadRememberedConflicts();
};

async function loadRememberedConflicts(focus = false) {
  const list = $("#review-remembered-list");
  const status = $("#review-remembered-status");
  status.textContent = tr("Загружаем находки…");
  try {
    const {items} = await api("/api/v1/ui/review/remembered");
    if (!rememberDialog.open) return;
    const fragment = document.createDocumentFragment();
    for (const row of items) {
      const forget = workButton("Снова спрашивать", async () => {
        const result = await api(`/api/v1/ui/review/remembered/${encodeURIComponent(row.id)}/forget`, {
          method:"POST", body:{version:row.version},
        });
        if (result?.ok !== true) throw new Error(tr("Результат не подтверждён"));
        await loadRememberedConflicts(true);
        status.textContent = tr("Запоминание отменено. Правило не изменилось.");
      }, "secondary");
      const open = row.finding_key && workButton("Открыть находку", async () => {
        rememberDialog.close();
        const data = await openFindingSet(null, row.finding_key);
        const item = data?.items?.find(item => item.key === row.finding_key);
        if (!item || location.hash !== "#review" || data !== ReviewUI.data) {
          if (location.hash === "#review" && data) throw new Error(reviewError("entry_not_found"));
          return;
        }
        revealReviewRow(item.key);
        showFinding(item);
      }, "secondary");
      fragment.append(h("li", {class:"review-remembered-row"},
        h("div", {}, h("strong", {}, [kindLabel(row.kind), scopeLabel(row.scope),
          tr(row.action === "mask" ? "Маскировать" : "Оставлять открытым")].join(" · ")),
        h("p", {class:"hint"}, new Date(row.created).toLocaleString(I18N.language === "en" ? "en" : "ru")),
        h("p", {class:"hint"}, row.current
          ? tr("Подтверждённых защищённых повторов: {{0}}", [number(row.protected_repeats)])
          : tr("Правила или настройки изменились. Повторы нужно проверять снова."))),
        h("div", {class:"rule-conflict"}, open, forget)));
    }
    list.replaceChildren(fragment);
    status.textContent = items.length ? "" : tr("Запомненных решений пока нет.");
    if (focus) $("#review-close-remembered").focus();
  } catch {
    status.textContent = tr("Не удалось прочитать запомненные решения.");
  }
}

function actionConflictCard(item, details, attempted) {
  const rule = details?.active_rule;
  const action = details?.requested_action || attempted;
  const label = value => tr(value === "mask" ? "Маскировать" : value === "keep" ? "Оставлять открытым" : "Нет данных");
  const scope = ["personal","team","global"].includes(rule?.scope) ? scopeLabel(rule.scope) : null;
  // A bare index can be reused after a rule edit. If there is no durable address
  // (e.g. a legacy domain), re-read the finding instead of guessing a target.
  const direct = scope && rule.id && Number.isInteger(rule.index) && rule.index >= 0;
  const proof = item.key && item.id && details?.resolution?.ticket ? details.resolution : null;
  const hintId = `remember-conflict-hint-${++rememberHintSequence}`;
  const remember = proof && h("input", {type:"checkbox", "aria-describedby":hintId});
  const issue = h("p", {class:"hint", role:"status", hidden:true});
  const hide = () => {
    const next = card.nextElementSibling || card.previousElementSibling;
    card.remove();
    syncReviewFeedback();
    if (reviewErrors.open) (next?.querySelector("button,summary") || $("#review-close-errors")).focus();
  };
  let busy = false, uncertain = false;
  async function resolve(choice) {
    if (busy || uncertain || !card.isConnected) return;
    if (choice === "keep_current" && !remember?.checked) { hide(); return; }
    if (!proof) return;
    busy = true;
    remember.disabled = true;
    try {
      const result = await api(`/api/v1/ui/review/${item.origin}/${encodeURIComponent(item.id)}/resolve-conflict`, {
        method:"POST", body:{ticket:proof.ticket, attempt:proof.attempt, choice, remember:remember.checked},
      });
      if (result?.ok !== true || !["mask", "keep"].includes(result.action)
          || choice === "mask" && result.action !== "mask"
          || !["personal", "team", "global"].includes(result.scope)
          || typeof result.kind !== "string" || !result.kind
          || [result.created_rule, result.remembered, result.remember_error].some(v => typeof v !== "boolean")
          || Number(result.remembered) + Number(result.remember_error) !== Number(remember.checked))
        throw new TypeError("unconfirmed");
      const message = result.remember_error ? "Правило проверено, но запомнить решение не удалось."
        : result.remembered ? "Решение запомнено. Отменить запоминание можно в «Разобранных»."
        : "Правило маскирования действует для подходящих новых запросов.";
      $("#review-error-note").textContent = tr(message);
      $("#review-error-note").hidden = false;
      hide();
      // Re-read, never re-submit, if the response confirmed a change.
      if (result.created_rule) void loadReview();
    } catch (error) {
      const unknown = error.status >= 500 || error instanceof TypeError || ["TimeoutError","AbortError"].includes(error.name);
      uncertain = unknown || error.messageKey === "review_stale";
      issue.classList.add("err");
      issue.hidden = false;
      issue.textContent = unknown
        ? tr("Результат не подтверждён. Откройте находку перед повторным действием.")
        : reviewError(error.messageKey || error.message);
    } finally {
      remember.disabled = uncertain;
      busy = false;
    }
  }
  const card = h("div", {class:"review-failure review-action-conflict", role:"listitem"},
    h("h3", {}, tr("Решение не применено: уже действует другое правило")),
    h("dl", {class:"review-action-pair"},
      h("div", {}, h("dt", {}, tr("Вы выбрали")), h("dd", {}, label(action))),
      h("div", {}, h("dt", {}, [tr("Действующее правило"),scope].filter(Boolean).join(" · ")),
        h("dd", {}, label(rule?.action)))),
    h("p", {}, tr(direct ? "«Оставить правило» закроет только это сообщение. Изменение правила затронет и другие совпадения."
      : "Откройте находку, чтобы проверить действующее правило.")),
    item.value && h("details", {}, h("summary", {}, tr("Показать значение")), h("code", {dir:"auto"}, item.value)),
    typeof conflictOccurrences === "function" && conflictOccurrences(item),
    proof && h("div", {class:"review-remember-option"},
      h("label", {class:"review-remember-check"}, remember, h("span", {}, tr("Запомнить для таких же случаев"))),
      h("p", {class:"review-remember-warning", id:hintId},
        tr("Это не исключение. Если защита нового запроса не подтверждена, он по-прежнему требует проверки.")),
      proof.domain && h("p", {class:"hint"}, tr("Правило домена может охватывать его поддомены.")),
      proof.can_mask && rule?.action === "keep" && h("p", {class:"hint"},
        tr("Маскирование добавит точное правило в области «{{0}}», только если оно может действовать. Текущее правило не удаляется.", [scopeLabel(proof.attempt.scope)]))),
    issue,
    h("div", {class:"rule-conflict"},
      direct && workButton("Открыть правило", () => {
        reviewErrors.close();
        return openFindingRule({document_rule:rule});
      }, "secondary"),
      item.key && workButton("Открыть находку", () => inspectReviewFailure(item, card), "secondary"),
      proof?.can_mask && workButton("Маскировать", () => resolve("mask"), "secondary"),
      workButton(rule?.action ? "Оставить правило" : "Скрыть сообщение", () => resolve("keep_current"))));
  return card;
}

function reviewFailure(item, error, attempted) {
  if (error.status >= 500 || error.name === "TimeoutError" || error.name === "AbortError" || error instanceof TypeError) {
    // A write can finish before the connection or journal update fails.
    const card = h("div", {class:"review-failure", role:"listitem"},
      h("strong", {}, tr("Результат не подтверждён")),
      h("p", {}, tr("Проверьте, сохранилось ли решение, прежде чем повторять действие. Не отправляйте всю выборку заново.")),
      item.value && h("details", {}, h("summary", {}, tr("Показать значение")), h("code", {dir:"auto"}, item.value)),
      item.key && workButton("Открыть находку", () => inspectReviewFailure(item, card), "secondary"));
    return card;
  }
  if (error.messageKey === "rule_action_conflict") return actionConflictCard(item, error.details, attempted);
  const {finding, rule, conflict} = error.details || {};
  const source = finding || item;
  const blocker = conflict?.rule;
  return h("div", {class:"review-failure", role:"listitem", "data-rule-address":rule ? `${rule.scope}/${rule.index}` : null},
    source.value && h("code", {}, source.value),
    h("p", {}, reviewError(error.messageKey || error.message)),
    rule && ruleConflict(rule, source),
    blocker && h("div", {class:"rule-conflict"}, reviewRuleInfo(blocker), h("code", {}, blocker.value ?? conflict.matched),
      workButton("Открыть правило", () => {
        reviewErrors.close();
        return openFindingRule({document_rule:blocker});
      }, "secondary")),
    finding && h("details", {}, h("summary", {}, tr("Фрагмент")),
      h("blockquote", {class:"candidate-fragment"}, candidateExcerpt(source.context, source.value, source.context_span))));
}

let findingNavigation = 0;
async function adjacentFinding(key, step) {
  let data = ReviewUI.data;
  const index = data.items.findIndex(item => item.key === key);
  const target = data.offset + index + step;
  if (index < 0 || target < 0 || target >= data.total) return;
  const navigation = ++findingNavigation;
  if (target < data.offset || target >= data.offset + data.items.length) {
    ReviewUI.offset = Math.floor(target / data.limit) * data.limit;
    data = await loadReview();
    if (!data || location.hash !== "#review" || navigation !== findingNavigation) return;
  }
  const item = data.items[target - data.offset];
  if (!item) return;
  revealReviewRow(item.key);
  showFinding(item, false);
  const button = $("#finding-detail").querySelector(step > 0 ? ".next-finding" : ".previous-finding");
  (button.disabled ? $("#finding-detail .back-to-findings") : button).focus({preventScroll:true});
  if (matchMedia("(min-width: 801px)").matches)
    document.getElementById("finding-"+item.key)?.scrollIntoView({block:"nearest"});
}
function showFinding(item, moveFocus = true) {
  if (moveFocus) ++findingNavigation;
  const detail=$("#finding-detail");
  const selectedPane = !moveFocus && item?.key === ReviewUI.detailKey
    ? detail.querySelector('[data-pane][aria-selected="true"]')?.dataset.pane : undefined;
  ReviewUI.detailKey=item?.key;
  detail.hidden=!item;
  detail.parentElement.classList.toggle("with-detail",!!item);
  for (const button of $("#review-list").querySelectorAll(".finding-value")) {
    const current = button.id === "finding-" + item?.key;
    button.setAttribute("aria-expanded", String(current));
  }
  if (!item) { detail.replaceChildren(); return; }
  ReviewUI.detailVersion = JSON.stringify([item, activeReview(item)?.id, activeReview(item)?.state, I18N.language, ReviewUI.data.editable]);
  const card=reviewCard(item, selectedPane);
  if(item.job_recommendation && item.job_recommendation.job_id!==item.recommendation?.job_id){
    card.prepend(h("p",{class:"inline-notice"},tr("Решение в этом задании")," · ",item.job_recommendation.reason||reviewError(item.job_recommendation.error)));
  }
  const close=workButton("Назад к списку",()=>{showFinding(null);revealReviewRow(item.key);document.getElementById("finding-"+item.key)?.focus();}, "text-button back-to-findings");
  const data=ReviewUI.data, position=data.offset+data.items.findIndex(row=>row.key===item.key)+1;
  const nav=h("nav", {class:"finding-pager","aria-label":tr("Просмотр находок")}, close,
    h("span", {class:"hint"}, tr("{{0}} из {{1}}", [position, data.total])),
    workButton("Предыдущая находка",()=>adjacentFinding(item.key,-1),"secondary previous-finding",position<=1),
    workButton("Следующая находка",()=>adjacentFinding(item.key,1),"secondary next-finding",position>=data.total));
  for (const [button, name] of [[nav.querySelector(".previous-finding"),"previous"],[nav.querySelector(".next-finding"),"next"]]) {
    button.title=button.textContent; button.setAttribute("aria-label",button.title); button.replaceChildren(icon("arrow"));
    button.classList.add("pager-"+name);
  }
  detail.replaceChildren(nav,card);
  if (moveFocus) {
    close.focus({preventScroll:true});
    if(matchMedia("(max-width: 800px)").matches)detail.scrollIntoView({block:"start"});
  }
}
function findingRow(item, owners) {
  const issue = pendingFinding(item) && !activeReview(item) ? reviewIssue(item) : null;
  const rule = item.decision?.rule_id ? item.decision : item.document_rule ||
    (pendingFinding(item) && !item.proposal?.declined ? item.proposal : null);
  const withoutRule = !rule && ["dismissed","rejected"].includes(item.state);
  const scope = rule?.scope || item.scope;
  const pick=reviewPick(item,owners);
  const checkbox=h("input",{type:"checkbox","aria-label":tr("Выбрать значение: {{0}}",[item.value]),
    onchange:event=>selectReviewItem(item,event.target.checked)});
  updateReviewCheck(checkbox,pick);
  const record=h("button",{class:"finding-value",id:"finding-"+item.key,"aria-controls":"finding-detail",
    "aria-expanded":String(item.key===ReviewUI.detailKey),onclick:()=>showFinding(item)},item.folder_group?.parent || item.value);
  const row=h("tr",{class:pick.selected?"picked":"","data-review-row":item.key,onclick:e=>{
    if (!e.target.closest("button,input,label,a,select") && !e.target.closest("td:first-child") && window.getSelection()?.isCollapsed) showFinding(item);
  }},h("td",{},h("label",{class:"row-check"},checkbox)),
    h("td",{},record,item.path_group ? h("small",{class:"hint"},pathGroupCounts(item.path_group.paths)) : item.occurrence_keys ? h("small",{class:"hint"},tr("Вхождений · {{0}}",[number(item.occurrence_keys.length)])) : null,h("small",{class:"mobile-source"},findingSource(item))),
    h("td",{class:"source-cell"},findingSource(item)),h("td",{},kindLabel(rule?.kind && rule.kind !== "KEEP" ? rule.kind : item.kind), " / ",
      h("span",{class:"hint"},withoutRule ? tr("Без правила") : scope ? scopeLabel(scope) : tr("Область не задана"))),
    h("td",{},h("span",{class:"event-status finding-status", "data-issue":!!issue, "data-proposal":!!item.proposal && !item.proposal.declined && pendingFinding(item)},decisionStatus(item)),issue ? h("small",{class:"hint review-issue"},reviewError(issue)) : null,item.deferred_at ? h("small",{class:"hint"},tr("Отложено")) : null,item.in_dataset?h("small",{class:"hint"},datasetMark(item)):null));
  return row;
}
function updateReviewCheck(input,pick) {
  input.checked=pick.selected>0; input.indeterminate=pick.partial; input.disabled=ReviewUI.stale || !pick.enabled;
}
function syncPageCheck(owners) {
  const states=ReviewUI.data?.items.map(item=>reviewPick(item,owners)).filter(pick=>pick.enabled)||[];
  const all=states.every(pick=>pick.selected&&!pick.partial), some=states.some(pick=>pick.selected);
  const input=$("#review-select-page");
  input.checked=some&&all; input.indeterminate=some&&!all; input.disabled=ReviewUI.stale||!states.length;
}
function refreshReviewChecks() {
  const owners=explicitReviewMembership(),items=new Map(ReviewUI.data.items.map(item=>[item.key,item]));
  for (const row of $("#review-list").querySelectorAll("[data-review-row]")) {
    const item=items.get(row.dataset.reviewRow);
    if (!item) continue;
    const pick=reviewPick(item,owners);
    updateReviewCheck(row.querySelector("input"),pick);row.classList.toggle("picked",pick.selected>0);
  }
  syncPageCheck(owners);
  ReviewUI.renderedSelection=ReviewUI.selectionVersion;
}
const reviewTables = [];
function disposeReviewRows() {
  for (const table of reviewTables) table.rows.dispose();
  reviewTables.length = 0;
}
function revealReviewRow(key) {
  if (ReviewUI.stale) return;
  for (const {items, rows, group} of reviewTables) {
    const index = items.findIndex(item => item.key === key);
    if (index < 0) continue;
    if (group) group.open = true;
    return rows.reveal(index);
  }
}
async function goReviewPage(offset) {
  if (ReviewUI.stale) return;
  ReviewUI.offset=offset;
  const data=await loadReview();
  if (!data || data!==ReviewUI.data || location.hash!=="#review" || document.activeElement!==document.body) return;
  revealReviewRow(data.items[0]?.key);
  const target=$("#review-list .finding-value") || $("#review-list");
  target.focus({preventScroll:true}); target.scrollIntoView({block:"nearest"});
}
function renderReview() {
  const data=ReviewUI.data;
  if (!data) return;
  $("#review-groups").disabled = ReviewUI.stale || !data.items.length;
  const nodes=[];
  const collapsed = new Set(reviewTables.filter(t => t.group && !t.group.open).map(t => t.items[0].kind));
  disposeReviewRows();
  const tables = [];
  const owners=explicitReviewMembership();
  const filters=reviewFilters();
  const filtered=!!(filters.q || filters.kind || filters.action || filters.source!=="all" || filters.sort!=="recent");
  const hasFilters = filtered || filters.status !== ReviewUI.view;
  $("#review-clear-filters").hidden = !hasFilters;
  $("#review-match-count").textContent=data.record_count > data.total && filters.compact ?
    tr("Групп · {{0}} / записей · {{1}}",[number(data.total),number(data.record_count)]) : tr(ReviewUI.view === "pending" ? "Значений в выборке · {{0}}" : "Находок в выборке · {{0}}", [number(data.total)]);
  if (ReviewUI.keys || ReviewUI.filterSet || ReviewUI.jobId || ReviewUI.learningJob) nodes.push(h("div",{class:"inline-notice"},tr(ReviewUI.view === "all" ? "Все вхождения, включая обработанные" : ReviewUI.jobId || ReviewUI.learningJob ? "Результаты выбранного запуска" : "Находки из выбранных источников"),
    workButton("Все находки",()=>showReview())));
  function table(items, title) {
    const columns = ["Выбрать значение", "Значение", "Источник", "Тип / область правила", "Состояние"];
    const body = h("tbody");
    tables.push({body, items});
    return h("table", {class:"console-table findings-table"},
      h("caption", {class:"sr-only"}, title),
      h("thead", {}, h("tr", {}, columns.map((label, index) =>
        h("th", {scope:"col", class:index === 2 ? "source-cell" : null},
          index === 0 ? h("span", {class:"sr-only"}, tr(label)) : tr(label))))),
      body);
  }
  if(!data.items.length) {
    const scoped=!!(ReviewUI.jobId || ReviewUI.learningJob || ReviewUI.keys || ReviewUI.filterSet);
    const emptyProposals = filters.status === "proposals" && !filtered;
    nodes.push(h("div",{class:"empty-state"}, icon("search"), h("strong",{},tr(emptyProposals ? "Готовых предложений ИИ пока нет" : "Находок по этим условиям нет")),
      emptyProposals ? h("p", {}, tr("Откройте находку на проверку и запросите предложение ИИ.")) : null,
      filters.q && ReviewUI.view === "pending"
        ? workButton("Искать в разобранных", () => $("#review-navigation [data-review-view=history]").click()) :
      emptyProposals ? workButton("Нужно решить", () => $("#review-navigation [data-review-view=pending]").click()) :
        hasFilters ? workButton("Сбросить фильтры", resetReviewFilters) :
        scoped || ReviewUI.view==="history" ? workButton("Открыть находки",()=>showReview()) :
          workButton("Найти значения в документе",()=>{showTab("discover");Discovery.showDiscoverView("input");})));
  }
  else if(ReviewUI.groups) {
    const groups = new Map();
    for (const item of data.items) {
      if (!groups.has(item.kind)) groups.set(item.kind, []);
      groups.get(item.kind).push(item);
    }
    for (const [kind, items] of groups) nodes.push(h("details",{open:!collapsed.has(kind),class:"review-group"},h("summary",{},kindLabel(kind)),table(items,kindLabel(kind))));
  } else nodes.push(table(data.items,tr("Находки")));
  $("#review-list").replaceChildren(...nodes);
  for (const {body,items} of tables) {
    const rows = pageRows(body, items.length, (i, membership) => findingRow(items[i],membership), {
      columns:5, estimate:64, virtual:data.limit>100, prepare:explicitReviewMembership,
    });
    reviewTables.push({items, rows, group:body.closest("details")});
  }
  ReviewUI.renderedLanguage = I18N.language;
  ReviewUI.renderedSelection = ReviewUI.selectionVersion;
  $("#review-pagination").replaceChildren(workButton("Назад",()=>goReviewPage(data.offset-data.limit),"secondary",!data.offset),
    h("span",{class:"hint"},tr("{{0}}–{{1}} из {{2}}",[data.total?data.offset+1:0,data.offset+data.items.length,data.total])),
    workButton("Далее",()=>goReviewPage(data.offset+data.limit),"secondary",data.offset+data.limit>=data.total));
  if(ReviewUI.detailKey) {
    const item=data.items.find(i=>i.key===ReviewUI.detailKey);
    if (item && ReviewUI.detailVersion !== JSON.stringify([item, activeReview(item)?.id, activeReview(item)?.state, I18N.language, data.editable])) {
      const detail = $("#finding-detail"), focused = document.activeElement;
      const focusTarget = focused?.matches(".decision-summary h3") ? ".decision-summary h3" : "h2";
      const restoreFocus = detail.contains(focused);
      showFinding(item, false);
      if (restoreFocus) detail.querySelector(focusTarget)?.focus({preventScroll:true});
    }
    else if(!item)showFinding(null,false);
  }
  syncPageCheck(owners);renderReviewSelection();
}
function renderReviewSelection() {
  const data=ReviewUI.data, panel=$("#review-selection"), quick=$("#review-quick-actions");
  if(!data)return;
  const selected=pickedCount(), count=selected || data.total, busy=ReviewUI.busy || !info.editable;
  let modelCount=data.model_count ?? count;
  if (selected) {
    const sizes=ReviewUI.snapshot
      ? Object.entries(ReviewUI.snapshot.path_sizes || {}).filter(([key])=>!ReviewUI.excluded.has(key)).map(([,size])=>size)
      : [...ReviewUI.selected.values()].filter(item=>item.path_group || item.folder_group).map(item=>item.folder_group?.files || item.path_group.paths.length);
    modelCount=selected+sizes.reduce((sum,size)=>sum+size-1,0);
  }
  panel.hidden=!selected || !data.total;
  quick.hidden=!data.total;
  const sources=(data.sources||[]).filter(s=>s.provider!=="none");
  const choices=sources.filter((s,index)=>sources.findIndex(other=>other.model===s.model && other.connection_id===s.connection_id)===index);
  const source=choices.find(s=>s.role===ReviewUI.modelSource)||choices[0];
  if(source)ReviewUI.modelSource=source.role;
  const modelLabel = source => source.provider === "local" ? modelName(source.model) : source.model || "S1";
  const model=choices.length>1?h("select",{id:"review-model-source","aria-label":tr("Модель пересмотра"),onchange:e=>{ReviewUI.modelSource=e.target.value;renderReviewSelection();}},
    ...choices.map(s=>h("option",{value:s.role,selected:s===source},modelLabel(s)))):source?h("strong",{},modelLabel(source)):null;
  const dialog = $("#review-options");
  const controls = h("div", {class: "form-actions"});
  const selectionHead = h("div", {class:"selection-head"}, h("strong", {}, tr("Выбрано: {{0}}",[selected])));
  const batchButton = (full, compact, action, cls, disabled) => {
    const button = workButton(full, action, cls, disabled);
    if (selected && full !== compact) {
      button.setAttribute("aria-label", full);
      button.replaceChildren(h("span", {class:"batch-full"}, full), h("span", {class:"batch-short"}, compact));
    }
    return button;
  };
  const list = [...ReviewUI.selected.values()];
  const inspect = ReviewUI.snapshot ? (ReviewUI.snapshot.inspect || []).some(key=>!ReviewUI.excluded.has(key)) :
    list.some(item=>item.folder_group || item.structure);
  const manualCount = ReviewUI.snapshot ? pickedCount() : list.filter(pendingFinding).length;
  const proposalView = reviewStatus() === "proposals";
  if (ReviewUI.view !== "history" && !proposalView) {
    const label = manualCount && (!ReviewUI.snapshot || ReviewUI.view === "pending")
      ? tr("Создать правила маскирования · {{0}}", [manualCount]) : tr("Создать правила маскирования");
    if (selected) controls.append(batchButton(label, manualCount === selected ? tr("Скрыть") : label, maskSelectedFindings, "primary", busy || !manualCount || inspect));
    if (source) controls.append(batchButton(tr(selected || modelCount!==count ? "Проверить моделью · {{0}}" : "Проверить моделью все {{0}}", [modelCount]),
      tr("Проверить"), () => requestReview(), manualCount ? "secondary" : "primary", busy));
  }
  let closeEffect;
  if (selected && manualCount && ReviewUI.view !== "history") {
    const close = batchButton(tr("Закрыть без правила"), tr("Без правила"), closeSelectedFindings, "secondary", busy);
    if (ReviewUI.snapshot || list.some(item => item.origin === "learning" || item.path_group)) {
      const mixed = ReviewUI.snapshot || list.some(item => item.origin !== "learning" || item.path_group);
      closeEffect = h("small", {id:"batch-close-effect", class:"hint"}, reviewActionLabel(mixed ? "batchMixed" : "batchClose"));
      close.setAttribute("aria-describedby", closeEffect.id);
    }
    controls.append(close);
  }
  if (datasetAvailable) controls.append(batchButton(modelCount!==count ? tr("Добавить примеры в датасет") : tr(selected?"В датасет · {{0}}":"В датасет все {{0}}",[count]), tr("В датасет"),async()=>collectFindings(await selectedPayload(null, true)),"secondary",busy));
  quick.replaceChildren();
  const selectAll = $("#review-select-all");
  selectAll.replaceChildren();
  if(!ReviewUI.snapshot && data.total>selected)
    selectAll.append(workButton(tr("Выбрать все {{0}} по фильтру",[data.total]),selectAllByFilter));
  if(selected)selectionHead.append(workButton("Снять выбор",()=>{clearPicking();renderReview(); $("#review-select-page").focus({preventScroll:true});}));
  const eligible = item => pendingFinding(item) && item.proposal && !item.proposal.declined &&
    (!ReviewUI.jobId || item.proposal.job === ReviewUI.jobId);
  if (proposalView || list.length && list.every(eligible) || ReviewUI.jobId && ReviewUI.outcome === "succeeded") {
    const openDecision = async operation => {
      if (selected && !ReviewUI.snapshot) return confirmReview(list.filter(eligible), operation);
      const version = ReviewUI.selectionVersion;
      const selection = await selectedPayload();
      const matches = [];
      for (let offset = 0; offset < data.total; offset += 250) {
        const params = new URLSearchParams({...reviewFilters(),status:"selection",snapshot:selection.snapshot,offset,limit:250});
        const page = await api("/api/v1/ui/review?" + params);
        if (location.hash !== "#review" || version !== ReviewUI.selectionVersion) return;
        matches.push(...page.items.filter(item => !ReviewUI.excluded.has(item.snapshot_key || item.key) && eligible(item)));
        if (offset+page.limit >= page.total) break;
      }
      if (matches.length) confirmReview(matches,operation);
      else { await loadReview(); toast(tr("Предложения уже изменились. Список обновлён.")); }
    };
    controls.prepend(workButton("Принять предложения", () => openDecision("proposal"), "primary", busy));
    if (proposalView) controls.append(workButton("Отклонить предложения", () => openDecision("decline-proposal"), "secondary", busy));
  }
  if (ReviewUI.view !== "history" && !proposalView) {
    if (source) {
      const optionsTitle = tr("Параметры проверки");
      const open = h("button", {class:"text-button review-settings", type:"button", "aria-haspopup":"dialog", "aria-label":optionsTitle, title:optionsTitle, onclick:()=>dialog.showModal()},
        icon("settings"), h("span", {}, optionsTitle));
      (selected ? selectionHead : quick).append(open);
      dialog.onclose = () => { if (open.isConnected && location.hash === "#review") open.focus({preventScroll:true}); };
      const close = h("button", {class:"primary", type:"button", onclick:()=>dialog.close()}, tr("Готово"));
      const inputs = JSON.stringify([choices, source.role, I18N.language]);
      if (!dialog.open || inputs !== dialog.dataset.inputs) {
        dialog.dataset.inputs = inputs;
        const focusedModel = dialog.open && document.activeElement?.id === "review-model-source";
        if (choices.length > 1) model.autofocus = true;
        else close.autofocus = true;
        const header = h("header",{class:"options-heading"},h("span",{class:"dialog-symbol"},icon("settings")),
          h("div",{},h("h2",{id:"review-options-title"},tr("Параметры проверки"))),
          h("button",{class:"dialog-close",type:"button","aria-label":tr("Закрыть"),onclick:()=>dialog.close()},"×"));
        const modelField = choices.length > 1 ? reviewField("review-model-source","Модель пересмотра",model) :
          h("div",{class:"model-identity"},h("span",{},tr("Модель пересмотра")),model,source.connection ? h("small",{class:"hint"},source.connection) : null);
        const settings = h("div",{class:"options-fields"},modelField);
        dialog.replaceChildren(header,h("div",{class:"options-body"},settings),
          h("footer",{class:"dialog-actions"},close));
        if (focusedModel) model?.focus();
      }
    } else quick.append(workButton("Выбрать модель", () => showTab("settings")));
  }
  panel.replaceChildren();
  if (selected) {
    controls.setAttribute("role","toolbar");
    controls.setAttribute("aria-label",tr("Действия с выбранными находками"));
    controls.setAttribute("aria-controls","review-list");
    controls.setAttribute("focusgroup","toolbar wrap");
    if (!("focusGroup" in HTMLElement.prototype)) {
      const buttons=[...controls.querySelectorAll("button:enabled")];
      const rove = active => buttons.forEach(b=>{b.tabIndex = b === active ? 0 : -1;});
      rove(buttons[0]);
      controls.addEventListener("focusin", e => { if (buttons.includes(e.target)) rove(e.target); });
      controls.addEventListener("keydown", e => {
        const i=buttons.indexOf(e.target), n=buttons.length;
        if (i<0 || !["ArrowLeft","ArrowRight","Home","End"].includes(e.key)) return;
        const step = getComputedStyle(controls).direction === "rtl" ? -1 : 1;
        const next = {Home:0, End:n-1, ArrowRight:(i+step+n)%n, ArrowLeft:(i-step+n)%n};
        e.preventDefault(); buttons[next[e.key]].focus();
      });
    }
    panel.append(selectionHead, controls);
    if (inspect && ReviewUI.view !== "history") panel.append(h("small",{class:"hint"},tr("Для маскирования откройте сводку папки или почтовый адрес отдельно.")));
    if (closeEffect) panel.append(closeEffect);
  }
  else quick.prepend(controls);
  quick.hidden = !data.total || !quick.childElementCount;
}
function pendingFinding(item) {
  return item.state === "open" || item.state === "pending";
}
async function closeSelectedFindings() {
  if (ReviewUI.busy || ReviewUI.stale || !pickedCount()) return;
  const version = ReviewUI.selectionVersion;
  const selection = await selectedPayload(null, true);
  if (location.hash !== "#review" || version !== ReviewUI.selectionVersion || ReviewUI.busy) return;

  const status = $("#review-result");
  setReviewFeedback("");
  setReviewBusy(true);
  renderReviewSelection();
  try {
    const result = await api("/api/v1/ui/review/skip", {method:"POST", body:selection});
    if (version === ReviewUI.selectionVersion) {
      clearPicking();
      ReviewUI.browseSet = null;
    }
    const failures = result.failures.map(({value, error}) => reviewFailure({value}, {messageKey:error}));
    const summary = [
      result.skipped || failures.length ? reviewActionLabel("closedCount") + " · " + number(result.skipped)
        : tr("В выборке больше нет находок на проверку."),
      result.dataset?.drafts ? tr("В датасет · проверено {{0}}, черновиков {{1}}", [0, result.dataset.drafts]) : "",
      result.dataset?.error ? tr("Решение сохранено. Добавьте пример из разобранных находок в датасете.") : "",
    ].filter(Boolean).join(" · ");
    setReviewFeedback(summary, failures);
  } catch (error) {
    status.textContent = reviewError(error.messageKey || error.message);
    status.classList.add("err");
  } finally {
    setReviewBusy(false);
    renderReviewSelection();
    if (location.hash === "#review") await Promise.all([loadReview(), loadInfo()]);
  }
}
async function maskSelectedFindings() {
  if (ReviewUI.busy || ReviewUI.stale) return;
  const snapshot = ReviewUI.snapshot;
  let items = [...ReviewUI.selected.values()].filter(item=>pendingFinding(item) && !item.folder_group && !item.structure);
  if (snapshot) {
    const version = ReviewUI.selectionVersion, excluded = new Set(ReviewUI.excluded);
    items = [];
    for (let offset = 0; ; offset += 250) {
      const params = new URLSearchParams({snapshot:snapshot.snapshot,status:"selection",offset,limit:250});
      const page = await api("/api/v1/ui/review?" + params);
      if (location.hash !== "#review" || version !== ReviewUI.selectionVersion || snapshot !== ReviewUI.snapshot) return;
      items.push(...page.items.filter(item => pendingFinding(item) && !excluded.has(item.snapshot_key || item.key)));
      if (offset + page.items.length >= page.total) break;
    }
  }
  if (items.length) confirmReview(items, "mask");
  else setReviewFeedback(tr("В выборке больше нет находок на проверку."));
}
function confirmReview(items, operation, fromCard = false, explicitChoice = null) {
  const seen = fromCard ? displayedExcerpt(items[0]) : null;
  const dialog = $("#review-confirm"), entries = items.map((item) => {
    const draft = explicitChoice || reviewDraft(item);
    if (operation === "proposal" || operation === "decline-proposal") {
      const proposal = item.proposal;
      return {item, action:operation === "proposal" ? "accept-proposal" : operation, proposal_id:proposal.id,
        kind:proposal.kind, scope:proposal.scope, effect:proposal.action};
    }
    return {item, action:operation, kind:draft.kind, scope:draft.scope, effect:operation};
  });
  if (!entries.length) return;
  const domainEntry = entry => entry.action !== "decline-proposal" && usesDomainRules(entry.effect, entry.kind);
  const origin = document.activeElement;
  dialog.replaceChildren(h("div", { class: "review-confirm-body" }, h("h2", { id: "review-confirm-title" }, tr("Проверить изменения")),
    h("p", { class: "hint" }, tr("Записей: {{0}}", [entries.length])),
    explicitChoice?.confirmScope ? h("p", {class:"hint"}, tr("Область правила не ограничена показанным фрагментом. Подтвердите действие для точного значения.")) : null,
    operation === "mask" && !explicitChoice ? h("p", {}, tr("Выбранные значения будут скрываться в будущих запросах.")) : null,
    h("div", { class: "review-confirm-list" }, ...entries.map((entry) => h("div", {}, h("code", {}, operation !== "decline-proposal" && directoryTarget(entry.item, entry.effect, entry.kind) || entry.item.value),
      h("p", {}, entry.effect === "keep" && entry.item.origin === "learning" ? kindLabel(entry.kind) : `${kindLabel(entry.kind)} · ${scopeLabel(entry.scope)}`),
      domainEntry(entry) ? h("p", {class:"hint"}, domainEffect(entry.item))
        : operation === "mask" && !explicitChoice && !directoryTarget(entry.item, entry.effect, entry.kind) ? null : h("p", { class: "hint" }, operation === "decline-proposal" ? tr("Находка останется на ручной проверке.") : decisionEffect(entry.item,entry.effect,directoryTarget(entry.item,entry.effect,entry.kind))), entry.item.validation_reason ? h("p",{class:"hint"},reviewError(entry.item.validation_reason)) : null))),
    h("div", { class: "form-actions" }, h("button", { class: "primary", id: "review-confirm-apply", onclick: () => { dialog.close(); origin?.focus(); applyReview(entries, fromCard, seen); } }, tr("Применить изменения")),
      h("button", { class: "secondary", autofocus:true, onclick: () => { dialog.close(); origin?.focus(); } }, tr("Отмена")))));
  dialog.showModal();
}
function setReviewBusy(busy) {
  ReviewUI.busy = busy;
  $("#finding-detail").inert = busy;
  $("#finding-detail").setAttribute("aria-busy", String(busy));
}
async function applyReview(entries, fromCard = false, seen = fromCard ? displayedExcerpt(entries[0].item) : null) {
  if (ReviewUI.busy || ReviewUI.stale || !ReviewUI.data) return;
  const page = ReviewUI.data, first = entries[0];
  const navigation = findingNavigation;
  const advance = fromCard && entries.length === 1 && ReviewUI.detailKey === first.item.key;
  const index = advance ? page.items.findIndex(i=>i.key===first.item.key) : -1;
  const following = index >= 0 ? page.items.slice(index+1).map(i=>i.key) : [];
  // Resolving one failed entry must not discard the other failures or submit
  // previously successful entries a second time.
  const inspected = ReviewUI.inspectedFailure;
  const correcting = entries.length === 1 && inspected?.card.isConnected &&
    inspected.key === ReviewUI.keys && inspected.key === first.item.key;
  const originalSummary = correcting ? $("#review-errors-summary").textContent : "";
  const retained = correcting ? [...$("#review-error-list").children].filter(row => inspected.grouped || row !== inspected.card) : [];
  if (correcting && inspected.grouped) {
    for (const detail of inspected.card.querySelectorAll('details[open]')) detail.open = false;
  }
  setReviewFeedback("");
  setReviewBusy(true);
  const failures = [], snapshot = ReviewUI.snapshot;
  let checked = 0, drafts = 0, captureError = false;
  let applied = 0, covered = 0, remembered = 0, lastProgress = performance.now();
  renderReview(true);
  for (const entry of entries) {
    const item = entry.item;
    try {
      const result = item.path_group && entry.action==="mask" ? await api("/api/v1/ui/review/path-prefix",{method:"POST",body:{keys:entry.keys || item.occurrence_keys,prefix:entry.prefix || item.path_group.prefix,scope:item.scope}}) : await api(`/api/v1/ui/review/${item.origin}/${encodeURIComponent(item.id)}/${entry.action}`, {
        method:"POST", body:{kind:entry.kind, scope:entry.scope, proposal_id:entry.proposal_id, whole_path:entry.whole_path,
          occurrences:item.occurrence_keys, expected_excerpt:item.excerpt_id, seen_excerpt:seen}});
      checked += result.dataset?.checked || 0;
      drafts += result.dataset?.drafts || 0;
      if (result.dataset?.error) captureError = true;
      if (result.state === "conflict") throw new Error(reviewError("existing_rule"));
      if (result.state === "remembered_conflict") remembered++; else if (result.already_covered) covered++; else applied++;
      ReviewUI.drafts.delete(item.key);
      const acted = result.closed_keys || (entry.action==="decline-proposal" ? [item.key] : entry.keys || reviewMembers(item));
      reconcileReviewPick(item,acted,snapshot);
    } catch (error) {
      const attempted = entry.action === "accept-proposal" ? item.proposal?.action : entry.action;
      failures.push(reviewFailure(item, error, attempted));
    }
    const processed = applied + covered + remembered + failures.length;
    if (processed < entries.length && performance.now() - lastProgress >= 1000) {
      lastProgress = performance.now();
      $("#review-result").textContent = tr("Обработано {{0}} из {{1}}", [processed, entries.length]);
    }
  }
  if (snapshot && snapshot === ReviewUI.snapshot && pickedCount() === 0) clearPicking();
  setReviewBusy(false);
  const single = entries.length === 1 && applied === 1 ? entries[0] : null;
  const actionMessage = {
    defer: reviewActionLabel("laterDone"),
    "decline-proposal": "Предложение отклонено. Находка осталась на проверке.",
    "accept-proposal": "Предложение принято.",
    dismiss: "Закрыто без правила",
    reject: "Находка отклонена",
  }[single?.action];
  const message = actionMessage ? tr(actionMessage) : applied || !covered && !remembered && !failures.length ? tr("Применено: {{0}}", [applied]) : "";
  const summary = [message, covered ? tr("Уже учтено правилами · {{0}}", [number(covered)]) : "",
    remembered ? tr("Уже разобрано · {{0}}", [number(remembered)]) : "",
    checked || drafts ? tr("В датасет · проверено {{0}}, черновиков {{1}}", [checked,drafts]) : "",
    captureError ? tr("Решение сохранено. Добавьте пример из разобранных находок в датасете.") : ""].filter(Boolean).join(" · ");
  if (correcting) {
    const correction = tr("По открытой находке · {{0}}", [summary || tr("Проверьте сообщение в списке ошибок.")]);
    setReviewFeedback(originalSummary, [...retained, ...failures], correction);
  } else setReviewFeedback(summary, failures);
  const sameCard = advance && !failures.length && ReviewUI.detailKey === first.item.key;
  // Refresh the list independently of the sidebar metrics. A failed GET must
  // not re-submit an already saved decision.
  void loadInfo().catch(() => {});
  let updated = await loadReview();
  if (!sameCard || !updated || navigation !== findingNavigation || location.hash !== "#review" || (ReviewUI.detailKey && ReviewUI.detailKey !== first.item.key)) return;
  const key = first.item.key;
  if (first.action === "defer" && index >= 0 && page.offset + index + 1 >= page.total) {
    showFinding(null);
    const focus = document.getElementById("finding-" + key) || $("#review-result");
    if (focus.id === "review-result") focus.tabIndex = -1;
    focus.focus({preventScroll:true});
    return;
  }
  let next = following.map(id=>updated.items.find(i=>i.key===id)).find(Boolean);
  if (!next && updated.total) {
    const retained = updated.items.findIndex(i=>i.key===key);
    let target = Math.min(page.offset + index, updated.total - 1);
    if (retained >= 0) target = (updated.offset + retained + 1) % updated.total;
    if (target < updated.offset || target >= updated.offset + updated.items.length) {
      ReviewUI.offset = Math.floor(target / updated.limit) * updated.limit;
      updated = await loadReview();
    }
    if (!updated || navigation !== findingNavigation || location.hash !== "#review") return;
    next = updated.items[target - updated.offset];
  }
  if (next && next.key !== key && location.hash === "#review") {
    revealReviewRow(next.key);
    showFinding(next,false);
    $("#finding-detail h2").focus({preventScroll:true});
    document.getElementById("finding-"+next.key)?.scrollIntoView({block:"nearest"});
  } else if (!updated?.total) {
    $("#review-result").tabIndex = -1;
    $("#review-result").focus({preventScroll:true});
  }
}
function reviewModelName(id) {
  return /^v126\.\d+$/.test(id) ? tr("Анализ сессии") : modelName(id);
}
async function requestReview(item) {
  if(ReviewUI.busy || ReviewUI.stale)return;
  if(!ReviewUI.data?.sources.some(s=>s.provider!=="none")){showTab("settings");return;}
  setReviewBusy(true);renderReviewSelection();
  try {
    const selection=await selectedPayload(item ? [item] : undefined);
    const modelSource = ReviewUI.modelSource || "auto";
    const body = {...selection, model_source: modelSource};
    const job=await postOnce("/api/v1/ui/review/jobs",body);
    rememberFindings(job.id);
    if (!item) {
      showTab("jobs/review/"+job.id);
      return;
    }
  } catch(e){
    setReviewFeedback(reviewError(e.messageKey||e.message));
    return;
  }
  finally{setReviewBusy(false);renderReviewSelection();}
  // A short review may finish before the queue poll sees it.
  desk.reviewProgress = null;
  if (location.hash !== "#review") return;
  void refreshJobs();
  const updated = await loadReview({background:true});
  if (updated && location.hash === "#review" && ReviewUI.detailKey === item.key && document.activeElement === document.body)
    $("#finding-detail .decision-summary h3")?.focus({preventScroll:true});
}
function leaveReview() {
  clearTimeout(ReviewUI.filterTimer);
  ++ReviewUI.request;
  ++findingNavigation;
  $("#review-list").setAttribute("aria-busy","false");
  if (!ReviewUI.stale) {
    lockReviewResults(false);
    $("#finding-detail").inert=ReviewUI.busy;
    reviewLoadState("");
  }
}
function lockReviewResults(locked) {
  for (const id of ["review-pagination","review-list","review-selection","review-quick-actions","review-select-all"]) $("#" + id).inert=locked;
  for (const name of ["#review-select-page","#review-groups"]) $(name).disabled=locked || !ReviewUI.data?.items.length;
}
let reviewConflictActivitySignature = "";
function renderReviewConflictActivity(rows = []) {
  const section = $("#review-conflict-activity");
  const list = $("#review-conflict-activity-list");
  if (!section || !list) return;
  const history = ReviewUI.view === "history";
  const title = $("#review-conflict-activity-title");
  const hint = $("#review-conflict-activity-hint");
  const filtered = rows.filter(row => row.state === (history ? "mask_confirmed" : "requires_review"));
  const signature = JSON.stringify([I18N.language, ReviewUI.view, filtered]);
  if (signature === reviewConflictActivitySignature) return;
  reviewConflictActivitySignature = signature;
  const focused = list.contains(document.activeElement) ? document.activeElement : null;
  section.hidden = !filtered.length;
  if (!filtered.length) {
    list.replaceChildren();
    return;
  }
  title.textContent = tr(history ? "Подтверждённые повторы · {{0}}" : "Повторы для проверки · {{0}}", [number(filtered.length)]);
  hint.textContent = tr(history
    ? "В этих запросах замена подтверждена. Отдельные находки по-прежнему разбираются в списке ниже."
    : "Запомненное решение не подтверждено для этих запросов. Откройте отправленный текст и проверьте результат.");
  list.replaceChildren(...filtered.map(row => {
    const button = workButton(tr("Открыть запрос {{0}}", [row.event_id]),
      () => openInspector(row.event_id, "request"), "secondary");
    button.dataset.conflictActivity = row.event_id + ":" + row.kind + ":" + row.scope;
    return h("li", {class:"review-remembered-row"},
      h("div", {}, h("strong", {}, [kindLabel(row.kind), scopeLabel(row.scope)].join(" · ")),
        h("p", {class:"hint"}, new Date(row.time_ms).toLocaleString(I18N.language === "en" ? "en" : "ru"))),
      button);
  }));
  if (focused) {
    const replacement = Array.from(list.querySelectorAll("button")).find(b =>
      b.dataset.conflictActivity === focused.dataset.conflictActivity);
    (replacement || title).focus({preventScroll:true});
  }
}
function reviewLoadState(message) {
  const state=$("#review-load-state");
  state.textContent=message ? tr(message) : ""; state.hidden=!message;
}
async function loadReview(options) {
  clearTimeout(ReviewUI.filterTimer);
  if (location.hash !== "#review") return;
  const preferenceVersion=captureVersion, request=++ReviewUI.request;
  const filters=reviewFilters(), size=$("#review-size").value;
  const signature=JSON.stringify({...filters,snapshot:ReviewUI.filterSet||null,offset:ReviewUI.offset,limit:size});
  const same=!!ReviewUI.data && ReviewUI.signature===signature;
  const background=options?.background===true && same && !ReviewUI.stale;
  for (const button of document.querySelectorAll("[data-review-view]"))
    button.setAttribute("aria-pressed",String(button.dataset.reviewView===ReviewUI.view));
  $("#review-advice-filter").hidden=ReviewUI.view!=="pending";
  $("#review-open-remembered").hidden=ReviewUI.view!=="history";
  if (!background) {
    lockReviewResults(true); $("#finding-detail").inert=true;
    reviewLoadState(same?"Обновляем находки…":"Загружаем находки…");
    if (!same) {
      if (ReviewUI.detailKey) showFinding(null,false);
      disposeReviewRows();
      ReviewUI.data=null;
      $("#review-list").replaceChildren(skeleton("findings",12));$("#review-pagination").replaceChildren();
      $("#review-match-count").textContent="";
      $("#review-selection").hidden=true;$("#review-quick-actions").hidden=true;
      renderReviewConflictActivity();
    }
  }
  if (background) reviewLoadState("Обновляем находки…");
  $("#review-list").setAttribute("aria-busy","true");
  try {
    const params=new URLSearchParams({...filters,stable:true,offset:ReviewUI.offset,limit:size});
    if(ReviewUI.snapshot) params.set("selection_snapshot",ReviewUI.snapshot.snapshot);
    const data=await panelRead("/api/v1/ui/review?"+params, "review");
    if(request!==ReviewUI.request) return;
    if (!data.items.length && data.total && data.offset>=data.total) {
      ReviewUI.offset=Math.floor((data.total-1)/data.limit)*data.limit;
      return loadReview();
    }
    const unchanged=same && !ReviewUI.stale && ReviewUI.renderedLanguage===I18N.language &&
      ReviewUI.renderedSelection===ReviewUI.selectionVersion && JSON.stringify(ReviewUI.data)===JSON.stringify(data);
    ReviewUI.activeJobs=new Map();
    for (const job of data.jobs) for(const key of job.page_keys||[]) {
      if(!ReviewUI.activeJobs.has(key))ReviewUI.activeJobs.set(key,job);
    }
    if (preferenceVersion===captureVersion) syncCapturePreference(data.capture_review,data.editable);
    if (!unchanged) ReviewUI.data=data;
    ReviewUI.offset=data.offset;ReviewUI.browseSet=data.snapshot;ReviewUI.signature=signature;
    ReviewUI.stale=false;reviewLoadState("");
    renderReviewConflictActivity(data.conflict_activity);
    $("#review-badge").textContent=data.pending||"";$("#review-badge").hidden=!data.pending;
    const focus=background ? document.activeElement : null;
    const rowId=focus?.closest("#review-list tr")?.querySelector(".finding-value")?.id;
    lockReviewResults(false);
    if (!unchanged) renderReview();
    $("#finding-detail").inert=ReviewUI.busy;
    if(rowId && !unchanged) {
      revealReviewRow(rowId.slice(8));
      const value=document.getElementById(rowId);
      (focus.matches("input") ? value?.closest("tr")?.querySelector("input") : value)?.focus({preventScroll:true});
    }
    $("#review-result .review-load-error")?.remove();
    return ReviewUI.data;
  } catch(e) {
    if(request!==ReviewUI.request || e.name==="AbortError")return;
    if (!same) $("#review-list").replaceChildren();
    if(ReviewUI.snapshot && (e.messageKey||e.message)==="selection_expired") {
      clearPicking();return loadReview();
    }
    ReviewUI.stale=true;lockReviewResults(true);$("#finding-detail").inert=true;
    reviewLoadState(same?"Обновить не удалось. Показаны последние загруженные находки.":"Не удалось загрузить находки.");
    const result=$("#review-result");
    result.querySelector(".review-load-error")?.remove();
    result.append(h("span",{class:"review-load-error"},reviewError(e.messageKey||e.message),workButton("Повторить",()=>loadReview())));
    if(same && ReviewUI.data) {
      $("#review-list").inert=false;
      for (const control of $("#review-list").querySelectorAll('input[type="checkbox"]')) control.disabled=true;
    }
  } finally {
    if(request===ReviewUI.request) $("#review-list").setAttribute("aria-busy","false");
  }
}
function localizeReviewKinds() {
  const input = $("#review-kind"), selected = input.value;
  input.replaceChildren(h("option",{value:""},tr("Все типы")), ...STANDARD_KINDS.map(kind => h("option",{value:kind},kindLabel(kind))));
  input.value = selected;
}
localizeReviewKinds();
function changedFilter(event) {
  ReviewUI.browseSet=null;clearPicking();ReviewUI.offset=0;showFinding(null);
  if (event?.type !== "input") return loadReview();
  clearTimeout(ReviewUI.filterTimer);
  ++ReviewUI.request;
  cancelPanelRead("review");
  lockReviewResults(true);$("#finding-detail").inert=true;reviewLoadState("Загружаем находки…");
  $("#review-list").setAttribute("aria-busy", "true");
  ReviewUI.filterTimer = setTimeout(loadReview, 250);
}
function resetReviewFilters() {
  $("#review-advice-all").checked = true;
  for(const [key, value] of [["source","all"],["sort","recent"],["query",""],["kind",""],["action",""]])
    $("#review-"+key).value=value;
  changedFilter();
  $("#review-query").focus();
}
$("#review-actions-toggle").onclick = event => {
  const actions = $("#review-actions");
  actions.hidden = !actions.hidden;
  event.currentTarget.setAttribute("aria-expanded", String(!actions.hidden));
};
$("#review-advice-filter").onchange = changedFilter;
if ($("#review-compact")) $("#review-compact").onchange = changedFilter;
$("#review-clear-filters").onclick=resetReviewFilters;
for (const button of document.querySelectorAll("[data-review-view]")) button.onclick = () => {
  ReviewUI.view = button.dataset.reviewView;
  $("#review-advice-all").checked = true;
  changedFilter();
};
for(const id of ["review-source","review-sort","review-kind","review-action"])$("#"+id).onchange=changedFilter;
$("#review-query").oninput=changedFilter;
$("#review-refresh").onclick=()=>{ReviewUI.browseSet=null;loadReview();};
$("#review-size").value=pageSize("kaponir-page-size");
$("#review-size").onchange=e=>{localStorage.setItem("kaponir-page-size",e.target.value);ReviewUI.offset=0;loadReview();};
$("#review-select-page").onchange=event=>{
  if (ReviewUI.stale || !ReviewUI.data) return;
  ++ReviewUI.selectionVersion;
  const owners=explicitReviewMembership();
  for (const item of ReviewUI.data.items) updateReviewPick(item,event.target.checked,owners);
  if(ReviewUI.snapshot && !pickedCount())clearPicking();
  refreshReviewChecks();renderReviewSelection();
};
$("#review-groups").onclick=e=>{if(ReviewUI.stale)return;ReviewUI.groups=!ReviewUI.groups;e.currentTarget.setAttribute("aria-pressed",String(ReviewUI.groups));renderReview();};
TABS.review=()=>{
  for (const table of reviewTables) table.rows.refresh?.();
  return loadReview({background:true});
};
