"use strict";

let refreshOpenSession;
function sessionTime(stamp) {
  return time(stamp, {day: "numeric", month: "short", hour: "2-digit", minute: "2-digit"});
}

function sessionMaskRanges(original, transmitted, items) {
  const tokens=new Map();
  for (const item of items || []) {
    if (!item.token || !(item.original || item.restored_utf16 > 0) || item.original===item.token) continue;
    const group=tokens.get(item.token[0]) || [];
    if (!group.some(i=>i.token===item.token && i.original===item.original && i.restored_utf16===item.restored_utf16)) group.push(item);
    tokens.set(item.token[0],group);
  }
  for (const group of tokens.values()) group.sort((a,b)=>b.token.length-a.token.length);
  const spans=[];
  let o=0,t=0;
  while (o<original.length && t<transmitted.length) {
    const match=tokens.get(transmitted[t])?.find(item=>{
      if (!transmitted.startsWith(item.token,t) || original.startsWith(item.token,o)) return false;
      return item.original ? original.startsWith(item.original,o) : o+item.restored_utf16<=original.length;
    });
    if (match) {
      const length=match.original?.length ?? match.restored_utf16;
      spans.push({start:o,end:o+length,otherStart:t,otherEnd:t+match.token.length,masked:true});
      o+=length; t+=match.token.length;
    } else if(original[o]===transmitted[t]) {o++;t++;}
    else break;
  }
  return spans;
}
function sessionReplyRanges(saved, usage) {
  return sessionMaskRanges(saved.restored_response || "", saved.raw_response || "",
    [...(usage.restore_marks || []), ...(usage.masked_items || [])]);
}
function sessionRequestRanges(saved, items) {
  const text = saved.original_request || "", wire = saved.masked_request || "";
  const ranges = sessionMaskRanges(text, wire, items);
  if (saved.user_span && saved.masked_user_span) {
    // A gateway-added system hint can shift everything after the system prompt.
    const start = byteMap(text)(saved.user_span[0]), other = byteMap(wire)(saved.masked_user_span[0]);
    const tail = sessionMaskRanges(text.slice(start), wire.slice(other), items);
    return [...ranges.filter(r => r.start < start), ...tail.map(r => ({...r,
      start:r.start+start, end:r.end+start, otherStart:r.otherStart+other, otherEnd:r.otherEnd+other}))];
  }
  return ranges;
}
function sessionReviewRanges(text, refs) {
  const spans = [];
  // The detector replaces each line break with one space in its saved context window.
  const flat = text.replace(/[\r\n]/g," ");
  for (const [refIndex, ref] of (refs || []).entries()) {
    if (!ref.value) continue;
    const value = ref.value, context = ref.context || "", range = ref.context_span;
    let left = "", right = "";
    if (Array.isArray(range) && range.length === 2) {
      const map = byteMap(context), start = map(range[0]), end = map(range[1]);
      if (context.slice(start,end) !== value.replace(/[\r\n]/g," ")) continue;
      // Neighboring secrets have already been replaced by type labels in the journal.
      left = context.slice(0,start).split(/\[[A-Z0-9_]+\]/).at(-1);
      right = context.slice(end).split(/\[[A-Z0-9_]+\]/)[0];
    }
    let match, pos = 0;
    while ((pos = text.indexOf(value,pos)) >= 0) {
      if (flat.endsWith(left,pos) && flat.startsWith(right,pos+value.length)) {
        if (match !== undefined) { match = undefined; break; }
        match = pos;
      }
      pos += value.length;
    }
    if (match !== undefined) spans.push({start:match,end:match+value.length,review:true,refIndex});
  }
  return spans;
}
function markedDialogue(text, ranges, base=0, openReview=null) {
  const end=base+text.length, inside=ranges.filter(r=>r.start>=base && r.end<=end);
  const edges=[...new Set([base,end,...inside.flatMap(r=>[r.start,r.end])])].sort((a,b)=>a-b);
  const result=document.createDocumentFragment();
  for(let i=1;i<edges.length;i++) {
    const start=edges[i-1], stop=edges[i], value=text.slice(start-base,stop-base);
    const covers=inside.filter(r=>r.start<=start && r.end>=stop);
    if(!covers.length) {result.append(value);continue;}
    const masked=covers.some(r=>r.masked),review=covers.some(r=>r.review);
    const label=tr(masked && review ? "Скрыто · спорное решение" : review ? "Спорное решение" : (covers[0].label || "Скрыто при передаче"));
    const ref=covers.find(r=>r.review);
    const attrs={class:"dialogue-mark"+(masked?" masked":"")+(review?" uncertain":""),title:label,"aria-description":label};
    const target=ref && openReview ? h("button",{type:"button",class:"inline-decision","data-ref-index":ref.refIndex,"data-session-focus":"mark-"+ref.refIndex+"-"+start,
      "aria-label":tr("Открыть решение по значению {{0}}",[value]),onclick:()=>openReview(ref.refIndex)},value) : value;
    result.append(h("mark",attrs,target));
  }
  return result;
}
function sessionMessage(label, text, ranges, base=0, reply=false, openReview=null) {
  return h("section", {class: reply ? "session-message reply" : "session-message"}, h("h3", {}, tr(label)),
    h("div", {class: "message-content"}, text ? markedDialogue(text,ranges,base,openReview) : tr("Текст не сохранён.")));
}
function dialogueLegend(ranges) {
  if (!ranges.length) return null;
  return h("div",{class:"dialogue-legend"},
    ranges.some(r=>r.masked) ? h("span",{class:"dialogue-key masked"},tr("Скрыто при передаче")) : null,
    ranges.some(r=>r.review) ? h("span",{class:"dialogue-key uncertain"},tr("Спорное решение")) : null);
}
function sessionMessageMasks(text, wire, ranges) {
  const masks = ranges.filter(r => r.masked);
  if (!masks.length) return null;
  return h("details", {class:"session-masks", "data-activity":"question-masks"},
    h("summary", {}, tr("Что было скрыто · {{0}}", [number(masks.length)])),
    h("ol", {}, masks.map(r => h("li", {}, h("dl", {},
      h("dt", {}, tr("Исходный фрагмент")), h("dd", {}, h("code", {}, text.slice(r.start,r.end))),
      h("dt", {}, tr("Отправлено поставщику")), h("dd", {}, h("code", {}, wire.slice(r.otherStart,r.otherEnd))))))));
}
function backgroundOutputLabel(code) {
  return Number.isInteger(code) ? tr("Фоновый вывод · shell · код {{0}}", [code]) : tr("Фоновый вывод") + " · shell";
}

