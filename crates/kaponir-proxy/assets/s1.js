"use strict";

const LearningUI = {
  analysis: null,
  categorization: null,
  history: null,
  generation: {},
  providerDrafts: {},
  dirty: new Set(),
  busy: new Set(),
  view: "pending",
  timer: null,
};
const learningStates = {
  queued: "В очереди",
  running: "Выполняется",
  succeeded: "Обработано",
  failed: "Ошибка",
  evicted: "Вытеснено",
  expired: "Истёк срок",
  pending: "На подтверждение",
  active: "Правило действует",
  rejected: "Отклонено",
  rolled_back: "Отменено",
  rolling_back: "Отменяется",
  applying: "Применяется",
  conflict: "Есть правило",
};
const learningErrors = {
  harness_v126_failed: "Сбой Harness в предыдущей версии. Точная причина не сохранена.",
  harness_timeout: "Harness остановил локальную обработку по лимиту в 8 секунд. Тайм-аут API на этот лимит не влияет.",
  harness_memory_limit: "Harness исчерпал лимит памяти для обработки переписки.",
  harness_stack_limit: "Harness достиг предела вложенности при обработке данных.",
  harness_unsafe_render: "Не удалось безопасно скрыть данные для запроса. Отправка этого запроса заблокирована.",
  harness_review_format: "Модель не вернула пригодные для проверки решения даже после повторной попытки.",
  harness_input_limit: "Размер переписки или число замен превышает лимит Harness.",
  harness_capacity: "Слишком много полей или вложенных значений для одного прохода Harness.",
  harness_init_failed: "Не удалось запустить локальный движок Harness.",
  harness_runtime_error: "Ошибка при выполнении локального анализатора Harness.",
  invalid_harness_request: "Harness сформировал недопустимый запрос. Отправка заблокирована.",
  invalid_harness_result: "Не удалось проверить результат Harness.",
  invalid_harness_span: "Не удалось сопоставить границы находки с исходным текстом.",
  invalid_harness_type: "Harness вернул неизвестный тип находки.",
  invalid_session_snapshot: "Не удалось прочитать сохранённый текст задания.",
  model_response_too_large: "Размер ответа модели превышает допустимый предел.",
  model_queue_timeout: "Служба была занята до конца проверки. Повторите после текущего задания.",
  local_probe_failed: "Служба не подтвердила готовность модели. Проверьте версию воркера и среду запуска.",
  target_occurrence_uncertain: "Точное вхождение не удалось выделить однозначно.",
  scenario_mask: "Модель предлагает скрыть значение",
  scenario_review: "Требуется ручная проверка значения",
  learning_interrupted: "Обработка прервалась. Проверьте уже сохранённые находки перед повтором задания.",
  learning_storage_failed: "Не удалось записать изменения обучения. Проверьте доступ к хранилищу.",
  learning_queue_full: "Очередь заполнена. Повторите после освобождения места.",
  interrupted_application:
    "Применение было прервано. Требуется подтверждение или повтор задания.",
  analysis_provider_required: "Выберите и сохраните источник модели",
  analysis_disabled: "Включите фоновое обнаружение в настройках",
  read_only: "Этот сервер работает в режиме только для чтения.",
  model_timeout: "Модель не ответила вовремя",
  model_connection_failed: "Не удалось подключиться к модели",
  model_http_error: "Модель вернула ошибку HTTP",
  local_model_unavailable:
    "Локальная модель недоступна. Проверьте веса и воркер.",
  categorization_disabled: "Категоризация выключена",
  categorization_failed: "Не удалось категоризировать находку",
  choice_protocol_required:
    "Для категоризации нужен OpenAI или SystemOne Choice",
  classifier_keep: "Классификатор считает значение публичным",
  previously_rejected: "Ранее отклонено пользователем",
  existing_rule: "Для значения уже есть правило",
  configuration_changed: "Подключение изменилось. Повторите задание.",
  invalid_model_response: "Модель вернула ответ в неожиданном формате.",
  invalid_model_json: "Модель вернула некорректный JSON",
  invalid_candidate_response: "Модель нарушила формат находок или допустимые типы. Попробуйте режим «Только значения» в дополнительных параметрах.",
  invalid_classification_response: "Некорректный ответ категоризации",
  model_response_truncated: "Ответ модели обрезан",
  model_context_budget_exceeded: "Вход и лимит ответа превышают контекст модели. Уменьшите вход или увеличьте контекст в дополнительных параметрах.",
  model_input_budget_too_small: "В целевой вход не помещается инструкция модели. Увеличьте целевой вход или уменьшите контекст фрагмента в дополнительных параметрах.",
  invalid_inference_settings: "Проверьте контекст, лимит ответа, резерв, размер пакета и формат JSON.",
  invalid_chunk_settings: "Проверьте пределы разбиения в дополнительных параметрах.",
  document_fragment_limit: "Достигнут предел обращений на документ. Найденное сохранено на подтверждение. Увеличьте предел или разделите документ.",
  model_fragment_cannot_split: "Фрагмент уже нельзя уменьшить. Проверьте контекст, лимит ответа и совместимость модели с JSON.",
  analysis_partial: "Находка из незавершённого анализа. Требуется подтверждение.",
  model_context_or_schema_error: "Среда модели отклонила запрос: проверьте объём контекста и совместимость формата ответа.",
  model_runtime_http_error: "Среда локальной модели вернула ошибку HTTP.",
  model_runtime_start_failed: "Среда не смогла запустить модель. Проверьте совместимость GGUF с этой версией llama.cpp и доступную память.",
  analysis_failed: "Анализ не завершён. Проверьте настройки модели.",
  source_too_large: "Документ слишком большой",
  evaluation_input_too_large: "Исходник вместе с контекстом превышает допустимый размер запроса к локальной модели.",
  document_chunk_limit: "Разделите документ на меньшие части",
  candidate_limit: "Слишком много находок. Разделите документ.",
  job_not_retryable: "Исходник недоступен для повтора",
  rule_was_edited: "Правило изменено вручную. Проверьте его в разделе правил.",
};
const learningError = (code) => tr(learningErrors[code] || code || "—");
const bytesMiB = (bytes) =>
  bytes == null ? "—" : `${(bytes / 1048576).toFixed(1)} MiB`;

