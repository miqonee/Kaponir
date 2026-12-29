const systemPromptPath = "/api/v1/ui/system-prompt";
const systemPromptInput = $("#system-prompt");
const systemPromptSave = $("#system-prompt-save");
const systemPromptExample = $("#system-prompt-example");
const systemPromptStatus = $("#system-prompt-status");
let savedSystemPrompt;

async function loadSystemPrompt() {
  const saved = savedSystemPrompt;
  const { prompt } = await panelRead(systemPromptPath);
  if (saved !== savedSystemPrompt || (saved !== undefined && systemPromptInput.value !== saved)) return;
  systemPromptInput.value = prompt;
  savedSystemPrompt = systemPromptInput.value;
  if (saved === undefined) {
    systemPromptInput.disabled = systemPromptSave.disabled = systemPromptExample.disabled = false;
  }
}

systemPromptExample.addEventListener("click", () => {
  const prefix = info.prefix || "ANON";
  const example = [
    `For \`${prefix}_AMOUNT_*\` calculations, run Python immediately via \`bash\` or \`shell\`.`,
    "Pass tokens unchanged as separate quoted arguments. Kaponir restores values before execution.",
    "Avoid environment variables and `$((…))`. Use `Decimal` and print only the result.",
  ].join(" ");
  const current = systemPromptInput.value.trimEnd();
  if (!current.includes(example)) systemPromptInput.value = current ? current + "\n\n" + example : example;
  systemPromptStatus.textContent = "";
  systemPromptInput.focus();
});

$("#system-prompt-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  if (systemPromptSave.disabled) return;
  const draft = systemPromptInput.value;
  const prompt = draft.trim() ? draft : "";
  systemPromptSave.disabled = true;
  systemPromptStatus.textContent = "";
  try {
    await api(systemPromptPath, { method: "PUT", body: { prompt } });
    if (systemPromptInput.value === draft) systemPromptInput.value = prompt;
    savedSystemPrompt = prompt;
    systemPromptStatus.textContent = tr("Настройки сохранены");
  } catch (error) {
    systemPromptStatus.textContent = error.message;
  } finally {
    systemPromptSave.disabled = false;
  }
});

Object.assign(TABS, {
  overview: loadDashboard,
  events: loadDashboard,
  connect: renderConnection,
  settings: () => {},
  proxy: renderSettings,
  setup: SetupWizard.openWizard,
  analysis: loadAnalysis,
  rules: () => RuleAudit.showRulesView(RuleAudit.view),
});
for (const input of $("#language-switch").querySelectorAll("input"))
  input.checked = input.value === I18N.language;
$("#language-switch").addEventListener("change", async (e) => {
  await window.uiReady;
  if (!e.target.checked) return;
  I18N.setLanguage(e.target.value);
  relocalizeConstants();
  localizeReviewKinds();
  I18N.apply();
  CommunityUpdates.render();
  refreshFilePickers();
  renderAdhoc();
  renderMask();
  Discovery.renderDiscover();
  RuleCatalog.syncRuleForm();
  if (LearningUI.analysis) renderLearningForms();
  renderLearningWidget();
  if (typeof renderReview === "function") renderReview(true);
  if (WORKER.data) renderWorker();
  await loadInfo().catch(fail);
  showTab(location.hash.slice(1) || "overview", false);
});
// The same versioned JSON is accepted by `kaponir config import`.
function exportedStopPhraseNotice(count) {
  return Number.isSafeInteger(count) && count > 0
    ? " · " + tr("Стоп-фразы не перенесены: {{0}}", [count])
    : "";
}
$("#config-export").addEventListener("click", async () => {
  const button = $("#config-export");
  button.disabled = true;
  try {
    const { data: bundle, headers } = await api("/api/v1/ui/config/export", {
      method: "POST", withHeaders: true,
      body: { include_secrets: $("#config-secrets").checked },
    });
    const omitted = Number(headers.get("x-kaponir-stop-phrases-omitted") ?? bundle.stop_phrase_rules_omitted);
    const text = JSON.stringify(bundle, null, 2);
    $("#config-json").value = text;
    RuleCatalog.downloadJson(text, "kaponir-settings.json");
    $("#config-status").textContent = tr("Настройки экспортированы") + exportedStopPhraseNotice(omitted);
  } catch (e) {
    $("#config-status").textContent = e.message;
    fail(e);
  } finally {
    button.disabled = false;
  }
});
function previewSettingsImport() {
  const status=$("#config-status");
  try {
    const bundle=JSON.parse($("#config-json").value);
    if(bundle.format!=="kaponir-settings" || !bundle.config || !bundle.rules || !bundle.providers){status.textContent="";return;}
    const collections=Object.entries(bundle.rules).map(([scope,rules])=>scopeLabel(scope)+" · "+(rules.rule||[]).length);
    const connections=bundle.providers.connections || [];
    status.textContent=tr("Импорт заменит настройки установки, правила и подключения")+" · "+collections.join(" / ")+" · "+tr("Подключения · {{0}}",[connections.length]) + exportedStopPhraseNotice(bundle.stop_phrase_rules_omitted);
  }catch{status.textContent="";}
}
$("#config-json").addEventListener("input",previewSettingsImport);
$("#config-file").addEventListener("change", async (e) => {
  const file = e.target.files[0];
  if (!file) return;
  try {
    if (file.size > 1024 * 1024)
      throw new Error(tr("Файл настроек больше 1 МБ"));
    $("#config-json").value = await file.text();
    previewSettingsImport();
  } catch (e) {
    fail(e);
  }
});
$("#config-import").addEventListener("click", async () => {
  const button = $("#config-import");
  button.disabled = true;
  $("#config-status").textContent = "";
  try {
    let bundle;
    try {
      bundle = JSON.parse($("#config-json").value);
    } catch {
      throw new Error(tr("Некорректный JSON настроек"));
    }
    await api("/api/v1/ui/config/import", { method: "POST", body: bundle });
    window.dispatchEvent(new Event("kaponir-settings-imported"));
    await loadInfo();
    await renderSettings();
    $("#config-json").value = "";
    $("#config-file").value = "";
    refreshFilePickers();
    $("#config-status").textContent = tr(
      "Настройки применены. Перезапустите сервер для обновления всех параметров, включая адрес и доступ.",
    ) + " " + tr("Стоп-фразы не входят в файл настроек. Импорт не изменяет локальные стоп-фразы.") + exportedStopPhraseNotice(bundle.stop_phrase_rules_omitted);
  } catch (e) {
    $("#config-status").textContent = e.message;
    fail(e);
  } finally {
    button.disabled = false;
  }
});