function sessionQuestionMessage(event, message, ranges, base, openReview) {
  const presentation=event.question_background;
  if (!presentation?.blocks?.length) return sessionMessage("Сообщение клиента",message,ranges,base,false,openReview);
  const map=byteMap(message), encoder=new TextEncoder();
  let offset=0;
  const fragments=[];
  for (const block of presentation.blocks) {
    const [startByte,endByte]=block.span;
    const start=map(startByte), end=map(endByte);
    if (!(start>=offset && end>start) ||
        encoder.encode(message.slice(0,start)).length!==startByte ||
        encoder.encode(message.slice(0,end)).length!==endByte ||
        ranges.some(r=>[start+base,end+base].some(i=>r.start<i && i<r.end))) {
      // Never discard marks or content if a saved boundary can't be displayed.
      return sessionMessage(presentation.standalone ? "Фоновый вывод" : "Сообщение клиента",
        message,ranges,base,false,openReview);
    }
    if (start>offset) fragments.push(markedDialogue(message.slice(offset,start),ranges,base+offset,openReview));
    fragments.push(h("details",{class:"session-background","data-activity":"background-"+start},
      h("summary",{},backgroundOutputLabel(block.exit_code)),
      h("div",{class:"message-content"},markedDialogue(message.slice(start,end),ranges,base+start,openReview))));
    offset=end;
  }
  if (offset<message.length) fragments.push(markedDialogue(message.slice(offset),ranges,base+offset,openReview));
  return h("section",{class:"session-message"},
    presentation.standalone ? null : h("h3",{},tr("Сообщение клиента")),
    h("div",{class:"message-content"},fragments));
}

function sessionQuestion(event, openReview=null) {
  const question=event.inspector || {}, questionUsage=event.usage || {};
  const excerpt=question.turn_excerpt;
  const text=excerpt?.original ?? question.original_request ?? "";
  const wire=excerpt?.masked ?? question.masked_request ?? "";
  const reviews=sessionReviewRanges(text,questionUsage.review_items);
  let history;
  const map=byteMap(text);
  const offset=Number.isInteger(question.last_user_offset) ? map(question.last_user_offset) : null;
  const header="[user]\n";
  const span=excerpt ? [0,text.length] : question.user_span?.map(map) || (offset!=null && text.startsWith(header,offset) &&
    (!event.turn || event.turn.step==="user") ? [offset+header.length,text.length] : null);
  let visibleRanges=[], request, replacements;
  if (span) {
    const [start,end]=span, before=start-header.length;
    const message=text.slice(start,end);
    const wireMap=byteMap(wire);
    const wireOffset=Number.isInteger(question.masked_last_user_offset) ? wireMap(question.masked_last_user_offset) : null;
    const wireSpan=excerpt ? [0,wire.length] : question.masked_user_span?.map(wireMap) ||
      (wireOffset!=null && wire.startsWith(header,wireOffset) && (!event.turn || event.turn.step==="user")
        ? [wireOffset+header.length,wire.length] : null);
    // The two histories can differ (e.g. a system instruction or reformatted tool arguments).
    // Compare the saved bodies independently so a difference in history cannot hide a mask here.
    const transmitted=wireSpan ? wire.slice(...wireSpan) : wire;
    const masks=wireSpan ? sessionMaskRanges(message,transmitted,questionUsage.masked_items) :
      sessionRequestRanges(question,questionUsage.masked_items).filter(r=>r.start>=start && r.end<=end)
        .map(r=>({...r,start:r.start-start,end:r.end-start}));
    visibleRanges=[...reviews.filter(r=>r.start>=start && r.end<=end),
      ...masks.map(r=>({...r,start:r.start+start,end:r.end+start}))];
    request=sessionQuestionMessage(event,message,visibleRanges,start,openReview);
    replacements=sessionMessageMasks(message,transmitted,masks);
    if (!excerpt && (before>0 || end<text.length)) {
      const other=[...sessionRequestRanges(question,questionUsage.masked_items),...reviews]
        .filter(r=>r.end<=before || r.start>=end);
      const count=new Set(other.map(r=>r.start+"-"+r.end)).size;
      history=h("details",{class:"session-history"},
        h("summary",{},tr(end===text.length ? "Предыдущие сообщения в запросе" : "Контекст этого запроса"),
          count ? " · "+tr("Отмечено вхождений · {{0}}",[number(count)]) : ""),dialogueLegend(other),
        h("div",{class:"message-content"},
          markedDialogue(text.slice(0,Math.max(0,before)),other,0,openReview),
          markedDialogue(text.slice(end),other,end,openReview)));
    }
  } else {
    const masks=event.turn ? [] : sessionRequestRanges(question,questionUsage.masked_items);
    visibleRanges=event.turn ? [] : [...masks,...reviews];
    replacements=sessionMessageMasks(text,wire,masks);
    request=event.turn ? sessionMessage("Сообщение клиента","",[]) :
      sessionMessage("Исходный запрос клиента",text,visibleRanges,0,false,openReview);
  }
  const attachments = ocrAttachmentCards(question.images,event, attachment =>
    attachment.role === "user" && attachment.latest);
  if (attachments) request.append(attachments);
  const legend=dialogueLegend(visibleRanges);
  return [request,legend,replacements,history].filter(Boolean);
}