// Imported copies of the pinned GGUF get the same preset as the built-in model.
const studyArtifacts = {
  "35276d878e0d1205dd622466623651cacd738732f2495a9a38b51b9fd659123f": "kaponir-privacy-v4-epoch-2",
  "b1b3de114215d9507409a662a501a631095a479a419584e8a2ded6304b19b4f5": "lfm2.5-1.2b-instruct",
  "02a8b7e17487d326e46d68ce0ba24211e1b80a14c4cd0597fa73c1cd697f52ed": "lfm2.5-2.6b",
  "00fe7986ff5f6b463e62455821146049db6f9313603938a70800d1fb69ef11a4": "qwen3.5-4b",
  "91cb2811aebb47ac916aa619d27d4cdd7f4143106b7917accb8ead4cd7f5cbd9": "spark-x2.6-4b",
  "4923ec14f06b968b74d663e5949867d2d9c3bf13a20b8be1a9f9af39989b2bb0": "lfm2.5-8b-a1b",
  "740185b21d22ceb83a11c3aa62ad5842ef32c70f6096d756bbee85a1e4ec34b8": "gemma4-e2b-it-q4km",
  "85a896a047553e842f25297ee5b031d64ff30147d9c4af17b1e4b394cd1fab87": "gemma4-e4b-it-q4km",
};
// Search settings are from model-search-final.csv and its linked run plans.
// Classification uses the separately measured A–D settings for the same GGUF.
const baselineSearch = {context:4096, output:1600, timeout:300};
const searchProfiles = {
  "gemma4-e4b-qat": {top_k:64, reasoning_budget:384, thinking_source_cutoff:1024},
  "nanbeige42-3b": {top_k:20, completion_schema:true, log_temperature:0.2, log_target:2304, prompt_threads:4, maxFragments:64},
  "lfm2.5-1.2b-instruct": {temperature:0.1, top_k:50, repeat_penalty:1.05, log_target:2432},
  "lfm2.5-2.6b": {temperature:0.1, top_k:50, reasoning_budget:384, repeat_penalty:1.1, log_repeat_penalty:1, log_target:1536, log_hints:0, prompt_threads:4},
  "qwen3.5-4b": {repeat_penalty:1, presence_penalty:0, target:2432, prompt_threads:4},
  "gemma4-e4b-it-q4km": {temperature:1, top_k:64, reasoning_budget:2048},
  "lfm2.5-8b-a1b": {temperature:0.2, top_k:80, reasoning_budget:1024, repeat_penalty:1.05},
  "kaponir-privacy-v4-epoch-2": baselineSearch, "qwen3.5-2b": baselineSearch, "qwen3.5-0.8b": baselineSearch,
  "granite42-3b": {...baselineSearch, timeout:1200},
  "spark-x2.6-4b": {...baselineSearch, timeout:1200, prompt_threads:2, generation_threads:2},
  "minicpm5-2b": {...baselineSearch, timeout:600, format:"auto", limitsOnly:true},
  "gemma4-e2b-it-q4km": null,
};
const reviewProfiles = {
  "kaponir-privacy-v4-epoch-2": {timeout:600},
  "gemma4-e4b-qat": {temperature:1, top_k:64},
  "gemma4-e4b-it-q4km": {temperature:1, top_k:64},
  "gemma4-e2b-it-q4km": {temperature:1, top_k:64},
  "qwen3.5-0.8b": {timeout:600}, "qwen3.5-2b": {timeout:600}, "minicpm5-2b": {timeout:600},
  "nanbeige42-3b": {top_k:20, reasoning_budget:null, completion_schema:true},
  "granite42-3b": {temperature:1, reasoning_budget:384, low_effort:true},
  "lfm2.5-1.2b-instruct": {temperature:0.1, top_k:50, reasoning_budget:null, repeat_penalty:1.05},
  "lfm2.5-2.6b": {temperature:0.1, top_k:50, repeat_penalty:1.1},
  "lfm2.5-8b-a1b": {temperature:0.2, top_k:80, reasoning_budget:1024, repeat_penalty:1.05},
  "spark-x2.6-4b": {temperature:1, top_k:0, reasoning_effort:"low"},
  "qwen3.5-4b": {temperature:1, top_k:64},
};
const inferenceFields = {context_tokens:"context-tokens", max_output_tokens:"output-tokens",
  reserve_tokens:"reserve-tokens", batch_size:"batch-size", response_format:"response-format"};
const defaultInference = {context_tokens:4096, max_output_tokens:1600, reserve_tokens:64, batch_size:2, response_format:"auto"};

function measuredModelId(id, models = WORKER.data?.models || {}) {
  const sha = models[id]?.sha256;
  return studyArtifacts[sha] || Object.keys(searchProfiles).find(key => sha && models[key]?.sha256 === sha) || id;
}
function studyModelId(role) {
  return measuredModelId(modelSelect(role).value);
}
function chosenLocalPreset(role, studyId = studyModelId(role)) {
  const search = role !== "categorization";
  const row = (search ? searchProfiles : reviewProfiles)[studyId];
  if (!row) return null;
  const {context=16384, output=4096, timeout=1200, format="grammar", target=0,
    maxFragments=256, limitsOnly=false, ...sampling} = row;
  const full = context === 16384;
  const generation = limitsOnly ? null : {
    temperature:0, top_k:40, top_p:0.95, min_p:0, seed:full ? 42 : null,
    parse_reasoning:full, reasoning_budget:search ? null : 2048, retry_output_tokens:full ? 8192 : null,
    ...(full ? {prompt_threads:2, generation_threads:2} : {}), ...(target ? {target} : {}), ...sampling,
  };
  return {inference:{context_tokens:context, max_output_tokens:output, reserve_tokens:64,
    batch_size:8, response_format:format, local_generation:generation},
    timeout:search ? timeout : timeout * 1000, maxCandidates:24, target, maxFragments};

}
function writeInference(role, inference) {
  for (const [key, field] of Object.entries(inferenceFields))
    $(`#${role}-${field}`).value = inference?.[key] ?? defaultInference[key];
  LearningUI.generation[role] = inference?.local_generation ?? null;
}
const apiProfiles = {analysis:{manual:new Set()},categorization:{manual:new Set()}};
function isChatApi(role) {
  return $("#" + role + "-provider").value === "api";
}

function categorizationProviderAvailable(provider) {
  if (LearningUI.analysis?.settings.provider === "api")
    return provider === "analysis" || provider === "s1";
  return provider !== "analysis";
}

