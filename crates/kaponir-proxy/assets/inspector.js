(() => {
  // The server records the real user header/body offsets before clipping the
  // diagnostic transcript. Use them only when nothing between the initial
  // system header and that user header could be a different rendered role.
  function inspectorStoredSystemEnd(text, span, lastUserOffset) {
    const systemHeader="[system]\n", userHeader="[user]\n", separator="\n\n";
    if (!text?.startsWith(systemHeader)) return 0;
    const offset=span ? span[0]-userHeader.length : lastUserOffset;
    if (!Number.isSafeInteger(offset) || offset<=systemHeader.length) return 0;
    const user=byteMap(text)(offset);
    if (new TextEncoder().encode(text.slice(0,user)).length!==offset || !text.startsWith(userHeader,user)) return 0;
    const end=user-separator.length;
    if (text.slice(end,user)!==separator || end<=systemHeader.length ||
        text.slice(systemHeader.length,end).includes(separator+"[")) return 0;
    return end;
  }

  function inspectorSingleSystem(end) {
    return end ? [{start:0,body:"[system]\n".length,end}] : [];
  }

  // Saved provider JSON, when complete, is an independent source of the wire
  // boundary. A role-looking line inside a prompt is not evidence of a role.
  function inspectorSystemPrefix(insp) {
    const wire=insp.masked_request;
    if (!wire) return null;
    let payload;
    try { payload=JSON.parse(insp.masked_payload_json); }
    catch {
      const end=inspectorStoredSystemEnd(wire,insp.masked_user_span,insp.masked_last_user_offset);
      return end ? {end,blocks:inspectorSingleSystem(end)} : null;
    }
    if (!Array.isArray(payload?.messages)) return null;
    function blocks(value) {
      if (typeof value==="string") return [value];
      if (Array.isArray(value) && value.every(b=>b?.type==="text" && typeof b.text==="string")) return value.map(b=>b.text);
      return null;
    }
    const system=[];
    if (payload.system!=null) {
      const parts=blocks(payload.system);
      if (!parts) return null;
      system.push(...parts.filter(Boolean));
    }
    let sawOther=false;
    for (const message of payload.messages) {
      if (message?.role!=="system") { sawOther=true; continue; }
      if (sawOther) return null;
      const parts=blocks(message.content);
      if (!parts || message.tool_calls?.length) return null;
      if (parts.length) system.push(parts.join("\n"));
    }
    if (!system.some(Boolean)) return null;
    let leading="";
    const rows=system.map(value=>{
      if (leading) leading+="\n\n";
      const start=leading.length;
      leading+="[system]\n";
      const body=leading.length;
      leading+=value;
      return {start,body,end:leading.length};
    });
    return wire===leading || wire.startsWith(leading+"\n\n[") ? {end:leading.length,blocks:rows} : null;
  }

  // Project the verified wire boundary onto the original only if every
  // difference in the complete transcripts is a recorded masking pair.
  function inspectorOriginalSystemEnd(insp, wireEnd, items) {
    const text=insp.original_request, wire=insp.masked_request;
    const saved=inspectorStoredSystemEnd(text,insp.user_span,insp.last_user_offset);
    if (saved) return saved;
    if (!wireEnd || !text?.startsWith("[system]\n") || text.endsWith("… [truncated]") || wire.endsWith("… [truncated]")) return 0;
    const pairs=sessionMaskRanges(text,wire,items?.filter(item=>item.original));
    let source=0, target=0, delta=0;
    for (const pair of pairs) {
      if (text.slice(source,pair.start)!==wire.slice(target,pair.otherStart)) return 0;
      if (pair.otherStart < wireEnd && pair.otherEnd > wireEnd) return 0;
      if (pair.otherEnd <= wireEnd) delta+=(pair.end-pair.start)-(pair.otherEnd-pair.otherStart);
      source=pair.end;
      target=pair.otherEnd;
    }
    return text.slice(source)===wire.slice(target) ? wireEnd+delta : 0;
  }

  function inspectorPreviousRequest(event, traffic) {
    const linked=["explicit","opencode"].includes(event.session_source);
    // A hash of the first user message alone is not a chat identity. Headerless
    // tool continuations also need the previous reply's actual tool-call ID.
    const toolContinuation=event.session_source==="inferred" && event.turn?.step==="tool" && event.turn.id;
    if (!event.session_id || (!linked && !toolContinuation) || event.request_kind!=="completion") return;
    const present=new Map([...(traffic?.events || []),...(traffic?.active || [])].map(e=>[e.id,e]));
    // Start-order IDs are consecutive. When there is a gap the retained
    // snapshots do not prove that this was the immediate predecessor.
    for (let id=event.id-1; present.has(id); id--) {
      const entry=present.get(id);
      if (!entry.session_id && entry.outcome==="in_progress") return;
      if (entry.session_id!==event.session_id) continue;
      if (entry.session_source!==event.session_source) return;
      if (entry.request_kind==="count_tokens" || entry.request_kind==="session_title") continue;
      if (entry.request_kind==="completion" && entry.outcome!=="in_progress" &&
          (linked || entry.turn?.id===event.turn.id)) return entry;
      return;
    }
  }

  function inspectorRepeatedSystem(current, previous) {
    const a=current.inspector || {}, b=previous.inspector || {};
    if (current.session_source==="inferred") {
      const calls=new Set((b.reply?.parts || []).filter(part=>part.kind==="call" && part.id).map(part=>part.id));
      if (current.turn?.step!=="tool" || !current.turn.id || current.turn.id!==previous.turn?.id ||
          !(a.tool_results || []).some(r=>r.id && !r.id.startsWith("legacy:") &&
            !r.id.endsWith("… [truncated]") && calls.has(r.id))) return {};
    }
    const ap=inspectorSystemProof(a,current.usage?.masked_items),
      bp=inspectorSystemProof(b,previous.usage?.masked_items);
    // Equal flattened text is not enough: an actual second system block and
    // a literal "[system]" line inside the first block can look identical.
    function repeated(side,key) {
      const x=ap[side], y=bp[side];
      return x.length && x.length===y.length && x.every((r,i)=>
        r.start===y[i].start && r.body===y[i].body && r.end===y[i].end &&
        a[key].slice(r.start,r.end)===b[key].slice(y[i].start,y[i].end)) ? x.at(-1).end : 0;
    }
    return {original:repeated("original","original_request"),wire:repeated("wire","masked_request")};
  }

  // These boundaries come from Transcript::push, not role-looking strings in a
  // user's text. Offsets use the original Unicode byte representation.
  function inspectorBlocks(text, offsets) {
    if (!Array.isArray(offsets) || !offsets.length || offsets.length>256 || !text) return [];
    const map=byteMap(text), bytes=new TextEncoder().encode(text).length;
    const at=n=>Number.isSafeInteger(n) && n>=0 && n<=bytes && (!n || map(n)!==map(n-1)) ? map(n) : -1;
    const rows=[];
    let start=0;
    for (const pair of offsets) {
      if (!Array.isArray(pair) || pair.length!==2) return [];
      const [b,e]=pair, body=at(b), clipped=e===32769 && text.endsWith("… [truncated]"),
        end=clipped ? text.length-"… [truncated]".length : at(e);
      if (body<=start || end<body || (rows.length && text.slice(start-2,start)!=="\n\n")) return [];
      const header=text.slice(start,body);
      if (!/^\[(system|developer|assistant|user|tool|function)\]\n$/.test(header)) return [];
      rows.push({start,body,end,header,clipped});
      if (clipped) break;
      start=end+2;
    }
    return rows;
  }

  // Old rows have no block map. Reconstruct only simple text messages if the
  // complete structured wire payload reproduces the saved transcript verbatim.
  function inspectorLegacyBlocks(insp, text) {
    if (!text || text!==insp.masked_request || text.endsWith("… [truncated]")) return [];
    let p;
    try { p=JSON.parse(insp.masked_payload_json); } catch { return []; }
    if (!p || typeof p!=="object") return [];
    const rows=[];
    let end=0;
    function add(role,str) {
      if (rows.length>=256 || typeof str!=="string" || !["system","developer","assistant","user","tool","function"].includes(role)) return false;
      const start=rows.length ? end+2 : 0, header="["+role+"]\n", body=start+header.length;
      if ((start && text.slice(end,start)!=="\n\n") || !text.startsWith(header,start) || !text.startsWith(str,body)) return false;
      end=body+str.length; rows.push({start,body,end,header}); return true;
    }
    function parts(v) {
      if (typeof v==="string") return [v];
      if (!Array.isArray(v) || !v.every(x=>["text","input_text","output_text"].includes(x?.type) && typeof x.text==="string")) return null;
      return v.map(x=>x.text);
    }
    const system=parts(p.system ?? p.instructions ?? []);
    if (!system || !system.filter(Boolean).every(x=>add("system",x))) return [];
    const messages=p.messages ?? (typeof p.input==="string" ? [{role:"user",content:p.input}] : p.input);
    if (!Array.isArray(messages)) return [];
    for (const m of messages) {
      if (!m || m.tool_calls || (m.type && m.type!=="message")) return [];
      const body=parts(m.content);
      if (!body || (body.length && !add(m.role,body.join("\n")))) return [];
    }
    return end===text.length ? rows : [];
  }

  function inspectorLeadingSystem(text, rows) {
    const next=rows.findIndex(block=>block.header!=="[system]\n");
    const system=next<0 ? rows : rows.slice(0,next);
    if (!system.length || system.some(block=>block.clipped) || !system.some(block=>block.end>block.body)) return [];
    // Never infer the end of the system prompt from arbitrary rendered text.
    // A clipped tail of another known role is safe; a clipped system is not.
    if (next>=0 && rows.slice(next).some(block=>block.header==="[system]\n")) return [];
    if (next<0 && (system.at(-1).end!==text.length || text.endsWith("… [truncated]"))) return [];
    return system;
  }

  function inspectorSystemProof(insp, items) {
    function rows(text, offsets) {
      if (offsets?.length) return inspectorLeadingSystem(text,inspectorBlocks(text,offsets));
      const legacy=inspectorLegacyBlocks(insp,text);
      return legacy.length ? inspectorLeadingSystem(text,legacy) : undefined;
    }
    const wire=rows(insp.masked_request,insp.masked_blocks) ?? inspectorSystemPrefix(insp)?.blocks ?? [];
    const original=rows(insp.original_request,insp.original_blocks) ??
      inspectorSingleSystem(wire.length===1 ? inspectorOriginalSystemEnd(insp,wire[0].end,items) :
        inspectorStoredSystemEnd(insp.original_request,insp.user_span,insp.last_user_offset));
    return {original,wire};
  }

  function inspectorRequestFolds(current,previous) {
    if (!current.session_id || current.session_id!==previous.session_id || current.session_source!==previous.session_source ||
        !["explicit","opencode","inferred"].includes(current.session_source) ||
        current.request_kind!=="completion" || previous.request_kind!=="completion" ||
        previous.outcome==="in_progress" || !(previous.id<current.id)) return {};
    const repeated=inspectorRepeatedSystem(current,previous);
    // Missing keys means the inferred-session linkage itself was not verified.
    if (!Object.hasOwn(repeated,"original")) return {};
    const system=end=>end ? [{start:0,end}] : [];
    return {original:system(repeated.original),wire:system(repeated.wire)};
  }

  // The two snapshots have separate byte limits. A suffix that the client typed
  // is not a clipping notice if the stored bounds prove it is part of the text.
  function inspectorPreviewClipped(text, blocks) {
    const marker="… [truncated]";
    if (!text?.endsWith(marker)) return false;
    const bytes=new TextEncoder().encode(text.slice(0,-marker.length)).length;
    return bytes>=32765 && bytes<=32768 && blocks?.at(-1)?.[1]!==bytes+new TextEncoder().encode(marker).length;
  }

  function inspectorFoldPairs(insp, original, wire, items) {
    if (original.length!==1 || wire.length!==1) return [];
    const [left]=original, [right]=wire, a=insp.original_request, b=insp.masked_request;
    if (!a || !b || left.start!==0 || right.start!==0) return [];
    const {original:aa,wire:bb}=inspectorSystemProof(insp,items);
    if (!aa.length || aa.length!==bb.length || aa.at(-1).end!==left.end || bb.at(-1).end!==right.end) return [];
    const known=new Map(), ambiguous=new Set();
    for (const item of items || []) {
      if (typeof item?.original!=="string" || !item.original || typeof item.token!=="string" || !item.token) continue;
      if (known.has(item.token) && known.get(item.token)!==item.original) ambiguous.add(item.token);
      known.set(item.token,item.original);
    }
    // Compare complete corresponding blocks using only known, unambiguous replacements.
    const substitutions=[...known].filter(([token])=>!ambiguous.has(token)).map(([token,original])=>({token,original}));
    const same=aa.every((x,i)=>{
      const y=bb[i], clear=a.slice(x.body,x.end), sent=b.slice(y.body,y.end);
      if (clear===sent) return true;
      let o=0,w=0;
      for (const r of sessionMaskRanges(clear,sent,substitutions)) {
        if (clear.slice(o,r.start)!==sent.slice(w,r.otherStart)) return false;
        o=r.end; w=r.otherEnd;
      }
      return clear.slice(o)===sent.slice(w);
    });
    return same ? [[left,right]] : [];
  }

  function inspectorComparison(insp,usage,response) {
    let repeated={}, raw=false, links=[];
    const savedOpen=new Map();
    const peerLink=span=>links.find(pair=>pair.includes(span));
    // Keep all highlights intact if a saved mark crosses a fold boundary.
    const renderable=({start,end},marks)=>!marks.some(r=>
      (r.start<start && r.end>start) || (r.start<end && r.end>end));
    const pairs=response ? sessionReplyRanges(insp,usage) : sessionRequestRanges(insp,usage.masked_items);
    const original=pairs.map(r=>({...r,label:response ? "Восстановлено для клиента" : "Скрыто при передаче"}));
    const tokens=pairs.map(r=>({start:r.otherStart,end:r.otherEnd,masked:true,label:"Токен поставщика"}));
    function pane(title,value,ranges,blocks) {
      const pre=h("div",{class:"inspector-pane-content",tabindex:0,"aria-label":tr(title)});
      let currentText;
      const tools=h("div",{class:"inspector-pane-tools"});
      const clipping=h("p",{class:"hint inspector-preview-limit",hidden:true},tr("Сохранённый снимок обрезан"));
      const details=new Map();
      const copyButton=workButton("Копировать",async()=>{await copy(currentText);toast(tr("Скопировано"));},"small ghost");
      tools.append(copyButton);
      function render(text,marks,spans=[],clipped=false) {
        currentText=text;
        clipping.hidden=response || !clipped;
        details.clear();
        copyButton.disabled=!text;
        const nodes=[]; let at=0;
        for (const span of spans || []) {
          const {start,end}=span;
          if (!renderable(span,marks)) continue;
          if (start>at) nodes.push(markedDialogue(text.slice(at,start),marks,at));
          const detail=h("details",{class:"inspector-system-prompt"},
            h("summary",{},tr("Системный промпт не изменился")),
            h("div",{},markedDialogue(text.slice(start,end),marks,start)));
          detail.open=savedOpen.get(span)===true;
          details.set(span,detail);
          // Summary activation (including Enter and Space) is synchronous. Do
          // not use the asynchronously delivered toggle event to mirror state.
          detail.firstElementChild.addEventListener("click",event=>{
            const pair=peerLink(span);
            if (!pair || event.defaultPrevented) return;
            event.preventDefault();
            const open=!detail.open;
            for (const [i,member] of pair.entries()) {
              savedOpen.set(member,open);
              const view=(i===0 ? left : right).details.get(member);
              if (view && view.open!==open) view.open=open;
            }
          });
          detail.addEventListener("toggle",()=>{
            if (details.get(span)===detail && detail.isConnected) savedOpen.set(span,detail.open);
          });
          nodes.push(detail);
          at=end;
        }
        if (text && at<text.length) nodes.push(markedDialogue(text.slice(at),marks,at));
        pre.replaceChildren(...(text ? nodes : [tr("Нет данных")]));
      }
      render(value,ranges,[],inspectorPreviewClipped(value,blocks));
      return {pre,tools,render,details,section:h("section",{class:"inspector-pane"},
        h("div",{class:"inspector-pane-head"},h("span",{},tr(title)),tools),clipping,pre)};
    }
    const left=response ? pane("Ответ поставщика",insp.raw_response,tokens) : pane("Исходный запрос",insp.original_request,original,insp.original_blocks);
    const right=response ? pane("Возвращено клиенту",insp.restored_response,original) : pane("Отправлено поставщику",insp.masked_request,tokens,insp.masked_blocks);
    const sync=h("input",{type:"checkbox",checked:localStorage.getItem("inspector-sync-scroll")!=="off"});
    const expected=new WeakMap();
    function align(from,to) {
      const distance=from.scrollHeight-from.clientHeight;
      if (!sync.checked || sync.disabled || distance<=0) return;
      to.scrollTop=(to.scrollHeight-to.clientHeight)*from.scrollTop/distance;
      expected.set(to,to.scrollTop);
    }
    for (const [from,to] of [[left.pre,right.pre],[right.pre,left.pre]]) {
      from.addEventListener("scroll",()=>{
        const target=expected.get(from);
        expected.delete(from);
        if (target==null || Math.abs(from.scrollTop-target)>1) align(from,to);
      },{passive:true});
    }
    sync.onchange=()=>{localStorage.setItem("inspector-sync-scroll",sync.checked?"on":"off");align(left.pre,right.pre);};
    const missing=!(response ? insp.raw_response && insp.restored_response : insp.original_request && insp.masked_request);
    sync.disabled=missing;
    const clear=response ? insp.restored_response : insp.original_request, wire=response ? insp.raw_response : insp.masked_request;
    const last=pairs.at(-1);
    const incomplete=!missing && clear.slice(last?.end || 0)!==wire.slice(last?.otherEnd || 0);
    const caption=incomplete ? tr(pairs.length ? "В сохранённом тексте удалось сопоставить только часть замен." : "Для подсветки нужны сведения о заменах из этого события.") :
      !pairs.length ? tr("Сохранённые тексты совпадают.") : tr(response ? "Подчёркнуты токены и восстановленные значения." : "Подчёркнуты скрытые значения и их токены.");
    const leftClipped=!response && inspectorPreviewClipped(insp.original_request,insp.original_blocks);
    const rightClipped=!response && inspectorPreviewClipped(insp.masked_request,insp.masked_blocks);
    const note=(leftClipped || rightClipped) ? h("p",{class:"hint inspector-preview-note"},tr("У каждого снимка свой предел в 32 КиБ. После подстановок они могут обрываться в разных местах. Копируется сохранённый снимок.")) : null;
    const explanation=h("span",{class:"hint"},caption);
    explanation.hidden=missing;
    if (!response && insp.masked_payload_json) {
      const toggle=h("button",{type:"button",class:"small secondary","aria-pressed":"false",onclick:()=>{
        raw=!raw;
        toggle.setAttribute("aria-pressed",String(raw)); toggle.textContent=tr(raw?"Текст":"JSON");
        // Snapshot the current native state before switching views. The
        // outgoing toggle event may not have fired yet.
        if (raw) for (const [span,detail] of right.details) savedOpen.set(span,detail.open);
        right.render(raw ? insp.masked_payload_json : insp.masked_request,raw ? [] : tokens,raw ? [] : repeated.wire,
          raw ? inspectorPreviewClipped(insp.masked_payload_json) : rightClipped);
        sync.disabled=missing || raw;
        explanation.hidden=raw || missing;
        if (!raw) align(left.pre,right.pre);
      }},"JSON");
      right.tools.prepend(toggle);
    }
    const options=h("div",{class:"comparison-options"},explanation,h("label",{class:"check"},sync,tr("Синхронная прокрутка")));
    const linkNote=h("p",{class:"hint inspector-preview-note",hidden:true},
      tr("Системные промпты раскрываются вместе только при подтверждённом соответствии."));
    const el=h("div",{class:"inspector-comparison"},options,note,linkNote,h("div",{class:"inspector-panes"},left.section,right.section));
    function applyFolds(folds) {
      if (!folds.original?.length && !folds.wire?.length) return;
      function apply() {
        repeated=folds;
        if (repeated.original?.length) left.render(insp.original_request,original,repeated.original,leftClipped);
        if (!raw && repeated.wire?.length) right.render(insp.masked_request,tokens,repeated.wire,rightClipped);
        // Filter both ends on actual renderability so a crossing highlight can
        // still veto a fold and never create a clickable phantom counterpart.
        links=inspectorFoldPairs(insp,repeated.original || [],repeated.wire || [],usage.masked_items)
          .filter(([l,r])=>left.details.has(l) && renderable(r,tokens));
        linkNote.hidden=!left.details.size && !right.details.size && !links.length;
      }
      const activeSelection=window.getSelection();
      if ([left.pre,right.pre].some(p=>p.scrollTop || p.contains(document.activeElement) ||
          (!activeSelection?.isCollapsed && p.contains(activeSelection?.anchorNode)))) {
        // Do not shift text under someone who started reading/scrolling before
        // the predecessor arrived. Never suppress the action permanently.
        const button=workButton("Свернуть системный промпт",()=>{
          apply(); button.remove(); (el.querySelector("details summary") || left.pre).focus();
        },"small secondary");
        options.append(button);
      } else apply();
    }
    return {el,applyFolds};
  }

  let inspectorGeneration=0;
  function requestNotice(ev) {
    if (isStopPhraseBlock(ev)) {
      const name = ev.stop_phrase?.rule_name;
      return h("div", { class: "event-error-banner stop-phrase-banner" },
        h("strong", {}, tr("Заблокирован стоп-фразой")),
        h("p", {}, name ? tr("Запрос заблокирован политикой «{{0}}» и не был отправлен модели.", [name]) :
          tr("Запрос заблокирован стоп-фразой и не был отправлен модели. Название политики не сохранено.")));
    }
    if (ev.outcome==="cancelled" && !ev.error) return h("p", {class:"hint"}, tr(ev.streaming ?
      "Kaponir не зафиксировал конец потока SSE. Клиент мог остановить генерацию или закрыть соединение, уже получив ответ. На вкладке «Ответ» можно проверить, что сохранилось." :
      "Обработка запроса прервалась. Точная причина неизвестна."));
    return ev.error ? h("div", { class: "event-error-banner" },
      h("strong", {}, ev.error.kind), h("p", {}, ev.error.message)) : null;
  }
  async function openInspector(id, initialTab = null, target = null) {
    const generation=++inspectorGeneration;
    const existing=$("#inspector-dialog"), wasOpen=existing.open;
    try {
      const ev = await api("/api/v1/ui/events/" + id),
        insp = ev.inspector || {},
        dlg = $("#inspector-dialog");
      if (generation!==inspectorGeneration || (wasOpen && !existing.open) || String(ev.id)!==String(id)) return;
      const nav = h("div", { class: "section-tabs inspector-tabs" }),
        body = h("div", { class: "inspector-body" });
      let previousSystem;
      const tabs = {
        review: () => {
          const reasons = ev.review_reasons || [], nodes = [];
          const titles = reviewReasonLabels;
          for (const reason of reasons) {
            const tokens = reason.code === "unknown_restore_token" ? ev.usage?.unknown_tokens : reason.code === "restore_access_denied" ? ev.usage?.denied_tokens : null;
            nodes.push(h("article", { class: "panel review-card", tabindex:-1,"data-review-reason":reason.code }, h("strong", {}, tr(titles[reason.code] || reason.code)),
              h("p", {}, tr("Значений: {{0}}", [reason.count]), " · ", tr(reason.state === "resolved" ? "Проверка закрыта" : "Требует проверки")),
              reason.code === "legacy_uncertain" ? h("p", { class: "hint" }, tr("Старая версия сохранила число спорных решений, но не их связи с этим событием.")) : null,
              tokens?.length ? h("p", { class: "mono" }, tokens.join(" · ")) : null,
              reason.code === "restore_access_denied" ? h("p", { class: "hint" }, tr("Токен найден, но текущий пользователь не имеет доступа к его области. Проверьте настройки доступа; это не спорная оценка детектора.")) : null,
              reason.code === "unknown_restore_token" ? h("p", { class: "hint" }, tr("Для токена нет соответствия в Vault. Проверьте исходную сессию, хранилище и ответ поставщика.")) : null,
              reason.keys?.length ? h("button", { class: "secondary", onclick: () => { dlg.close(); showReview(reason.keys, reason.state === "resolved" ? "history" : "pending"); } }, tr("Открыть связанные решения")) : null));
          }
          for (const [index,reference] of (ev.usage?.review_items || []).entries()) nodes.push(h("div", { class: "review-card", tabindex:-1, "data-ref-index":index },
            h("code", {}, reference.value), h("p", {}, `${kindLabel(reference.kind)} · ${tr("Оценка детектора")}: ${(reference.probability * 100).toFixed(1)}%`),
            h("p", { class: "hint" }, tr(reference.applied === "mask" ? "В этом запросе значение замаскировано по политике." : "В этом запросе значение осталось в тексте.")),
            h("blockquote", { class: "candidate-fragment" }, candidateExcerpt(reference.context, reference.value, reference.context_span))));
          const notice = requestNotice(ev);
          if (notice) nodes.push(notice);
          body.replaceChildren(...(nodes.length ? nodes : [h("p", { class: "hint" }, tr("Причин для проверки не зарегистрировано"))]));
        },
        request: () => {
          if (isStopPhraseBlock(ev)) { body.replaceChildren(requestNotice(ev)); return; }
          const previous=inspectorPreviousRequest(ev,dashboard?.traffic), usage=ev.usage || {};
          const view=inspectorComparison(insp,usage,false);
          body.replaceChildren(view.el);
          if (!previous || !(insp.original_request || insp.masked_request)) return;
          previousSystem ??= api("/api/v1/ui/events/" + previous.id).then(detail=>
            detail.id===previous.id && detail.session_id===ev.session_id &&
            detail.session_source===ev.session_source && detail.request_kind==="completion" &&
            detail.outcome===previous.outcome ? inspectorRequestFolds(ev,detail) : {}).catch(()=>({}));
          previousSystem.then(repeated=>{
            if (generation===inspectorGeneration && dlg.open && view.el.isConnected) view.applyFolds(repeated);
          });
        },
        images: () => body.replaceChildren(ocrAttachmentCards(insp.images,ev) ||
          h("p",{class:"hint"},tr("Данные об обработке изображения отсутствуют"))),
        response: () => body.replaceChildren(isStopPhraseBlock(ev) ? requestNotice(ev) : inspectorComparison(insp,ev.usage || {},true).el),
        replacements: () => {
          const items = ev.usage?.masked_items || [];
          body.replaceChildren(
            h(
              "p",
              { class: "hint" },
              tr("Замены: {{0}} · Повторно из истории: {{1}}", [
                number(ev.usage?.replacements),
                number(ev.usage?.cached_replacements),
              ]),
            ),
            items.length
              ? h(
                  "div",
                  { class: "table-wrap" },
                  h(
                    "table",
                    {},
                    h(
                      "thead",
                      {},
                      h(
                        "tr",
                        {},
                        ...["Токен", "Исходное значение", "Тип", "Основание"].map(
                          (t) => h("th", {}, tr(t)),
                        ),
                      ),
                    ),
                    h(
                      "tbody",
                      {},
                      ...items.map((it, itemIndex) =>
                        h(
                          "tr",
                          {},
                          h("td", { class: "mono" }, it.token),
                          h("td", { class: "mono" }, it.original),
                          h("td", {}, kindBadge(it.kind)),
                          h(
                            "td",
                            {},
                            h(
                              "div",
                              {},
                              it.recognizer || tr("Источник не сохранён"),
                            ),
                            h(
                              "small",
                              { class: "hint" },
                              it.origin?.type === "rule"
                                ? tr("Правило {{0}} · {{1}}", [
                                    it.origin.id,
                                    it.origin.scope,
                                  ])
                                : it.from_cache
                                  ? tr("Кэш истории диалога")
                                  : (it.evidence || [])
                                      .map((x) => x.source)
                                      .join(", "),
                            ),
                            it.probability == null
                              ? null
                              : h(
                                  "small",
                                  { class: "hint" },
                                  " p=" + it.probability.toFixed(2),
                                ),
                            h("button", {class:"text-button",disabled:it.protected||it.from_cache||it.origin?.type!=="builtin",
                              onclick:()=>queueEventReview(ev.id,itemIndex,dlg)},tr("Проверить это решение")),
                          ),
                        ),
                      ),
                    ),
                  ),
                )
              : h("div", { class: "empty-state" }, tr("Замен нет")),
          );
        },
        diagnostics: () =>
          body.replaceChildren(
            h(
              "dl",
              { class: "diagnostic-grid" },
              ...[
                ["Состояние", outcomeLabel(ev)],
                ["HTTP", ev.status || ev.error?.status || "—"],
                [
                  "Операция",
                  ev.request_kind === "session_title" ? tr("Название сессии OpenCode") :
                    ev.request_kind === "count_tokens" ? tr("Подсчёт токенов") : tr("Генерация"),
                ],
                ["Сессия", ev.session_id || "—"],
                ["Связь", ev.session_source || "—"],
                ["Kaponir", `${(proxyUs(ev) / 1000).toFixed(2)} ${tr("мс")}`],
                [
                  "Поставщик",
                  `${((ev.timings?.upstream_us || 0) / 1000).toFixed(0)} ${tr("мс")}`,
                ],
                ["Токены LLM", number(ev.usage?.total_tokens)],
                ...(ev.stop_phrase ? [
                  ["Стоп-фразы", tr(ev.stop_phrase.action === "deny" ? "Блокировать запрос" : "Только записать")],
                  ...(ev.stop_phrase.action !== "deny" && ev.stop_phrase.rule_name ? [["Название правила", ev.stop_phrase.rule_name]] : []),
                  ["Место срабатывания", tr(({system:"Системный текст", message:"Сообщение", tool:"Текст инструмента"})[ev.stop_phrase.field] || "Состояние неизвестно")],
                  ["ID правила", ev.stop_phrase.rule_id], ["Версия политики", ev.stop_phrase.revision],
                ] : []),
                ["Попытки", (ev.attempts || []).join(" → ") || "—"],
              ].flatMap(([k, v]) => [h("dt", {}, tr(k)), h("dd", {}, v)]),
            ),
            requestNotice(ev) || h("p", { class: "hint" }, tr("Ошибок не зарегистрировано")),
          ),
      };
      function select(key) {
        for (const b of nav.children)
          b.setAttribute("aria-pressed", String(b.dataset.key === key));
        tabs[key]();
      }
      for (const [key, label] of [
        ["request", "Запрос"],
        ["response", "Ответ"],
        ...(insp.images || initialTab === "images" ? [["images","Изображения"]] : []),
        ["replacements", "Замены"],
        ["review", "Проверка"],
        ["diagnostics", "Диагностика"],
      ])
        nav.append(
          h("button", { "data-key": key, onclick: () => select(key) }, tr(label)),
        );
      dlg.replaceChildren(
        h(
          "div",
          { class: "inspector-shell" },
          h(
            "div",
            { class: "inspector-header" },
            h(
              "div",
              {},
              h(
                "h3",
                {},
                tr("Запрос {{0}}", [ev.id]) + " · " + (ev.model || ev.provider),
              ),
              h(
                "p",
                {},
                time(ev.started_at_ms || ev.time_ms) + " · " + outcomeLabel(ev),
              ),
            ),
            h(
              "button",
              {
                class: "icon-button",
                "aria-label": tr("Закрыть"),
                onclick: () => dlg.close(),
              },
              "×",
            ),
          ),
          nav,
          body,
        ),
      );
      select(isStopPhraseBlock(ev) ? "diagnostics" : initialTab || (hasIssue(ev) ? "review" : "request"));
      if (!dlg.open) dlg.showModal();
      const record=Number.isInteger(target) ? body.querySelector('[data-ref-index="'+target+'"]') :
        [...body.querySelectorAll("[data-review-reason]")].find(node=>node.dataset.reviewReason===target);
      if (record) {
        record.focus({preventScroll:true});
        record.scrollIntoView({block:"center"});
      }
    } catch (e) {
      if (generation===inspectorGeneration) fail(e);
    }
  }
  window.openInspector = openInspector;
})();