function conversationTurns(rows) {
  const groups=[], byAnchor=new Map();
  for (const row of rows) {
    if (row.request_kind === "session_title") continue;
    const anchor=row.turn?.id;
    let group=anchor && byAnchor.get(anchor);
    if (!group) {
      group={key:anchor ? "turn-"+anchor : "request-"+row.id, ordinal:anchor ? byAnchor.size+1 : null, linked:!!anchor, rows:[]};
      groups.push(group);
      if (anchor) byAnchor.set(anchor,group);
    }
    group.rows.push(row);
  }
  return groups;
}

function visibleReplyParts(reply) {
  return (reply?.parts || []).filter(part=>part.kind==="call" || part.text);
}

// A result arrives on the next API request. Histories can replay it many times.
// Preserve receive order, including overlapping calls with different completion times.
function conversationActivity(rows, details) {
  const events=[];
  for (const row of rows.filter(r=>r.request_kind!=="count_tokens")) {
    const step=details.get(row.id), start=row.started_at_ms || row.time_ms;
    const append=(at,kind,part,key)=>events.push({at,kind,part,key,row});
    for (const [index,tool] of (step?.tools || []).entries()) append(start,"result",tool,"result-"+row.id+"-"+index);
    const reply=step?.reply, end=row.outcome==="in_progress" ? Infinity : row.time_ms;
    const parts=visibleReplyParts(reply);
    for (const [index,part] of parts.entries()) append(end,part.kind,part,"reply-"+row.id+"-"+index);
    // The retention limit applies to the whole reply. A separate event would
    // split the tool call from its result on the next request.
    if (parts.length && reply.truncated) events.at(-1).truncated=true;
    const clippedToolStep=step?.tools?.length && reply?.truncated;
    if (row.outcome!=="ok" || (!parts.length && !clippedToolStep)) {
      append(end,"status",null,"status-"+row.id);
    }
  }
  events.sort((a,b)=>a.at-b.at || a.row.id-b.row.id);
  const activity=[], results=new Set(), calls=new Map();
  for (const item of events) {
    if (item.kind==="call") {
      if (item.part.id) calls.set(item.part.id,item);
    } else if (item.kind==="result") {
      const images=details.get(item.row.id)?.images?.attachments
        .filter(attachment=>attachment.tool_id===item.part.id).map(attachment=>attachment.id);
      const resultKey=JSON.stringify([item.part.id,item.part.result,item.part.failed,images]);
      if (results.has(resultKey)) continue;
      results.add(resultKey);
      // Parallel calls can return in any order within a group of tools.
      const tool=calls.get(item.part.id) || item;
      tool.result=item.part;
      tool.resultRow=item.row;
      if (tool!==item) {
        calls.delete(item.part.id);
        continue;
      }
    } else calls.clear();
    activity.push(item);
  }
  return activity;
}

function conversationTool(item, details) {
  const {kind,part,row,key,result,resultRow}=item;
  const name=part.name || result?.name;
  const attachments=result && ocrAttachmentCards(details.get(resultRow.id)?.images,resultRow,
    attachment=>attachment.tool_id===result.id);
  function section(label,text,source,tab,partial=false) {
    const title=tr(label);
    return h("div",{class:"tool-section"},
      h("button",{type:"button",class:"text-button tool-source","data-session-focus":key+"-"+tab,
        "aria-label":[title,name,tr("Запрос {{0}}",[source.id])].filter(Boolean).join(" · "),
        onclick:()=>openInspector(source.id,tab)},title,icon("arrow")),
      partial ? h("small",{class:"reply-limit"},tr("Ответ сохранён частично")) : null,
      text ? h("pre",{},text) : null);
  }
  return h("details",{class:"conversation-tool","data-activity":key},
    h("summary",{},icon("chevron"),
      name ? h("code",{},name) : tr(result ? "Результат инструмента" : "Вызов инструмента"),
      result?.failed ? h("small",{},tr("Ошибка инструмента")) : null),
    kind==="call" ? section(part.text ? "Аргументы" : "Вызов инструмента",part.text,row,"response",item.truncated) : null,
    result ? section("Результат",result.result || tr("Текст не сохранён."),resultRow,"request") : null,
    attachments);
}