const apiCatalogs = {analysis: {}, categorization: {}};
function catalogConnection(role) {
  return {role, url: $("#" + role + "-url").value.trim(), key: $("#" + role + "-key").value.trim() || null,
    clear_key: $("#" + role + "-clear-key").checked};
}
function catalogIdentity(connection) {
  const saved = LearningUI[connection.role];
  // A saved key may have changed since the last time this form was opened.
  return JSON.stringify([connection, saved?.revision, saved?.key_saved]);
}
function renderApiPicker(role) {
  const apiMode = isChatApi(role), state = apiCatalogs[role];
  const input = $("#" + role + "-api-model"), select = $("#" + role + "-api-catalog");
  const rows = state.result?.models || [];
  const listed = rows.some(row => row.id === input.value);
  const useList = apiMode && rows.length > 0 && state.mode !== "manual" &&
    (state.mode === "list" || !input.value || listed);
  $("#" + role + "-manual-field").hidden = !!useList;
  $("#" + role + "-catalog-field").hidden = !useList;
  $("#" + role + "-catalog-actions").hidden = !apiMode;
  const toggle = $("#" + role + "-catalog-toggle");
  toggle.hidden = !rows.length;
  toggle.textContent = tr(useList ? "Ввести ID вручную" : "Выбрать из списка");
  const url = $("#" + role + "-url");
  $("#" + role + "-catalog-refresh").disabled = !LearningUI[role]?.editable || LearningUI.busy.has(role) ||
    state.loading || !url.value.trim() || !url.validity.valid;
  const s1Mode = role === "categorization" && $("#categorization-provider").value === "s1";
  const required = apiMode || s1Mode && $("#categorization-protocol").value !== "probabilities";
  const editable = LearningUI[role]?.editable && !LearningUI.busy.has(role);
  input.disabled = !editable || !(apiMode || s1Mode) || !!useList;
  select.disabled = !editable || !useList;
  if (apiMode) input.setAttribute("aria-describedby", role + "-catalog-status");
  else input.removeAttribute("aria-describedby");
  input.required = required && !useList;
  select.required = required && !!useList;
  if (useList) {
    if (select._catalog !== rows || select._custom !== (listed ? "" : input.value)) {
      select.replaceChildren(h("option", {value:""}, tr("Выберите модель")),
        !listed && input.value ? h("option", {value:input.value}, input.value) : null,
        ...rows.map(row => h("option", {value:row.id}, row.id)));
      select._catalog = rows;
      select._custom = listed ? "" : input.value;
    }
    select.value = input.value;
  }
  const status = $("#" + role + "-catalog-status");
  status.hidden = !apiMode;
  const messages = {
    unauthorized: "Провайдер отклонил доступ к каталогу. Проверьте ключ или введите ID модели.",
    unavailable: "Каталог недоступен. Можно повторить загрузку или ввести ID модели.",
    unsupported: "Этот endpoint не предоставляет каталог моделей. Введите ID модели.",
    empty: "Каталог пуст. Введите ID модели.",
    too_large: "Список моделей слишком велик для загрузки. Введите ID модели.",
  };
  const message = state.loading ? tr("Загружаем модели…") : rows.length ?
    tr("Моделей в каталоге · {{0}}", [number(rows.length)]) : state.result ?
    tr(messages[state.result.status] || messages.unavailable) : tr("Укажите адрес API для загрузки каталога.");
  if (status.textContent !== message) status.textContent = message;
}
function loadApiCatalog(role, refresh = false) {
  const connection = catalogConnection(role), state = apiCatalogs[role];
  const identity = catalogIdentity(connection);
  if (!refresh && state.identity === identity) return state.promise;
  if (!isChatApi(role) || !connection.url || !URL.canParse(connection.url) || !/^https?:$/.test(new URL(connection.url).protocol)) {
    state.identity = null; state.loading = false; state.result = null; state.promise = null;
    renderApiPicker(role);
    return;
  }
  if (state.identity !== identity) state.result = null;
  state.identity = identity;
  state.loading = true;
  const request = api("/api/v1/ui/model-catalog", {method:"POST", body:connection})
    .catch(() => ({status:"unavailable", models:[]}))
    .then(result => {
      if (state.promise !== request || identity !== catalogIdentity(catalogConnection(role)) || !isChatApi(role)) return;
      state.loading = false; state.result = result;
      renderApiPicker(role);
      return result;
    });
  state.promise = request;
  renderApiPicker(role);
  return request;
}
function displayApiLimits(role, source) {
  const values = ["context-tokens","output-tokens","batch-size"].map(field => number(Number($("#"+role+"-"+field).value)));
  const summary = tr("Настройки запроса · контекст {{0}}, ответ до {{1}} токенов, пакет до {{2}} значений.", values);
  const manual = [...apiProfiles[role].manual].map(field => document.getElementById(role+"-"+field)?.labels?.[0]?.querySelector("span")?.textContent).filter(Boolean);
  const profile=apiProfiles[role].profile;
  const exceeds = profile && ((profile.reported_context && Number($("#"+role+"-context-tokens").value)>profile.reported_context) ||
    (profile.reported_output && Number($("#"+role+"-output-tokens").value)>profile.reported_output));
  $("#"+role+"-api-profile-note").textContent = [source, summary, manual.length ? tr("Задано вручную · {{0}}.",[manual.join(", ")]) : "",
    exceeds ? tr("Ручное значение превышает опубликованный лимит этой модели.") : ""].filter(Boolean).join(" ");
}
function applyApiLimits(role, profile) {
  const {manual} = apiProfiles[role];
  function assign(field, recommended) {
    const input = $("#"+role+"-"+field);
    if (!manual.has(field)) input.value = recommended;
    return Number(input.value);
  }
  const window = assign("context-tokens",profile.inference.context_tokens);
  const reserve = assign("reserve-tokens",Math.max(1,Math.min(512,Math.floor(window/32))));
  const output = assign("output-tokens",Math.max(1,Math.min(profile.inference.max_output_tokens,Math.floor(window/4),window-reserve-1)));
  assign("batch-size",Math.max(1,Math.min(32,Math.floor(output/200))));
  assign("response-format",profile.inference.response_format);
  assign("timeout",profile.timeout_seconds*(role==="analysis"?1:1000));
  if (role==="analysis") {
    assign("max-candidates",Math.max(1,Math.min(128,Math.floor(output/64))));
    assign("target-input",0); assign("hint-tokens",256); assign("chunk-strategy","auto");
  }
  LearningUI.generation[role]=null;
  let source = profile.reported_context ? tr("Контекст по каталогу API · {{0}} токенов.",[number(profile.reported_context)]) :
    tr("Провайдер не указал размер контекста. Выбран совместимый профиль.");
  if (profile.reported_output) source+=" "+tr("Лимит ответа API · {{0}} токенов.",[number(profile.reported_output)]);
  displayApiLimits(role,source);
}
function planApiProfile(role, force=false) {
  const state=apiProfiles[role], url=$("#"+role+"-url").value.trim(), model=$("#"+role+"-api-model").value.trim();
  const identity=JSON.stringify([url,model]), note=$("#"+role+"-api-profile-note");
  if (!isChatApi(role) || !url || !model) { state.identity=null; state.profile=null; return; }
  if (!force && state.identity===identity) return state.promise;
  state.identity=identity;
  state.profile=null;
  const run=++state.sequence;
  note.textContent=tr("Проверяем лимиты модели…");
  state.promise=Promise.resolve(loadApiCatalog(role)).then(catalog => {
    return catalog?.models.find(row => row.id === model)?.profile || catalog?.fallback;
  }).then(profile=>{
    if (run!==state.sequence || !isChatApi(role) || identity!==JSON.stringify([$("#"+role+"-url").value.trim(),$("#"+role+"-api-model").value.trim()])) return;
    if (!profile) {
      state.identity = null;
      note.textContent = tr("Параметры запроса сохранены. Пересчёт можно повторить после подключения к API.");
      return;
    }
    state.profile=profile;
    applyApiLimits(role,profile);
  }).catch(error=>{if(run===state.sequence){note.textContent=learningError(error.messageKey||error.message);state.identity=null;}});
  return state.promise;
}
function updateProfileNote(role, g = LearningUI.generation[role]) {
  const note = $(`#${role}-profile-note`);
  const id = studyModelId(role);
  const partial = role !== "categorization" && (id === "minicpm5-2b" || id === "gemma4-e2b-it-q4km");
  const preset = chosenLocalPreset(role);
  if (role !== "worker") {
    const fieldsMatch = preset && Object.entries(inferenceFields).every(([key, field]) =>
      String($("#"+role+"-"+field).value)===String(preset.inference[key]));
    const samplingMatch = preset && Object.keys({...g,...preset.inference.local_generation}).every(key=>(g?.[key]??null)===(preset.inference.local_generation?.[key]??null));
    const profileMatch = role === "categorization" ||
      Number($("#analysis-target-input").value)===(preset?.target??0) && $("#analysis-chunk-strategy").value==="auto" &&
      Number($("#analysis-max-fragments").value)===(preset?.maxFragments??256) && Number($("#analysis-hint-tokens").value)===256 &&
      Number($("#analysis-max-candidates").value)===(preset?.maxCandidates??24);
    $("#" + role + "-preset").hidden = !preset || (fieldsMatch && samplingMatch && profileMatch && Number($("#"+role+"-timeout").value)===preset.timeout);
    const source = $("#" + role + "-study");
    source.hidden = !preset && !partial;
    source.href = id === "kaponir-privacy-v4-epoch-2"
      ? "https://github.com/miqonee/Kaponir/tree/main/research/privacy-training#readme"
      : "https://github.com/miqonee/Kaponir/blob/main/docs/experiments/model-search-final.csv";
  }
  note.hidden = !g && !partial && role === "worker";
  if (!g && !partial) note.textContent = tr("Параметры для этой модели можно задать вручную.");
  if (!g && partial) note.textContent = id === "minicpm5-2b"
    ? tr("В архиве поиска подтверждены только лимиты контекста и ответа.")
    : tr("Параметры исторического поиска не подтверждены. Используются обычные настройки.");

  if (g) note.textContent = tr("Параметры исследования · температура {{0}}, top_p {{1}}, top_k {{2}}, min_p {{3}}, seed {{4}}, бюджет рассуждений {{5}}.",
    [g.temperature, g.top_p, g.top_k, g.min_p, g.seed ?? "—", g.reasoning_budget ?? 0]);
  if (g && role === "analysis" && preset) note.textContent += " " + tr("Профиль для поиска по документам взят из таблицы исследования.");
  if (g?.thinking_source_cutoff) note.textContent += " " + tr("Рассуждения включаются до {{0}} токенов исходного текста.", [g.thinking_source_cutoff]);
}
function applySearchLimits(preset) {
  if (preset?.inference.local_generation) $("#analysis-discovery-mode").value = "typed";
  $("#analysis-target-input").value = preset?.target ?? 0;
  $("#analysis-hint-tokens").value = preset ? 256 : 0;
  $("#analysis-max-candidates").value = preset?.maxCandidates ?? 24;
  $("#analysis-max-fragments").value = preset?.maxFragments ?? 256;
  $("#analysis-chunk-strategy").value = "auto";
}
function applyLocalPreset(role) {
  if ($(`#${role}-provider`).value !== "local") return;
  const preset = chosenLocalPreset(role);
  writeInference(role, preset?.inference);
  $(`#${role}-timeout`).value = preset?.timeout ?? (role === "analysis" ? 180 : 30000);
  if (role === "analysis") applySearchLimits(preset);
  updateProfileNote(role);
}

