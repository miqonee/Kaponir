"use strict";
// Rule text stays in authenticated form controls, never browser storage.
const stopPhraseEditor = (() => {
  const path = "/api/v1/ui/stop-phrases";
  const list = $("#stop-phrases-list"), add = $("#stop-phrases-add"), save = $("#stop-phrases-save");
  const status = $("#stop-phrases-status"), form = $("#stop-phrases-form");
  let revision = null, dirty = false, saving = false, generation = 0;
  const ruleRows = () => [...list.querySelectorAll("fieldset")];

  function controls() {
    const rows = ruleRows();
    const locked = revision === null || !info.editable || saving;
    add.disabled = locked || rows.length >= 128;
    save.disabled = locked || !dirty;
    for (const row of rows) row.disabled = locked;
    if (!list.firstChild) list.append(h("p",{class:"hint"},tr("Нет стоп-фраз. Запросы проходят обычную защиту.")));
  }
  function changed() { dirty = true; generation++; status.textContent = ""; controls(); }
  function select(name, opts, value) {
    return h("select",{name},...opts.map(([id,key])=>h("option",{value:id,selected:value===id},tr(key))));
  }
  function row(r) {
    list.querySelector(":scope > p")?.remove();
    function label(key, field) {
      field.id = "stop-" + r.id + "-" + field.name;
      return h("label", {class:"field", for:field.id}, h("span", {}, tr(key)), field);
    }
    const name = h("input",{name:"name",value:r.name,required:true,maxlength:80});
    const phrase = h("textarea",{name:"phrase",rows:2,required:true,autocomplete:"off",
      autocorrect:"off",autocapitalize:"none",spellcheck:"false"});
    phrase.value = r.phrase;
    phrase.addEventListener("input", () => phrase.setCustomValidity(""));
    const action = select("action",[["deny","Блокировать запрос"],["log","Только записать"]],r.action);
    const scope = select("field",[["all","Все поддерживаемые поля"],["message","Сообщения диалога"],
      ["system","Системные инструкции"],["tool","Аргументы и результаты инструментов"]],r.field);
    const hint = h("p",{class:"hint"});
    function explain() {
      hint.textContent = tr(action.value === "deny"
        ? "Запрос не попадёт к модели. Клиент получит ошибку HTTP 403."
        : "Запрос пройдёт обычную защиту. В событии сохранится ID правила.");
    }
    action.addEventListener("change", explain);
    explain();
    const el = h("fieldset",{class:"form-group",dataset:{id:r.id}},h("legend",{},tr("Стоп-фразы")),
      label("Название правила",name),label("Текст фразы",phrase),label("Область проверки",scope),
      label("Действие",action),hint,
      h("div",{class:"form-actions"},h("small",{class:"hint"},tr("ID правила")+": "+r.id),
        h("button",{type:"button",class:"danger small",onclick:()=>{el.remove();changed();}},tr("Удалить"))));
    list.append(el);
    return name;
  }
  add.addEventListener("click",()=>{
    const id=Array.from(crypto.getRandomValues(new Uint8Array(16)),b=>b.toString(16).padStart(2,"0")).join("");
    const name=row({id,name:"",phrase:"",action:"deny",field:"all"});
    changed();
    name.focus();
  });
  list.addEventListener("input",changed);
  form.addEventListener("submit",async event=>{
    event.preventDefault();
    if (save.disabled) return;
    for (const field of list.querySelectorAll("textarea[name=phrase]")) {
      if (!field.value.trim() || [...field.value].length > 256) {
        field.setCustomValidity(tr("Invalid stop phrase"));
        field.reportValidity();
        return;
      }
    }
    const rules = ruleRows().map(el => ({id:el.dataset.id,...Object.fromEntries(
      [...el.querySelectorAll("[name]")].map(field=>[field.name,field.value]))}));
    saving=true; generation++; controls();
    try {
      const result=await api(path,{method:"PUT",body:{revision,rules}});
      revision=result.revision; dirty=false; status.textContent=tr("Настройки сохранены");
    } catch (error) { status.textContent=error.message; }
    finally { saving=false; controls(); }
  });
  return async () => {
    if (dirty || saving) return;
    const current=++generation;
    const config=await panelRead(path);
    if (current!==generation || dirty || saving) return;
    revision=config.revision; list.replaceChildren(); config.rules.forEach(row); controls();
  };
})();
function loadStopPhrases(){return stopPhraseEditor();}