function activityTimeline(rows, details) {
  if (rows.every(r=>r.request_kind==="count_tokens")) return h("p",{class:"hint"},tr("Модель получила только запрос на подсчёт токенов."));
  const timeline=h("ol",{class:"conversation-timeline","aria-label":tr("Ход переписки"),role:"list"});
  let tools=[];
  function appendTools() {
    if (!tools.length) return;
    const results=tools.filter(item=>item.result);
    const failed=results.filter(item=>item.result.failed).length;
    const count=number(tools.length);
    const label=!results.length ? tr("Вызовы инструментов · {{0}}",[count]) :
      results.length===tools.length ? tr("Результаты инструментов · {{0}}",[count]) :
      tr("Результаты инструментов · {{0}} из {{1}}",[number(results.length),count]);
    const list=h("ol", {class:"conversation-tool-list", role:"list"}, tools.map(item=>h("li", {}, conversationTool(item,details))));
    timeline.append(h("li", {"data-kind":"tools"},
      h("details", {class:"conversation-tool-group", "data-activity":"tools-"+tools[0].key},
        h("summary", {}, icon("chevron"),h("span",{},label),
          failed ? h("small",{},tr("Ошибок · {{0}}",[number(failed)])) : null), list)));
    tools=[];
  }
  for (const item of conversationActivity(rows,details)) {
    const {kind,part,row,key}=item;
    let node;
    if (kind==="text") {
      const ranges=sessionMaskRanges(part.text,part.wire || "",details.get(row.id)?.restore_marks);
      node=sessionMessage("Ответ модели",part.text,ranges,0,true);
      const model=row.model || row.provider;
      if (ranges.length) node.append(dialogueLegend(ranges));
      if (model) node.querySelector("h3").append(h("span",{class:"reply-model"},model));
      if (item.truncated) node.append(h("button",{type:"button",class:"text-button reply-limit",
        "data-session-focus":key+"-response",onclick:()=>openInspector(row.id,"response")},
        tr("Ответ сохранён частично"),icon("arrow")));
    } else if (kind==="call" || kind==="result") {
      tools.push(item);
      continue;
    } else {
      const state=row.outcome==="in_progress" ? tr("Ожидаем ответ поставщика…") :
        row.outcome==="ok" ? tr("Текст ответа не сохранён.") : outcomeLabel(row);
      node=h("div",{class:"conversation-outcome"},state,h("button",{type:"button",class:"text-button",
        onclick:()=>openInspector(row.id,"response")},tr("Запрос {{0}}",[row.id])));
    }
    appendTools();
    timeline.append(h("li",{"data-kind":kind},node));
  }
  appendTools();
  return timeline;
}

function conversationStep(row) {
  if (row.request_kind==="count_tokens") return tr("Подсчёт токенов");
  return tr(({tool:"Результат инструмента",user:"Вызов модели",continuation:"Продолжение ответа"})[row.turn?.step] || "Запрос");
}

function focusInConversation(element) {
  if (!element) return;
  for (let disclosure=element.closest("details"); disclosure; disclosure=disclosure.parentElement.closest("details")) {
    disclosure.open=true;
  }
  element.focus({preventScroll:true});
  element.scrollIntoView({block:"nearest",inline:"nearest"});
}

function sessionDecision(row, saved, memory, location, findMark, onChoose) {
  const references=saved || [];
  const reasons=(row.review_reasons || []).filter(r=>r.code==="detector_uncertain" || r.code==="legacy_uncertain");
  if (!references.length && !reasons.length && !row.usage?.uncertain) return null;
  const key=location+"-"+row.id;
  const state=memory.get(row.id) || {index:0,message:true,log:false};
  memory.set(row.id,state);
  const value=h("code",{class:"decision-value"});
  const outcome=h("span",{class:"decision-action"});
  const count=references.length>1 ? h("small",{class:"decision-count"}) : null;
  const summary=h("summary",{"data-session-focus":key},h("span",{class:"decision-caption"},tr("Спорное решение детектора")),
    value,outcome,count,icon("chevron"));
  const body=h("div",{class:"decision-body"});
  const panel=h("details",{class:"session-decision",id:"decision-"+key,"data-decision":key,open:state[location]},summary,body);
  let picker;
  const info=h("div",{class:"decision-reading"});
  if (references.length && row.usage?.uncertain>references.length) body.append(h("p",{class:"hint"},
    tr("Сохранено решений · {{0}} из {{1}}",[number(references.length),number(row.usage.uncertain)])));
  body.append(info);
  function select(index) {
    state.index=references[index] ? index : 0;
    const ref=references[state.index];
    if (!ref) {
      const count=row.usage?.uncertain || reasons.reduce((sum,r)=>sum+r.count,0);
      value.textContent=tr("Значений: {{0}}",[number(count)]);
      outcome.textContent=tr(saved ? "Фрагмент не сохранён" : "Подробности недоступны");
      if (panel.open) info.replaceChildren(h("p",{},tr(saved ? "В журнале сохранилось число решений без привязки к конкретным значениям." :
        "Не удалось загрузить сохранённое решение этого запроса.")));
      return;
    }
    if (count) count.textContent=tr("{{0}} из {{1}}",[state.index+1,references.length]);
    value.textContent=ref.value;
    outcome.textContent=tr(({mask:"Замаскировано",keep:"Оставлено в тексте"})[ref.applied] || "Действие не сохранено");
    outcome.dataset.applied=ref.applied || "";
    if (!panel.open) return;
    // A replayed history can have many decisions on every call. Only build the picker and excerpt when read.
    if (count && !picker) {
      picker=h("select",{"data-session-focus":key+"-select",onchange:()=>choose(picker.selectedIndex)},
        references.map((item,i)=>h("option",{value:i},(i+1)+". "+item.value)));
      info.before(h("label",{class:"decision-picker"},tr("Спорные значения"),picker));
    }
    if (picker) picker.selectedIndex=state.index;
    const reviewKey="detector:"+ref.id;
    const linked=reasons.find(r=>r.keys?.includes(reviewKey));
    const meta=[ref.kind && kindLabel(ref.kind),
      Number.isFinite(ref.probability) && tr("Оценка детектора: {{0}}",[reviewPercent(ref.probability)]),
      linked?.state==="resolved" && tr("Проверка закрыта")].filter(Boolean);
    const mark=findMark?.(state.index);
    const actions=h("div",{class:"decision-actions"});
    if (mark) actions.append(h("button",{type:"button",class:"text-button","data-session-focus":key+"-source",
      onclick:()=>focusInConversation(mark)},tr("Показать в тексте")));
    if (linked?.state==="open" || linked?.state==="resolved") actions.append(h("button",{type:"button",class:"text-button",
      "data-session-focus":key+"-finding",onclick:()=>{
        panel.closest("dialog").close();
        showReview([reviewKey],linked.state==="resolved" ? "history" : "pending");
      }},tr("Открыть находку")));
    info.replaceChildren(h("p",{class:"decision-meta"},meta.join(" · ")),h("p",{},detectorReason(ref)),
      h("blockquote",{class:"decision-context"},candidateExcerpt(ref.context,ref.value,ref.context_span)),
      ...(actions.childElementCount ? [actions] : []));
  }
  function choose(index) {
    select(index);
    onChoose?.(row.id,state.index);
  }
  select(state.index);
  panel.addEventListener("toggle",()=>{
    if (!panel.isConnected) return;
    state[location]=panel.open;
    if (panel.open) select(state.index);
  });
  return {panel,select, reveal(index=state.index) { panel.open=true; choose(index); focusInConversation(summary); }};
}