// The catalogue label also covers custom HF registrations whose IDs are hashes.
function suggestGliner(model, label) {
  const name = (label || "") + " " + (model || "");
  const size = name.match(/(?:^|[^a-z0-9.])e?(\d+(?:\.\d+)?)b(?=$|[^a-z0-9])/i);
  return !!size && Number(size[1]) > 0 && Number(size[1]) <= 8;
}

function glinerControl() {
  const check = h("input", {type:"checkbox"});
  const install = h("button", {type:"button",class:"secondary"}, tr("Установить GLiNER Guard"));
  const info = h("p", {class:"hint"});
  const status = h("span", {class:"hint",role:"status"});
  const body = h("div", {class:"form-stack"},
    h("label", {class:"check"}, check, tr("Дополнительная модель · GLiNER Guard")), info,
    h("div", {class:"form-actions"}, install, status));
  const fold = h("details", {}, h("summary", {}, tr("Дополнительная модель · GLiNER Guard")));
  const node = h("div", {}, fold);
  let current, installing = false, latest;
  function render() {
    if (!current) return;
    const {worker, model, label, editable, active} = current;
    const state = worker.gliner_helper?.state;
    check.disabled = !editable || !active || (!check.checked && state !== "ready");
    const recommended = suggestGliner(model, label);
    fold.hidden = recommended || check.checked;
    const parent = fold.hidden ? node : fold;
    if (body.parentNode !== parent) parent.append(body);
    info.textContent = tr(recommended ? "Для этой локальной модели можно добавить фоновый поиск пропущенных узлов и логинов. Находки поступят на ручную проверку." :
      "Помощник ищет пропущенные узлы и логины в фоне и предлагает их для ручной проверки.");
    install.hidden = state === "ready" || !model;
    install.disabled = installing || !editable || !worker.enabled || !worker.gliner_helper || state === "installing";
    status.textContent = tr(!worker.enabled ? "Запустите службу локальных моделей." :
      !worker.gliner_helper ? "Обновите локальный воркер для установки помощника." :
      state === "installing" ? "Устанавливаются зависимости и веса GLiNER…" :
      state === "failed" ? "Установка не удалась. Можно повторить." :
      state === "ready" ? "GLiNER Guard установлен" : "Веса 1,23 ГБ и зависимости для CPU");
  }
  async function poll() {
    installing = true;
    try {
      while (node.isConnected && current.worker.gliner_helper?.state === "installing") {
        await new Promise(resolve => setTimeout(resolve, 2000));
        if (!node.isConnected) return;
        current.worker = await api("/api/v1/ui/worker");
        latest = current.worker.gliner_helper;
        render();
      }
    } catch (error) { status.textContent = error.message; }
    finally { installing = false; render(); }
  }
  install.onclick = async () => {
    install.disabled = true;
    try {
      latest = current.worker.gliner_helper = await api("/api/v1/ui/worker/gliner/install", {method:"POST",body:{}});
      render();
      if (!installing) await poll();
    } catch (error) { render(); status.textContent = error.message; }
  };
  return {node, check, update(options) {
    current = {...options,worker:{...options.worker}};
    if (latest && current.worker.enabled) current.worker.gliner_helper = latest;
    render();
    if (!installing && options.worker.gliner_helper?.state === "installing") queueMicrotask(() => {
      if (!installing && node.isConnected) poll();
    });
  }};
}
let analysisGliner;

function learningFormVisibility() {
  const a = $("#analysis-provider").value,
    c = $("#categorization-provider").value;
  for (const option of $("#categorization-provider").options) {
    option.disabled = option.hidden = !categorizationProviderAvailable(option.value);
  }
  $("#analysis-local-fields").hidden = a !== "local";
  if (!analysisGliner) {
    analysisGliner = glinerControl();
    analysisGliner.check.checked = !!LearningUI.analysis?.settings.gliner_helper;
    $("#analysis-local-fields").append(analysisGliner.node);
  }
  const analysisPick = $("#analysis-local-model");
  analysisGliner.update({worker:WORKER.data || {}, model:analysisPick.value,
    label:analysisPick.selectedOptions[0]?.textContent, editable:LearningUI.analysis?.editable, active:a === "local"});

  $("#analysis-api-fields").hidden = a !== "api";
  $("#analysis-session-field").hidden = a !== "api";
  $("#analysis-post-fields").hidden = !$("#analysis-post-review").checked;
  const post = LearningUI.analysis?.settings.post_review;
  const samePost = post && post.url === $("#analysis-post-url").value.trim() &&
    post.protocol === $("#analysis-post-protocol").value && post.model === $("#analysis-post-model").value.trim();
  const postSaved = samePost && LearningUI.analysis?.post_review_key_saved;
  $("#analysis-post-clear").closest("label").hidden = !postSaved;
  if (!postSaved) $("#analysis-post-clear").checked = false;
  $("#analysis-post-key").placeholder = tr(postSaved ? "Сохранённый ключ останется без изменений" : "Введите ключ, если он требуется");
  $("#analysis-review-timing").hidden = $("#analysis-background").checked || !$("#analysis-auto-review").checked;
  $("#categorization-local-fields").hidden = c !== "local";
  $("#categorization-api-fields").hidden = !["api", "s1"].includes(c);
  const legacy = LearningUI.categorization?.settings;
  $("#categorization-legacy-field").hidden = !(c === "s1" && legacy?.http.url && legacy.http.protocol === "probabilities");
  $("#categorization-url").placeholder = c === "s1" ? "https://s1.example/endpoint" : "https://api.example/v1/chat/completions";
  const endpointHelp = $("#categorization-url-help");
  endpointHelp.textContent = tr(c === "s1" ? "Укажите адрес сервера S1 для выбранного протокола." : "Для OpenAI-совместимого API подойдут адреса /v1, /chat/completions или /models.");
  $("#categorization-none-note").hidden = c !== "none";
  const analysisNote = $("#categorization-analysis-note");
  analysisNote.hidden = c !== "analysis";
  if (!analysisNote.hidden)
    analysisNote.textContent = tr("Модель из настроек обнаружения · {{0}}", [LearningUI.analysis.settings.model]);
  $("#categorization-timeout-field").hidden = c === "none" || c === "analysis";
  $("#categorization-inference-settings").hidden = !["local", "api"].includes(c);
  $("#analysis-timeout").max = a === "local" ? "1800" : "300";
  $("#categorization-timeout").max = c === "local" ? "1800000" : c === "api" ? "300000" : "60000";
  $("#analysis-url").required = a === "api";
  $("#categorization-url").required = c === "s1" || c === "api";
  for (const role of ["analysis", "categorization"]) {
    const data = LearningUI[role],
      busy = LearningUI.busy.has(role),
      form = $(`#${role}-form`);
    const apiNote = form.querySelector(".api-profile");
    if (apiNote) apiNote.hidden = !isChatApi(role);
    for (const input of form.querySelectorAll("input,select,button"))
      input.disabled = busy || !data?.editable;
    for (const input of form.querySelectorAll(":scope [hidden] :is(input,select)")) input.disabled = true;
    $(`#${role}-clear-key`).disabled =
      busy || !data?.editable || !data?.key_saved;
    const savedUrl = role === "analysis" ? data?.settings.url : data?.settings.http.url;
    const savedKeyHere = data?.key_saved && !data.uses_analysis_api && savedUrl === $("#"+role+"-url").value.trim();
    const clear = $("#"+role+"-clear-key");
    clear.closest("label").hidden = !savedKeyHere;
    clear.disabled ||= !savedKeyHere;
    if (!savedKeyHere) clear.checked = false;
    $("#"+role+"-key").placeholder = tr(savedKeyHere ? "Сохранённый ключ останется без изменений" : "Введите ключ, если он требуется");
    $(`#${role}-test`).hidden = ["none", "analysis"].includes(role === "analysis" ? a : c);
    const local = (role === "analysis" ? a : c) === "local",
      button = $(`#${role}-test`);
    button.textContent = tr(local ? "Проверить запуск" : "Проверить подключение");
    renderApiPicker(role);
    if (local) button.disabled = busy || !data?.editable || !WORKER.data?.enabled || !!localModelIssue(selectedModel(role));
  }
  $("#analysis-post-key").disabled ||= $("#analysis-post-clear").checked;
  $("#analysis-threshold").disabled ||= !$("#analysis-auto").checked;
  if (typeof renderModelCards === "function") renderModelCards();
}
function renderLearningForms() {
  for (const role of ["analysis", "categorization"]) {
    const data = LearningUI[role];
    if (!data) continue;
    if (LearningUI.dirty.has(role)) {
      if (role !== "categorization" || categorizationProviderAvailable($("#categorization-provider").value)) continue;
      LearningUI.dirty.delete(role);
      const status = $("#categorization-result");
      status.textContent = "";
      status.classList.remove("err");
    }
    const s = data.settings;
    const provider = data.uses_analysis_api ? "analysis" : s.provider;
    writeInference(role, s.inference);
    const profile=apiProfiles[role];
    ++profile.sequence; profile.profile=null; profile.promise=null;
    profile.manual=new Set(s.api_manual || []);
    profile.identity=JSON.stringify([role==="analysis" ? s.url : s.http.url,role==="analysis" ? s.model : s.http.model]);
    LearningUI.providerDrafts[role] = {provider};
    if (role === "categorization" || s.provider === "local") ensureModelChoice(canonicalModel(s.model), role);
    $(`#${role}-provider`).value = provider;
    if (role === "analysis") {
      if (analysisGliner) analysisGliner.check.checked = !!s.gliner_helper;
      $("#analysis-enabled").checked = s.enabled;
      $("#analysis-local-model").value =
        s.provider === "local" ? canonicalModel(s.model) : defaultLocalModel;
      $("#analysis-api-model").value = s.provider === "api" ? s.model : "";
      $("#analysis-url").value = s.url;
      $("#analysis-background").checked = s.background;
      $("#analysis-session-context").value = s.session_context === "full" ? "full" : "protected";
      $("#analysis-auto-review").checked = s.auto_review;
      $(`#analysis-review-timing [value="${s.review_timing === "after_answer" ? "after_answer" : "as_found"}"]`).checked = true;
      $("#analysis-auto").checked = s.auto_apply;
      $("#analysis-post-review").checked = !!s.post_review;
      $("#analysis-post-protocol").value = s.post_review?.protocol || "decisions";
      $("#analysis-post-url").value = s.post_review?.url || "";
      $("#analysis-post-model").value = s.post_review?.model || "";
      $("#analysis-post-key").value = "";
      $("#analysis-post-clear").checked = false;
      $("#analysis-threshold").value = Math.round(s.threshold * 100);
      $("#analysis-timeout").value = s.timeout_seconds;
      $("#analysis-parallelism").value = s.parallelism;
      $("#analysis-chunk-strategy").value = s.chunking?.strategy || "auto";
      $("#analysis-discovery-mode").value = s.chunking?.discovery_mode || "typed";
      for (const [key, field] of Object.entries({target_input_tokens:"target-input", context_hint_tokens:"hint-tokens", max_candidates:"max-candidates", max_fragments:"max-fragments"}))
        $(`#analysis-${field}`).value = s.chunking?.[key] ?? ({target_input_tokens:0,context_hint_tokens:0,max_candidates:24,max_fragments:256})[key];
    } else {
      $("#categorization-local-model").value = canonicalModel(s.model);
      $("#categorization-protocol").value = s.http.protocol === "probabilities" && s.provider === "s1" ? "probabilities" : "systemone";
      $("#categorization-api-model").value = s.http.model || "";
      $("#categorization-url").value = s.http.url;
      $("#categorization-timeout").value = s.http.timeout_ms;
    }
    if (isChatApi(role)) displayApiLimits(role,tr("Сохранённые параметры API."));
    updateProfileNote(role);
    $(`#${role}-key`).value = "";
    $(`#${role}-clear-key`).checked = false;
  }
  learningFormVisibility();
  const role = location.hash.slice(1);
  if (["analysis", "categorization"].includes(role) && isChatApi(role)) loadApiCatalog(role);
}
function readLearningForm(role) {
  const saved = LearningUI[role]?.settings || {};
  let settings;
  if (role === "analysis") {
    const provider = $("#analysis-provider").value;
    settings = {
      ...saved,
      enabled: $("#analysis-enabled").checked,
      provider,
      model:
        provider === "api"
          ? $("#analysis-api-model").value.trim()
          : $("#analysis-local-model").value,
      url: $("#analysis-url").value.trim(),
      background: $("#analysis-background").checked,
      session_context: provider === "api" ? $("#analysis-session-context").value : "protected",
      gliner_helper: analysisGliner.check.checked,
      auto_review: $("#analysis-auto-review").checked,
      review_timing: $("#analysis-review-timing input:checked").value,
      auto_apply: $("#analysis-auto").checked,
      post_review: $("#analysis-post-review").checked ? {
        protocol: $("#analysis-post-protocol").value,
        url: $("#analysis-post-url").value.trim(),
        model: $("#analysis-post-model").value.trim(),
      } : null,
      threshold: Number($("#analysis-threshold").value) / 100,
      timeout_seconds: Number($("#analysis-timeout").value),
      parallelism: Number($("#analysis-parallelism").value),
    };
  } else {
    settings = {
      ...saved,
      provider: $("#categorization-provider").value,
      scenario: undefined,
      model: $("#categorization-local-model").value,
      http: {
        ...saved.http,
        url: $("#categorization-url").value.trim(),
        protocol: isChatApi(role) ? "openai" : $("#categorization-provider").value === "s1" ? $("#categorization-protocol").value : saved.http.protocol,
        model: $("#categorization-api-model").value.trim() || null,
        timeout_ms: Number($("#categorization-timeout").value),
        disclosure: "l2",
      },
    };
  }
  const key = $(`#${role}-key`).value.trim();
  settings.inference = Object.fromEntries(Object.entries({context_tokens:"context-tokens", max_output_tokens:"output-tokens", reserve_tokens:"reserve-tokens", batch_size:"batch-size"}).map(([key,field]) => [key,Number($(`#${role}-${field}`).value)]));
  if (settings.provider === "local" && LearningUI.generation[role])
    settings.inference.local_generation = LearningUI.generation[role];
  settings.inference.response_format = $(`#${role}-response-format`).value;
  if (role === "analysis") settings.chunking = {
    discovery_mode: $("#analysis-discovery-mode").value,
    strategy: $("#analysis-chunk-strategy").value,
    ...Object.fromEntries(Object.entries({target_input_tokens:"target-input", context_hint_tokens:"hint-tokens", max_candidates:"max-candidates", max_fragments:"max-fragments"}).map(([key,field]) => [key,Number($(`#analysis-${field}`).value)])),
  };
  const remote = ["api","s1"].includes(settings.provider);
  if (!remote && role === "analysis") settings.url = saved.url;
  if (!remote && role === "categorization") settings.http = {...saved.http, timeout_ms:settings.http.timeout_ms};
  if (isChatApi(role)) { settings.api_manual=[...apiProfiles[role].manual]; settings.inference.local_generation=null; }
  return {
    settings,
    ...(remote && key ? { key } : {}),
    clear_key: remote && $(`#${role}-clear-key`).checked,
  };
}
async function loadLearningSettings() {
  const [analysis, categorization] = await Promise.all([
    panelRead("/api/v1/ui/analysis"),
    panelRead("/api/v1/ui/categorization"),
  ]);
  LearningUI.analysis = analysis;
  LearningUI.categorization = categorization;
  renderLearningForms();
}
for (const role of ["analysis", "categorization"]) {
  const profile=apiProfiles[role];
  profile.sequence=0;
  const note=h("p",{id:role+"-api-profile-note",class:"hint"},tr("Лимиты запроса можно пересчитать по каталогу API."));
  const recalc=h("button",{type:"button",class:"text-button",onclick:()=>{
    profile.manual.clear();LearningUI.dirty.add(role);void planApiProfile(role,true);
  }},tr("Пересчитать параметры API"));
  $("#"+role+"-api-fields").append(h("div",{class:"api-profile"},note,recalc));
  const requestProfile = debounce(() => {
    if (isChatApi(role)) { loadApiCatalog(role); planApiProfile(role); }
  }, 400);
  const picker = apiCatalogs[role], modelInput = $("#" + role + "-api-model");
  const catalogSelect = $("#" + role + "-api-catalog");
  $("#" + role + "-catalog-refresh").onclick = async () => {
    if (await loadApiCatalog(role, true)) {
      const current = apiProfiles[role];
      if (!current.identity && modelInput.value) await planApiProfile(role);
    }
  };
  $("#" + role + "-catalog-toggle").onclick = () => {
    const manual = !$("#" + role + "-catalog-field").hidden;
    picker.mode = manual ? "manual" : "list";
    renderApiPicker(role);
    (manual ? modelInput : catalogSelect).focus();
  };
  const selectApiModel = () => {
    if (modelInput.value === catalogSelect.value) return;
    modelInput.value = catalogSelect.value;
    modelInput.dispatchEvent(new Event("input", {bubbles:true}));
  };
  catalogSelect.addEventListener("input", selectApiModel);
  catalogSelect.addEventListener("change", selectApiModel);
  modelInput.addEventListener("input", () => {
    if (document.activeElement === modelInput) picker.mode = "manual";
  });
  const fields=new Set([...Object.values(inferenceFields),"timeout","max-candidates","target-input","hint-tokens","chunk-strategy"]);
  $("#"+role+"-form").addEventListener("input",event=>{
    if (!isChatApi(role)) return;
    const name=event.target.id.slice(role.length+1);
    if (fields.has(name)) {
      profile.manual.add(name);
      if (profile.profile) applyApiLimits(role,profile.profile);
      else displayApiLimits(role,"");
    }
    if (["url","key","clear-key"].includes(name)) {
      picker.identity = null; picker.promise = null; picker.result = null; picker.loading = false;
    }
    if (["url","api-model","key","clear-key"].includes(name)) {++profile.sequence;profile.identity=null;profile.profile=null;requestProfile();}
  });
  for(const event of ["input","change"]) $("#"+role+"-form").addEventListener(event,()=>{
    if($("#"+role+"-provider").value==="local")updateProfileNote(role);
  });
  $(`#${role}-local-model`).addEventListener("change", () => applyLocalPreset(role));
  $(`#${role}-provider`).addEventListener("change", () => {
    const drafts = LearningUI.providerDrafts[role];
    if (!drafts) return;
    const provider = $(`#${role}-provider`).value;
    const fieldIds = Object.values(inferenceFields).map(field => `${role}-${field}`);
    if (role === "categorization") fieldIds.push("categorization-url", "categorization-api-model",
      "categorization-protocol", "categorization-key");
    fieldIds.push(`${role}-timeout`);
    if (role === "analysis") fieldIds.push("analysis-target-input", "analysis-hint-tokens",
      "analysis-max-candidates", "analysis-max-fragments", "analysis-chunk-strategy");
    drafts[drafts.provider] = {values:Object.fromEntries(fieldIds.map(id => [id, $("#" + id).value])),
      generation:LearningUI.generation[role], clearKey:$("#"+role+"-clear-key").checked, manual:profile.manual, pickerMode:picker.mode};
    picker.mode = null; picker.result = null; picker.promise = null; picker.identity = null; picker.loading = false;
    profile.manual = new Set();
    drafts.provider = provider;
    const previous = drafts[provider];
    if (previous) {
      for (const [id, value] of Object.entries(previous.values)) $("#" + id).value = value;
      LearningUI.generation[role] = previous.generation;
      profile.manual = previous.manual;
      picker.mode = previous.pickerMode;
      if (role === "categorization") $("#categorization-clear-key").checked = previous.clearKey;
    } else if (provider === "local") {
      const select = modelSelect(role);
      const installed = [...select.options].filter(option => !option.hidden && WORKER.data?.models?.[option.value]?.downloaded);
      const sibling = modelSelect(role === "analysis" ? "categorization" : "analysis").value;
      if (installed.length) select.value = installed.find(option => option.value === sibling)?.value || installed[0].value;
      applyLocalPreset(role);
    } else {
      if (role === "categorization") {
        if (provider === "s1" || provider === "api") {
          const saved = LearningUI.categorization.settings.http;
          const reuse = saved.url && (saved.protocol === "openai" ? "api" : "s1") === provider;
          $("#categorization-url").value = reuse ? saved.url : "";
          $("#categorization-api-model").value = reuse ? saved.model || "" : "";
          $("#categorization-key").value = "";
          $("#categorization-clear-key").checked = false;
          $("#categorization-protocol").value = reuse && saved.protocol === "probabilities" ? "probabilities" : "systemone";
        }
      }
      writeInference(role, defaultInference);
      $(`#${role}-timeout`).value = role === "analysis" ? 180 : provider === "api" ? 120000 : 30000;
      if (role === "analysis") applySearchLimits(null);
    }
    updateProfileNote(role);
    if(isChatApi(role)) {profile.identity=null;requestProfile();}
  });
  $("#" + role + "-preset").addEventListener("click", () => {
    applyLocalPreset(role);
    $("#" + role + "-form").dispatchEvent(new Event("input"));
  });
  for (const event of ["input", "change"])
    $(`#${role}-form`).addEventListener(event, () => {
      LearningUI.dirty.add(role);
      $(`#${role}-result`).textContent = tr("Есть несохранённые изменения");
      learningFormVisibility();
    });
  $(`#${role}-form`).addEventListener("submit", (event) => {
    event.preventDefault();
    saveLearningForm(role);
  });
  $(`#${role}-test`).addEventListener("click", () =>
    saveLearningForm(role, true),
  );
}
async function saveModelSettings(path, body) {
  let change;
  for (;;) {
    try { return await api(path,{method:"PUT",body:{...body,queue_change:change}}); }
    catch (error) { if (error.messageKey !== "queue_choice_required") throw error; }
    const queue = await api("/api/v1/ui/model-queue");
    if (!queue.learning && !queue.review) { change = undefined; continue; }
    const dialog = document.createElement("dialog");
    dialog.className = "queue-change-dialog"; dialog.setAttribute("aria-labelledby","queue-change-title");
    const modelSettings = body.settings?.provider === "analysis" ? LearningUI.analysis?.settings : body.settings;
    const model = modelSettings?.provider === "local" ? modelSettings.model : modelSettings?.http?.model || modelSettings?.model || body.model;
    const url = ["api", "s1"].includes(modelSettings?.provider) ? modelSettings.url || modelSettings.http?.url : null;
    const destination = [model, url && URL.canParse(url) ? new URL(url).origin : null].filter(Boolean).join(" · ");
    const actions = h("form",{method:"dialog",class:"dialog-actions"},
      h("button",{value:"cancel",autofocus:true},tr("Отмена")),
      h("button",{value:"discard",class:"secondary"},tr("Остановить и очистить очередь")),
      body.settings?.provider !== "none" ? h("button",{value:"transfer",class:"primary"},tr("Перенести незавершённые")) : null);
    dialog.append(h("h2",{id:"queue-change-title"},tr("Что сделать с текущей очередью?")),
      h("p",{},tr("Фоновый анализ · {{0}}. Проверка находок · {{1}}.",[number(queue.learning),number(queue.review)])),
      h("p",{},tr("При переносе незавершённые запросы будут отправлены с новыми настройками. Уже полученные решения сохранятся.")),
      destination ? h("p",{class:"hint"},tr("Выбранная модель · {{0}}",[destination])) : document.createTextNode(""), actions);
    document.body.append(dialog);
    const choice = await new Promise(resolve=>{
      dialog.addEventListener("close",()=>resolve(dialog.returnValue),{once:true}); dialog.showModal();
    });
    dialog.remove();
    if (!["transfer","discard"].includes(choice)) return null;
    change={action:choice,revision:queue.revision};
  }
}
async function saveLearningForm(role, test = false) {
  const updatesCategorization = !test && role === "analysis" &&
    (isChatApi(role) || LearningUI.analysis?.settings.provider === "api");
  const affectedRoles = updatesCategorization ? [role, "categorization"] : [role];
  if (!LearningUI[role] || affectedRoles.some(name => LearningUI.busy.has(name))) return;
  for (const name of affectedRoles) LearningUI.busy.add(name);
  learningFormVisibility();
  if (isChatApi(role)) await planApiProfile(role);
  const body = readLearningForm(role),
    output = $(`#${role}-result`),
    previous = LearningUI[role].settings;
  if (!test && role === "analysis" && body.settings.post_review) {
    const key = $("#analysis-post-key").value.trim();
    if ($("#analysis-post-clear").checked) body.post_review_key = "";
    else if (key) body.post_review_key = key;
  }
  output.classList.remove("err");
  output.textContent = tr(test ? "Проверяем…" : "Применяем…");
  const local = body.settings.provider === "local";
  const limitMs = role === "analysis" ? body.settings.timeout_seconds * 1000 : body.settings.http.timeout_ms;
  const started = Date.now();
  const progress = () => {
    output.textContent = tr("Проверяем запуск модели… {{0}} с из {{1}} с", [Math.floor((Date.now() - started) / 1000), Math.ceil(limitMs / 1000)]);
  };
  let timer;
  if (test && local) {
    progress();
    timer = setInterval(progress, 1000);
  }
  let saved = false;
  try {
    const path = "/api/v1/ui/"+role;
    const result = test ? await api(path+"/test",{method:"POST",timeoutMs:Math.max(45000,limitMs+15000),body})
      : await saveModelSettings(path,body);
    if (!result) { output.textContent=tr("Есть несохранённые изменения"); return; }
    if (!test) {
      LearningUI[role] = result;
      saved = true;
      if (updatesCategorization)
        LearningUI.categorization = await api("/api/v1/ui/categorization");
      LearningUI.dirty.delete(role);
      renderLearningForms();
      if (role === "analysis" && (previous.enabled !== result.settings.enabled || (result.settings.enabled && !WORKER.data?.enabled)))
        await workerAction(result.settings.enabled ? "/start" : "/stop", {});
      await loadWorkerSummary();
    }
    clearInterval(timer);
    const inherited = updatesCategorization && LearningUI.categorization?.uses_analysis_api;
    output.textContent = test ? tr(local ? "Модель загружена. Токенизатор ответил." : "Подключение проверено")
      : tr(inherited ? "Настройки сохранены для обнаружения и категоризации." : "Настройки сохранены.");
    await loadLearningHistory();
  } catch (e) {
    output.textContent = saved ? tr("Настройки сохранены, но служба не выполнила действие: {{0}}", [learningError(e.message)]) : (e.name === "TimeoutError" || e.message === "model_timeout") ? tr("Проверка не уложилась в заданное время. Проверьте очередь и тайм-аут модели.") : learningError(e.message);
    output.classList.add("err");
  } finally {
    clearInterval(timer);
    for (const name of affectedRoles) LearningUI.busy.delete(name);
    learningFormVisibility();
  }
}