function openSession(event) {
  const dialog = $("#session-dialog");
  const target = event.session_id ? {session: event.session_id} : {request: event.id};
  const heading = h("h2", {id:"session-title"}, tr("Переписка"));
  const parentLabel = h("p", {hidden:true});
  const identity = event.session_id ? h("button", {type:"button",class:"text-button session-copy-id",
    title:tr("Скопировать ID сессии"),"aria-label":tr("Скопировать ID сессии"),
    onclick:async()=>{
      if (await copy(event.session_id)) toast(tr("ID сессии скопирован"));
      else toast(tr("Скопируйте ID вручную"),true);
    }}, "ID · " + event.session_id) :
    tr("Запрос {{0}}", [event.id]);
  const pick = h("select", {"aria-label": tr("Сообщения пользователя")});
  const requestList = h("fieldset", {class:"conversation-requests"}, h("legend", {}, tr("Сообщения пользователя")));
  const pickLabel = h("span", {}, tr("Сообщения пользователя"));
  const position = h("span", {class:"conversation-position"});
  const content = h("div", {class: "session-messages"});
  const status = h("p", {class: "hint",role:"status"});
  const steps = h("details", {class:"session-steps"});
  const serviceCount = h("span",{class:"log-count"});
  const serviceList = h("ul");
  const serviceLog = h("details", {class:"session-steps session-service-log", hidden:true},
    h("summary",{},icon("list"),tr("Служебные запросы OpenCode"),serviceCount,icon("chevron")),serviceList);
  const totals = h("span", {class:"conversation-totals"});
  let turns = [], currentKey = null, generation = 0, signature = "", selection = "";
  const previous = h("button", {class:"secondary", onclick:()=>display(turns[pick.selectedIndex-1])}, tr("Предыдущее сообщение"));
  const next = h("button", {class:"secondary", onclick:()=>display(turns[pick.selectedIndex+1])}, tr("Следующее сообщение"));
  let selectedRequest;
  const inspect=workButton("Подробности запроса",()=>openInspector(selectedRequest),"text-button");
  const scan = workButton(event.session_id ? "Найти значения в этой сессии" : "Найти значения в этом запросе", () => {
    if (D.busy) { toast(tr("Дождитесь окончания текущего поиска.")); return; }
    dialog.close();
    return analyzeProxySessions(target);
  }, "primary");

  let modelConfig;
  const modelRun=workButton("Анализировать переписку моделью",async()=>{
    if (!modelConfig?.analysis_enabled) { dialog.close(); showTab("analysis"); return; }
    const data=await api("/api/v1/ui/analysis/session",{method:"POST",body:{target,revision:modelConfig.analysis.revision}});
    const job=data.ids[0] || data.existing_ids[0];
    if (job) {dialog.close();showTab("jobs/learning/"+encodeURIComponent(job));}
    if(data.partial) toast(tr("Доступна часть переписки. Запросов с сохранённым текстом · {{0}} из {{1}}.",[data.used,data.total]));
  },"secondary");
  modelRun.disabled=true;
  const destination=h("p",{class:"hint"});
  api("/api/v1/ui/workspace/model").then(cfg=>{
    if(!dialog.open || !modelRun.isConnected)return;
    modelConfig=cfg;modelRun.disabled=scan.disabled;
    if(cfg.analysis_enabled && cfg.analysis) {
      const destinations=[cfg.analysis,cfg.categorization].filter(Boolean).map(s=>[modelName(s.model),s.connection].filter(Boolean).join(" · "));
      destination.textContent=tr("Анализ сохранённой переписки · {{0}}",[[...new Set(destinations)].join(" / ")]);
    } else modelRun.textContent=tr("Настроить модель для переписки");
  }).catch(()=>{ modelRun.hidden=true; });

  const stepCache=new Map(), previewCache=new Map(), decisionMemory=new Map();
  let questionCache, imageLocation=event.imageLocation;
  function userCalls(group) {
    return group.rows.filter(r=>r.turn?.step==="user" && r.request_kind!=="count_tokens");
  }
  function cachedPreview(row) {
    const entry=previewCache.get(row.id);
    return entry?.outcome===row.outcome ? entry : null;
  }
  function sourceOf(group) {
    const users=userCalls(group);
    // API clients may reuse an explicit turn ID. A known background callback
    // must not become the reading source if human text also belongs to the turn.
    return users.find(row=>!cachedPreview(row)?.background) || users[0] ||
      group.rows.find(r=>r.request_kind!=="count_tokens") || group.rows[0];
  }
  async function readCalls(rows,previewsOnly=false) {
    const result=[];
    for (let i=0;i<rows.length;i+=32) {
      const ids=rows.slice(i,i+32).map(r=>r.id);
      result.push(...await api("/api/v1/ui/events/conversation",{method:"POST",body:{ids,previews_only:previewsOnly}}));
    }
    return result;
  }
  async function loadSteps(rows) {
    const missing=rows.filter(r=>stepCache.get(r.id)?.outcome!==r.outcome);
    const result=new Map(stepCache);
    for (const step of await readCalls(missing)) {
      result.set(step.id,step);
      if (step.outcome!=="in_progress") stepCache.set(step.id,step);
    }
    return result;
  }
  async function previewQuestions(groups, callCount) {
    const sources=groups.filter(g=>g.linked).flatMap(group=>{
      const users=userCalls(group);
      return users.length ? users : [sourceOf(group)];
    });
    const missing=sources.filter(r=>previewCache.get(r.id)?.outcome!==r.outcome);
    if (!missing.length) return;
    try {
      const entries=await readCalls(missing,true);
      if (!dialog.open || !requestList.isConnected || groups!==turns) return;
      for (const entry of entries) {
        if (missing.some(row=>row.id===entry.id && row.outcome===entry.outcome)) previewCache.set(entry.id,entry);
      }
      renderNavigation(callCount);
      const selected=groups.find(group=>group.key===currentKey);
      if (selected && sourceOf(selected).id!==selectedRequest) display(selected);
    } catch { /* Ordinal labels keep navigation usable when a preview is unavailable. */ }
  }
  async function loadQuestion(row) {
    if (questionCache?.id===row.id && questionCache.outcome===row.outcome) return questionCache;
    const question=await api("/api/v1/ui/events/"+row.id);
    if (question.outcome!=="in_progress") questionCache=question;
    return question;
  }
  function titleOf(group) {
    if (group.background) return backgroundOutputLabel(group.backgroundExit);
    return group.linked ? tr("Сообщение {{0}}", [group.ordinal]) : tr("Запрос {{0}}", [group.rows[0].id]);
  }
  function stepList(group,details,question,onChoose) {
    const decisions=new Map();
    let totalMasks=0;
    const table=h("table",{class:"request-ledger","aria-label":tr("Журнал запросов")},
      h("thead",{},h("tr",{},["Запрос","Начало","Состояние","Замены"].map(label=>h("th",{scope:"col"},tr(label))))));
    const fullDates=new Set(group.rows.map(r=>new Date(r.started_at_ms || r.time_ms).toDateString())).size>1;
    for (const row of group.rows) {
      const step=details.get(row.id);
      const refs=row.id===question?.id ? question.usage?.review_items || [] : step?.review_items;
      const decision=sessionDecision(row,refs,decisionMemory,"log",null,onChoose);
      const outcome=outcomeLabel(row);
      const notes=requestNotes(row).filter(note=>note!==outcome && note!==tr(reviewReasonLabels.detector_uncertain) && note!==tr(reviewReasonLabels.legacy_uncertain));
      const toolNames=[...new Set((step?.tools || []).map(tool=>tool.name).filter(Boolean))];
      const missingReply=step?.reply?.truncated && !visibleReplyParts(step.reply).length;
      const stamp=row.started_at_ms || row.time_ms;
      const masks=(row.usage?.replacements || 0)+(row.usage?.cached_replacements || 0);
      totalMasks+=masks;
      const body=h("tbody",{"data-log-request":row.id},h("tr",{},
        h("th",{scope:"row"},h("strong",{},h("span",{},conversationStep(row)),
          toolNames.length ? h("code",{},toolNames.join(", ")) : null),
          h("button",{type:"button",class:"text-button log-request","data-session-focus":"raw-"+row.id,onclick:()=>openInspector(row.id,"request")},
            tr("Запрос {{0}}",[row.id]),icon("arrow")),
          (question?.id === row.id ? question.inspector?.images : step?.images)
            ? h("button",{type:"button",class:"text-button log-request",
                "data-session-focus":"images-"+row.id,onclick:()=>openInspector(row.id,"images")},
                tr("Изображения")) : null),
        h("td",{class:"log-time"},stamp ? h("time",{datetime:new Date(stamp).toISOString(),title:sessionTime(stamp)},fullDates ? sessionTime(stamp) : time(stamp)) : "—"),
        h("td",{},h("span",{class:"event-status "+row.outcome},outcome),
          missingReply ? h("button",{type:"button",class:"text-button log-note","data-session-focus":"limit-"+row.id,
            onclick:()=>openInspector(row.id,"response")},tr("Ответ сохранён частично")) : null,
          notes.length ? h("button",{type:"button",class:"text-button log-note","data-session-focus":"note-"+row.id,
            onclick:()=>openInspector(row.id,"review")},notes.join(" · ")) : null),
        h("td",{class:"num"},number(masks))));
      if (decision) {
        decisions.set(row.id,decision);
        body.append(h("tr",{class:"log-decision"},h("td",{colspan:4},decision.panel)));
      }
      table.append(body);
    }
    steps.replaceChildren(h("summary",{"data-session-focus":"log-title"},icon("list"),tr("Журнал запросов"),
      h("span",{class:"log-count"},number(group.rows.length)),
      decisions.size ? h("small",{class:"log-disputed"},tr("Запросов со спорными решениями · {{0}}",[number(decisions.size)])) : null,
      totalMasks ? h("small",{class:"log-masks"},tr("Скрыто при передаче · {{0}}",[number(totalMasks)])) : null,icon("chevron")),
      h("div",{class:"log-scroll",tabindex:0,role:"region","aria-label":tr("Журнал запросов"),"data-session-focus":"log-table"},table));
    steps.hidden=false;
    return decisions;
  }
  function updateConversationStatus(rows) {
    const pending=rows.filter(row=>row.outcome==="in_progress");
    const active=pending.find(row=>row.image_progress);
    const text=active ? ocrStageLabel(active.image_progress) + " · " +
      tr("{{0}} с",[Math.max(0,Math.floor((Date.now()-active.started_at_ms)/1000))]) :
      pending.length ? tr("Ожидаем ответ поставщика…") : "";
    if (status.textContent !== text) status.textContent=text;
  }
  async function display(group, issueRow=null) {
    if (!group) return;
    const row=sourceOf(group);
    const changed=group.key!==currentKey || row.id!==selectedRequest;
    selectedRequest=row.id;
    inspect.hidden=group.rows.length!==1;
    currentKey=group.key;
    pick.value=group.key;
    previous.disabled=pick.selectedIndex<=0;
    next.disabled=pick.selectedIndex>=turns.length-1;
    position.textContent=tr("{{0}} из {{1}}", [pick.selectedIndex+1,turns.length]);
    const radio=requestList.querySelector('input[value="'+group.key+'"]');
    if (radio) radio.checked=true;
    if (changed) { steps.open=false; steps.hidden=true; }
    const detailKey=JSON.stringify([group.key,row.id,group.rows.map(r=>[r.id,r.outcome,r.review_reasons,r.usage?.replacements,r.usage?.cached_replacements,r.usage?.completion_tokens,r.image_progress])]);
    if (selection===detailKey && !issueRow) return;
    selection=detailKey;
    const version=++generation;
    updateConversationStatus(group.rows);
    if (changed) content.textContent=tr("Загрузка…");
    try {
      const [question,details]=await Promise.all([loadQuestion(row),loadSteps(group.rows)]);
      if (!dialog.open || !requestList.isConnected || version!==generation) return;
      const active=document.activeElement;
      const focusKey=changed ? null : active.dataset.sessionFocus;
      const focusedTool=changed ? null : active.closest("[data-activity]")?.dataset.activity;
      const openActivity=new Set(changed ? [] : [...content.querySelectorAll("details[data-activity][open]")].map(d=>d.dataset.activity));
      const historyOpen=!changed && !!content.querySelector(".session-history[open]");
      let decision, readingRow;
      const logDecisions=stepList(group,details,question,(id,index)=>{
        if (id===readingRow?.id) decision?.select(index);
      });
      readingRow=logDecisions.has(row.id) ? row : group.rows.find(r=>logDecisions.has(r.id)) || row;
      const syncLog=(id,index)=>logDecisions.get(id)?.select(index);
      const questionBox=h("div",{class:"conversation-question"},sessionQuestion(question,index=>decision?.reveal(index)));
      if (readingRow.id===row.id) {
        decision=sessionDecision(row,question.usage?.review_items || [],decisionMemory,"message",
          index=>questionBox.querySelector('.inline-decision[data-ref-index="'+index+'"]'),syncLog);
      } else {
        decision=sessionDecision(readingRow,details.get(readingRow.id)?.review_items,decisionMemory,"message",null,syncLog);
        decision.panel.querySelector(".decision-body").prepend(h("button",{type:"button",class:"text-button decision-source",
          "data-session-focus":"origin-"+readingRow.id,onclick:()=>logDecisions.get(readingRow.id).reveal()},
          tr("Запрос {{0}}",[readingRow.id])," · ",conversationStep(readingRow)));
      }
      if (!question.inspector?.images && !row.turn && details.get(row.id)?.images) {
        const attachments=ocrAttachmentCards(details.get(row.id).images,row);
        if (attachments) questionBox.append(attachments);
      }
      if (decision) for (const mark of questionBox.querySelectorAll(".inline-decision")) mark.setAttribute("aria-details",decision.panel.id);
      content.replaceChildren(h("div",{class:"question-reading"},questionBox,decision?.panel,activityTimeline(group.rows,details)));
      if (historyOpen && questionBox.querySelector(".session-history")) questionBox.querySelector(".session-history").open=true;
      for (const view of content.querySelectorAll("details[data-activity]")) {
        view.open=openActivity.has(view.dataset.activity);
        if (focusedTool===view.dataset.activity) view.querySelector("summary").focus({preventScroll:true});
      }
      if (focusKey) dialog.querySelector('[data-session-focus="'+focusKey+'"]')?.focus({preventScroll:true});
      if (issueRow) {
        (issueRow.id===readingRow.id ? decision : logDecisions.get(issueRow.id))?.reveal();
      }
      if (imageLocation) {
        const location = imageLocation;
        const source = group.rows.find(row=>row.id===location.event_id);
        const audit = source && details.get(source.id)?.images;
        const attachment = audit?.attachments.find(item=>item.id===location.attachment_id &&
          item.message_id===location.message_id);
        if (attachment) {
          imageLocation = null;
          const trigger = [...content.querySelectorAll(".ocr-attachment")]
            .find(button=>button.dataset.sessionFocus==="image-"+attachment.id);
          focusInConversation(trigger);
          await openImageAttachment(source,audit,attachment,location.area_id);
        }
      }
    } catch(error) {
      if (dialog.open && requestList.isConnected && version===generation) {
        stepList(group,stepCache,questionCache);
        content.replaceChildren(h("p",{},error.message),workButton("Повторить",()=>{selection="";return display(group,issueRow);}));
      }
    }
  }
  function renderNavigation(callCount) {
    const focus=requestList.contains(document.activeElement) ? document.activeElement.value : null;
    const focusIssue=document.activeElement.dataset.turnIssue;
    let linked=0, hasBackground=false;
    for (const group of turns) {
      const row=sourceOf(group), preview=cachedPreview(row);
      const users=userCalls(group);
      group.background=group.linked && preview?.background===true &&
        users.every(user=>cachedPreview(user)?.background===true);
      group.backgroundExit=group.background ? preview.background_exit : null;
      group.preview=group.linked ? preview?.preview : null;
      if (group.background) hasBackground=true;
      else if (group.linked) group.ordinal=++linked;
    }
    const label=tr(hasBackground ? "Ход переписки" : "Сообщения пользователя");
    pickLabel.textContent=label;
    pick.setAttribute("aria-label",label);
    totals.textContent=[(linked || hasBackground) ? tr("Сообщений пользователя · {{0}}",[linked]) : "",
      tr("Вызовов в переписке · {{0}}",[callCount])].filter(Boolean).join(" · ");
    requestList.replaceChildren(h("legend",{},label), ...turns.map(g=>{
      const pending=g.rows.some(r=>r.outcome==="in_progress"), attention=g.rows.some(r=>requestNotes(r).length);
      const disputed=tr("Спорное решение детектора"), legacy=tr("Спорные решения без сохранённой связи");
      const issue=g.rows.find(r=>requestNotes(r).some(n=>n===disputed || n===legacy));
      return h("div",{class:"conversation-entry"},h("label",{},h("input",{type:"radio",name:"conversation-turn",value:g.key,checked:g.key===currentKey,onchange:()=>display(g)}),
        h("span",{},h("strong",{},g.preview || titleOf(g)),h("small",{},g.preview ? titleOf(g)+" · "+tr("Вызовов API · {{0}}",[g.rows.length]) :
          g.linked ? tr("Вызовов API · {{0}}",[g.rows.length]) : tr("Связь с сообщением неизвестна")),
          pending || (attention && !issue) ? h("small",{class:"request-reasons"},tr(pending ? "Выполняется" : "Требует проверки")) : null)),
        issue ? h("button",{type:"button",class:"text-button request-issue","data-turn-issue":g.key,
          onclick:()=>display(g,issue)},requestNotes(issue).includes(disputed) ? disputed : legacy) : null);
    }));
    if (focusIssue) requestList.querySelector('[data-turn-issue="'+focusIssue+'"]')?.focus({preventScroll:true});
    else if (focus) requestList.querySelector('input[value="'+focus+'"]')?.focus({preventScroll:true});
    pick.replaceChildren(...turns.map(g=>h("option",{value:g.key},titleOf(g)+(g.preview ? " · "+g.preview : ""))));
    if (turns.some(g=>g.key===currentKey)) pick.value=currentKey;
    dialog.classList.toggle("single-request",turns.length<=1);
  }
  pick.onchange=()=>display(turns[pick.selectedIndex]);
  refreshOpenSession=()=>{
    const traffic=dashboard?.traffic || {};
    const rows=[...(traffic.events || []),...(traffic.active || [])]
      .filter(r=>target.session ? r.session_id===target.session : r.id===target.request)
      .sort((a,b)=>(a.started_at_ms || a.time_ms)-(b.started_at_ms || b.time_ms) || a.id-b.id);
    const relation=sessionRelation(event.session_id);
    const running=rows.some(r=>r.outcome==="in_progress" && r.request_kind!=="session_title");
    heading.replaceChildren(activityDot(running),relation ? sessionName(event) : sessionTitle(event.session_id) || tr("Переписка"));
    parentLabel.hidden=!relation;
    parentLabel.textContent=sessionParentLabel(relation);
    const key=JSON.stringify(rows.map(r=>[r.id,r.request_kind,r.turn,r.outcome,r.status,r.review_reasons,r.usage?.replacements,r.usage?.cached_replacements,r.usage?.completion_tokens,r.image_progress]));
    if (signature===key) {
      const selected=turns.find(group=>group.key===currentKey);
      if (selected) updateConversationStatus(selected.rows);
      return;
    }
    signature=key;
    const retained=new Set(rows.map(r=>r.id));
    for (const cache of [stepCache,previewCache]) for (const id of cache.keys()) if (!retained.has(id)) cache.delete(id);
    turns=conversationTurns(rows);
    const service=rows.filter(r=>r.request_kind==="session_title");
    serviceLog.hidden=!service.length;
    if (service.length) {
      serviceCount.textContent=number(service.length);
      serviceList.replaceChildren(...service.map(r=>h("li",{},h("button",{type:"button",class:"text-button",onclick:()=>openInspector(r.id,"request")},
          tr("Название сессии OpenCode")," · ",tr("Запрос {{0}}",[r.id])),h("span",{class:"event-status "+r.outcome},outcomeLabel(r)))));
    }
    const callCount=rows.length-service.length;
    renderNavigation(callCount);
    const hasTranscript=rows.some(r=>r.request_kind!=="session_title" && r.outcome!=="in_progress");
    scan.disabled=!hasTranscript;
    modelRun.disabled=!modelConfig || !hasTranscript;
    if (!turns.length) {
      generation++;selection="";currentKey=null;status.textContent="";steps.hidden=true;inspect.hidden=true;
      content.textContent=tr(service.length ? "Пока получен только запрос на название сессии." : "В истории больше нет запросов этой сессии.");return;
    }
    const selected=turns.find(g=>g.key===currentKey) || turns.find(g=>g.key==="turn-"+event.turn_id) || turns.find(g=>g.rows.some(r=>r.id===event.id)) || turns.at(-1);
    display(selected);
    previewQuestions(turns,callCount);
  };
  const close = h("button", {class: "icon-button", "aria-label": tr("Закрыть"), onclick: () => dialog.close()}, "×");
  dialog.onclose = () => { generation++; refreshOpenSession = null; dialog.replaceChildren(); };
  dialog.replaceChildren(h("div", {class: "inspector-shell"},
    h("div", {class: "inspector-header"}, h("div", {}, heading, parentLabel, h("p", {}, identity," · ",totals)), close),
    h("div", {class: "conversation-layout"}, requestList, h("div", {class: "inspector-body"}, h("div", {class: "session-navigation"},
      h("label", {class: "field"}, pickLabel, pick), position, previous, next), status, content, steps, serviceLog,
      h("div", {class: "form-actions"}, scan, modelRun, inspect),destination))));
  dialog.showModal();
  refreshOpenSession();
}