function learningWaitingReason() {
  const settings = LearningUI.analysis?.settings, worker = WORKER.data || {};
  if (!settings?.enabled || settings.provider === "none") return null;
  if (!worker.online) return tr("Служба анализа недоступна. Наличие файлов пока не проверено.");
  if (!worker.enabled) return tr("Анализ ожидает запуска обработки.");
  for (const [role, config] of [["analysis", settings], ["categorization", LearningUI.categorization?.settings]]) {
    if (config?.provider !== "local") continue;
    const issue = localModelIssue(config.model);
    if (issue) return tr(role === "analysis" ? "Анализ ожидает подготовки модели обнаружения: {{0}}. {{1}}"
      : "Анализ ожидает подготовки модели категоризации: {{0}}. {{1}}", [modelName(config.model), tr(issue)]);
  }
  return null;
}

function jobDuration(ms) {
  if (ms == null) return "—";
  const [unit, divisor] = ms < 1000 ? ["millisecond", 1]
    : ms < 60000 ? ["second", 1000] : ["minute", 60000];
  return new Intl.NumberFormat(I18N.language, {
    style: "unit", unit, unitDisplay: "short", maximumFractionDigits: 1,
  }).format(ms / divisor);
}

function renderQueueActivity(summary) {
  const activity = summary.activity;
  $("#queue-waiting").textContent = number(summary.queued);
  $("#queue-running").textContent = number(summary.running);
  $("#queue-pending").textContent = number(summary.pending);
  $("#queue-completed").textContent = activity ? number(activity.completed_24h) : "—";
  $("#queue-speed").textContent = activity ? number(activity.hourly[23]) : "—";
  $("#queue-average").textContent = jobDuration(activity?.average_processing_ms);
  const since = summary.activity_since_ms;
  $("#queue-since").textContent = since && Date.now() - since < 86400000
    ? tr("Учёт с {{0}}", [time(since, { day: "2-digit", month: "2-digit", hour: "2-digit", minute: "2-digit" })]) : "";
  const chart = $("#queue-chart");
  const hourly = activity?.hourly || [];
  const peak = Math.max(1, ...hourly);
  chart.replaceChildren(...hourly.map((count, i) => h("span", {
    class: count ? "queue-bar filled" : "queue-bar",
    style: `--height:${100 * count / peak}%`,
    title: tr("{{0}}–{{1}} ч назад · заданий {{2}}", [24 - i, 23 - i, number(count)]),
  })));
}

function renderLearningWidget() {
  const history = LearningUI.history,
    settings = LearningUI.analysis?.settings,
    worker = WORKER.data || {};
  if (!history || !settings) return;
  const summary = history.summary,
    totals = summary.totals;
  const state =
    !settings.enabled || settings.provider === "none"
      ? tr("Анализ приостановлен")
      : learningWaitingReason() || (
        summary.running ? tr("Идёт анализ") : summary.queued ? tr("Ожидает обработки")
          : tr(settings.background ? "Ожидает новых данных" : "Автоматический сбор сообщений выключен. Можно отправлять документы вручную."));
  for (const el of [$("#learning-state"), $("#llm-stage-note")])
    if (el.textContent !== state) el.textContent = state;
  const toggle = $("#learning-toggle");
  toggle.textContent = tr(
    settings.enabled ? "Приостановить анализ" : "Возобновить анализ",
  );
  toggle.disabled =
    LearningUI.busy.has("toggle") || !LearningUI.analysis?.editable;
  renderQueueActivity(summary);
  $("#learning-totals").replaceChildren(
    ...[
      ["Обработано", totals.processed],
      ["Извлечено", totals.extracted],
      ["Применено правил", totals.applied],
      ["Ошибок обработки", totals.failed],
      ["Пропущено знакомых", totals.skipped_known],
      ["Вытеснено", totals.evicted],
    ].map(([label, value]) =>
      h(
        "div",
        { class: "learning-metric" },
        h("span", {}, tr(label)),
        h("strong", {}, number(value || 0)),
      ),
    ),
  );
  $("#learning-storage").textContent =
    tr("Очередь на диске: {{0}} из {{1}}", [
      bytesMiB(summary.queue_bytes),
      bytesMiB(summary.queue_limit_bytes),
    ]) +
    " · " +
    tr("Истёк срок: {{0}} · Не помещено: {{1}}", [
      number(totals.expired || 0),
      number(totals.skipped || 0),
    ]);
  $("#learning-memory").textContent =
    tr("ОЗУ воркера: {{0}} · модели: {{1}}", [
      bytesMiB(worker.resources?.worker_rss_bytes),
      bytesMiB(worker.resources?.model_rss_bytes),
    ]) +
    " · " +
    tr("Параллельность: {{0}}", [settings.parallelism]);
}
$("#learning-toggle").addEventListener("click", async () => {
  const settings = LearningUI.analysis?.settings;
  if (!settings || LearningUI.busy.has("toggle")) return;
  if (settings.provider === "none") {
    showTab("analysis");
    $("#analysis-provider").focus();
    toast(tr("Выберите и сохраните источник модели"));
    return;
  }
  LearningUI.busy.add("toggle");
  renderLearningWidget();
  try {
    LearningUI.analysis = await api("/api/v1/ui/analysis", {
      method: "PUT",
      body: { settings: { ...settings, enabled: !settings.enabled } },
    });
    if (!LearningUI.dirty.has("analysis")) renderLearningForms();
    await workerAction(
      LearningUI.analysis.settings.enabled ? "/start" : "/stop",
      {},
    );
    await loadLearningHistory();
  } catch (e) {
    fail(e);
  } finally {
    LearningUI.busy.delete("toggle");
    renderLearningWidget();
  }
});
async function learningAction(id, action, body = {}) {
  if (LearningUI.busy.has("action")) return;
  LearningUI.busy.add("action");
  try {
    await api(`/api/v1/ui/learning/${encodeURIComponent(id)}/${action}`, {
      method: "POST",
      body,
    });
    await loadLearningHistory(true);
    await loadInfo();
  } catch (e) {
    fail(e);
  } finally {
    LearningUI.busy.delete("action");
  }
}
async function loadLearningHistory(force = false) {
  LearningUI.history = await panelRead("/api/v1/ui/learning?summary_only=true");
  $("#queue-updated").textContent = tr("Обновлено {{0}}", [new Date().toLocaleTimeString(I18N.language)]);
  renderLearningWidget();
}
$("#queue-open-pending").addEventListener("click", () => showReview([], "pending", "learning"));
$("#learning-open-history").addEventListener("click", () => showReview([], "history", "learning"));
async function loadCategorization() {
  await Promise.all([
    loadLearningSettings(),
    loadWorkerSummary(),
    loadLearningHistory(),
  ]);
}
Object.assign(TABS, {
  categorization: loadCategorization,
  review: async () => {
    await Promise.all([loadJournal(), loadLearningHistory()]);
  },
});
setInterval(() => {
  if (
    !document.hidden &&
    ["#analysis", "#categorization", "#worker"].includes(
      location.hash,
    )
  )
    loadLearningHistory().catch(error => {
      if (error.name === "AbortError") return;
      $("#queue-updated").textContent = tr("Не удалось обновить статистику");
    });
}, 2500);
