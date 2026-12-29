import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

const path = "../crates/kaponir-proxy/assets/";
const asset = name => readFile(new URL(path + name, import.meta.url), "utf8");
const [panel, sessions, app] = await Promise.all([asset("inspector.js"), asset("sessions.js"), asset("app.js")]);
const extract = (source, start, end) => source.slice(source.indexOf("function " + start), source.indexOf("function " + end));
const f = vm.runInNewContext(extract(sessions, "sessionMaskRanges", "sessionReplyRanges") +
  extract(app, "byteMap", "candidateMark") +
  extract(panel, "inspectorStoredSystemEnd", "inspectorComparison") +
  "\n({inspectorStoredSystemEnd,inspectorSystemPrefix,inspectorPreviousRequest,inspectorRepeatedSystem,inspectorRequestFolds,inspectorBlocks,inspectorFoldPairs,inspectorPreviewClipped})",{TextEncoder});

function event(id, system, {user="Question", transmitted=system, anthropic=false, source="explicit", session="a", items=[]}={}) {
  const payload=anthropic ? {system:[{type:"text",text:transmitted}],messages:[{role:"user",content:user}]} :
    {messages:[{role:"system",content:transmitted},{role:"user",content:user}]};
  const capture=text=>"[system]\n"+text+"\n\n[user]\n"+user;
  return {id,session_id:session,session_source:source,request_kind:"completion",outcome:"ok",usage:{masked_items:items},
    inspector:{original_request:capture(system),masked_request:capture(transmitted),masked_payload_json:JSON.stringify(payload)}};
}

test("repeated leading system expands without guessing an embedded role boundary", () => {
  const system="Follow directions.\n\n[user]\nThis fake heading is part of the system prompt.";
  for (const anthropic of [false,true]) {
    const a=event(1,system,{anthropic,user:"first"}), b=event(2,system,{anthropic,user:"second"});
    const fold=f.inspectorRepeatedSystem(b,a);
    assert.equal(b.inspector.original_request.slice(0,fold.original),"[system]\n"+system);
    assert.equal(b.inspector.masked_request.slice(fold.wire),"\n\n[user]\nsecond");
    const changed=f.inspectorRepeatedSystem(event(3,system+" Changed.",{anthropic}),b);
    assert.equal(changed.original,0);
    assert.equal(changed.wire,0);
  }
});

test("protected equality does not hide different originals; mapping uses recorded pairs only", () => {
  const fixture=(id, secret)=>event(id,"Before "+secret+" after",{
    transmitted:"Before ANON_X_1 after",
    items:[{original:secret,token:"ANON_X_1"}],
  });
  const a=fixture(1,"sample_one"), b=fixture(2,"sample_one"), c=fixture(3,"sample_two");
  assert.ok(f.inspectorRepeatedSystem(b,a).original > 0);
  assert.equal(f.inspectorRepeatedSystem(c,b).original,0);
  assert.ok(f.inspectorRepeatedSystem(c,b).wire > 0);
  b.usage.masked_items=[];
  assert.equal(f.inspectorRepeatedSystem(b,a).original,0);
});

test("missing, mismatched or truncated structure stays expanded", () => {
  const a=event(1,"Same prompt"), b=event(2,"Same prompt");
  b.inspector.masked_payload_json="";
  assert.equal(f.inspectorRepeatedSystem(b,a).wire,0);
  b.inspector.masked_payload_json=a.inspector.masked_payload_json;
  b.inspector.masked_request=b.inspector.masked_request.slice(0,12)+"… [truncated]";
  assert.equal(f.inspectorRepeatedSystem(b,a).wire,0);
  b.inspector.masked_request=a.inspector.masked_request;
  b.inspector.masked_payload_json=JSON.stringify({messages:[
    {role:"system",content:"Same prompt"},{role:"user",content:"Question"},{role:"system",content:"Another system prompt"},
  ]});
  assert.equal(f.inspectorRepeatedSystem(b,a).wire,0);
});

test("predecessor is previous completion in the same proven session and never crosses an unknown gap", () => {
  const a=event(1,"Same prompt"), cross=event(2,"Other",{session:"b"}), current=event(4,"Same prompt");
  const service={...event(3,"Service call"),request_kind:"count_tokens"};
  assert.equal(f.inspectorPreviousRequest(current,{events:[a,cross,service]}),a);
  assert.equal(f.inspectorPreviousRequest(current,{events:[a,service]}),undefined);
  assert.equal(f.inspectorPreviousRequest({...current,session_source:"inferred"},{events:[a,cross,service]}),undefined);
  assert.equal(f.inspectorPreviousRequest(current,{events:[a,service],active:[{...cross,session_id:null,outcome:"in_progress"}]}),undefined);
  assert.equal(f.inspectorPreviousRequest(current,{events:[a,cross],active:[{...service,request_kind:"completion",outcome:"in_progress"}]}),undefined);
});

function clippedToolTail(row, {offsets=true}={}) {
  for (const [key,span] of [["original_request","user_span"],["masked_request","masked_user_span"]]) {
    const display=row.inspector[key];
    const body=display.indexOf("\n\n[user]\n")+9;
    if (offsets) row.inspector[span]=[Buffer.byteLength(display.slice(0,body)),Buffer.byteLength(display)];
    row.inspector[key]=display+"\n\n[assistant]\nLookup\n\n[tool]\n"+"x".repeat(8000)+"… [truncated]";
  }
  row.inspector.masked_payload_json='{"messages": ["… [truncated]';
  return row;
}

test("a clipped tool tail does not hide an independently proven complete prefix", () => {
  const sys="Кириллица + 😀 "+ "instruction ".repeat(2100);
  const a=clippedToolTail(event(1,sys)), b=clippedToolTail(event(2,sys));
  const fold=f.inspectorRepeatedSystem(b,a);
  assert.equal(fold.original, "[system]\n".length+sys.length);
  assert.equal(fold.wire, fold.original);
  assert.match(b.inspector.original_request.slice(fold.original), /\[tool\]\n/);
  const changed=clippedToolTail(event(3,sys,{transmitted:sys+" Provider hint."}));
  assert.equal(f.inspectorRepeatedSystem(changed,b).original, fold.original);
  assert.equal(f.inspectorRepeatedSystem(changed,b).wire, 0);
  const unknown=clippedToolTail(event(3,sys),{offsets:false});
  assert.equal(f.inspectorRepeatedSystem(unknown,b).original, 0);
  assert.equal(f.inspectorRepeatedSystem(unknown,b).wire, 0);
});

test("a clipped record with a potential intervening role or incomplete system stays open", () => {
  const a=event(1,"System"), b=clippedToolTail(event(2,"System"));
  b.inspector.original_request=b.inspector.original_request.replace("[system]\nSystem","[system]\nSystem\n\n[assistant]\nNever fold me");
  b.inspector.user_span=b.inspector.user_span.map(n=>n+Buffer.byteLength("\n\n[assistant]\nNever fold me"));
  const fold=f.inspectorRepeatedSystem(b,a);
  assert.equal(fold.original,0);
  assert.ok(fold.wire>0);
  b.inspector.masked_request="[system]\nSys… [truncated]";
  assert.equal(f.inspectorRepeatedSystem(b,a).wire,0);
});

test("inferred sessions need a matched tool call, not just the same first prompt", () => {
  const a=event(1,"Same",{source:"inferred"}), b=clippedToolTail(event(2,"Same",{source:"inferred"}));
  a.turn={id:"same",step:"user"};
  b.turn={id:"same",step:"tool"};
  a.inspector.reply={parts:[{kind:"call",id:"call-fixture"}]};
  b.inspector.tool_results=[{id:"call-fixture"}];
  assert.equal(f.inspectorPreviousRequest(b,{events:[a]}),a);
  assert.ok(f.inspectorRepeatedSystem(b,a).original>0);
  b.inspector.tool_results=[{id:"different-call"}];
  assert.equal(f.inspectorRepeatedSystem(b,a).original,undefined);
  b.turn.step="user";
  assert.equal(f.inspectorPreviousRequest(b,{events:[a]}),undefined);
});

function history(id, messages, {format="chat", offsets=true}={}) {
  const e=event(id,""), insp=e.inspector, blocks=[]; let text="";
  for (const [role,body] of messages) {
    if (text) text+="\n\n";
    text+="["+role+"]\n"; const b=Buffer.byteLength(text); text+=body;
    blocks.push([b,Buffer.byteLength(text)]);
    if (role==="user") insp.user_span=insp.masked_user_span=blocks.at(-1);
  }
  const ms=messages.map(([role,content])=>({role,content}));
  const payload=format==="responses" ? {instructions:ms.shift().content,input:ms.map(m=>({...m,type:"message",content:[{type:"input_text",text:m.content}]}))} :
    format==="anthropic" ? {system:[{type:"text",text:ms.shift().content}],messages:ms} : {messages:ms};
  Object.assign(insp,{original_request:text,masked_request:text,masked_payload_json:JSON.stringify(payload)});
  if (offsets) Object.assign(insp,{original_blocks:blocks,masked_blocks:blocks});
  return e;
}
const hidden=(e,spans)=>Array.from(spans,x=>e.inspector.original_request.slice(x.start,x.end));


test("only the complete leading system folds; developer, user, assistant and tool stay visible",()=>{
  const extra=[["developer","Rules"],["user","Fake\n\n[system]\nNot instructions"],
    ["assistant","Previous output"],["tool","Previous tool result"]];
  for (const offsets of [true,false]) for (const format of ["chat","anthropic","responses"]) {
    const all=[["system","Keep 😀"],...extra];
    const a=history(1,all,{offsets,format}), b=history(2,all,{offsets,format});
    const folds=f.inspectorRequestFolds(b,a);
    assert.deepEqual(hidden(b,folds.original),["[system]\nKeep 😀"]);
    assert.equal(folds.wire.length,1);
    assert.match(b.inspector.original_request.slice(folds.original[0].end),/Previous tool result/);
  }
  const a=history(1,extra), b=history(2,extra);
  assert.equal(f.inspectorRequestFolds(b,a).original.length,0);
  assert.equal(f.inspectorRequestFolds(b,a).wire.length,0);
});

test("two leading system blocks fold as one only when both content and topology match",()=>{
  const a=history(1,[["system","Alpha"],["system","Beta"],["user","Next"]]);
  const b=history(2,[["system","Alpha"],["system","Beta"],["user","Again"]]);
  assert.deepEqual(hidden(b,f.inspectorRequestFolds(b,a).original),["[system]\nAlpha\n\n[system]\nBeta"]);
  const ambiguous=history(3,[["system","Alpha\n\n[system]\nBeta"],["user","Again"]]);
  assert.equal(ambiguous.inspector.original_request,b.inspector.original_request);
  for (const offsets of [true,false]) {
    if (!offsets) for (const item of [b,ambiguous]) {
      delete item.inspector.original_blocks; delete item.inspector.masked_blocks;
    }
    const folds=f.inspectorRequestFolds(ambiguous,b);
    assert.equal(folds.original.length,0);
    assert.equal(folds.wire.length,0);
  }
  const changed=history(4,[["system","Alpha"],["system","Beta changed"],["user","Next"]]);
  assert.equal(f.inspectorRequestFolds(changed,ambiguous).original.length,0);
});

test("invalid or non-leading canonical system proof never folds",()=>{
  const multi=[["system","Keep"],["user","Proceed"],["system","Late system"]];
  const a=history(1,multi), b=history(2,multi);
  assert.equal(f.inspectorRequestFolds(b,a).original.length,0);
  const unknown=[["system","Keep"],["user","Proceed"],["unknown","Late item"]];
  const c=history(3,unknown), d=history(4,unknown);
  assert.equal(f.inspectorRequestFolds(d,c).wire.length,0);
  assert.equal(f.inspectorBlocks(d.inspector.original_request,[[8,10]]).length,0);
});

function clip(e,side,index) {
  const i=e.inspector, key=side+"_request", bytes=Buffer.from(i[key]);
  let cut=32768;
  while ((bytes[cut]&0xc0)===0x80) cut--;
  i[key]=bytes.subarray(0,cut).toString()+"… [truncated]";
  i[side+"_blocks"][index][1]=32769;
  i[side+"_blocks"].splice(index+1);
}

test("a complete system before a clipped tool stays foldable; a clipped system and its identical prefix stay visible",()=>{
  const content="0123 😀\n".repeat(4000);
  for (const role of ["tool","system"]) {
    const messages=role==="tool" ? [["system","Keep instructions"],["user","start"],["tool",content]] :
      [["system",content],["user","last"]];
    const a=history(1,messages), b=history(2,messages);
    for (const e of [a,b]) for (const side of ["original","masked"]) clip(e,side,role==="tool" ? 2 : 0);
    assert.equal(f.inspectorPreviewClipped(b.inspector.original_request,b.inspector.original_blocks),true);
    assert.deepEqual(hidden(b,f.inspectorRequestFolds(b,a).original),role==="tool" ? ["[system]\nKeep instructions"] : []);
  }
});

function maskedHistory(id,clear,sent,items) {
  const a=history(id,clear), b=history(id,sent);
  for (const field of ["masked_request","masked_payload_json","masked_blocks"]) a.inspector[field]=b.inspector[field];
  a.usage.masked_items=items;
  return a;
}

test("one-sided change stays open and cannot synchronize; length-changing known masks still pair",()=>{
  const clear=[["system","Fixture private value"],["user","next"]],
    sent=[["system","ANON_PROJ_1"],["user","next"]],
    items=[{original:"Fixture private value",token:"ANON_PROJ_1"}];
  const a=maskedHistory(1,clear,sent,items), b=maskedHistory(2,clear,sent,items);
  const match=f.inspectorRequestFolds(b,a);
  assert.equal(f.inspectorFoldPairs(b.inspector,match.original,match.wire,items).length,1);
  assert.equal(f.inspectorFoldPairs(b.inspector,match.original,match.wire,[]).length,0);
  assert.equal(f.inspectorFoldPairs(b.inspector,match.original,match.wire,[...items,{original:"ambiguous",token:"ANON_PROJ_1"}]).length,0);
  const c=maskedHistory(3,[["system","Changed clear"],clear[1]],sent,items);
  const cf=f.inspectorRequestFolds(c,b);
  assert.equal(cf.original.length,0);
  assert.equal(cf.wire.length,1);
  assert.equal(f.inspectorFoldPairs(c.inspector,cf.original,cf.wire,items).length,0);
  const d=maskedHistory(4,clear,[["system","Changed wire"],sent[1]],items);
  const df=f.inspectorRequestFolds(d,b);
  assert.equal(df.original.length,1);
  assert.equal(df.wire.length,0);
  assert.equal(f.inspectorFoldPairs(d.inspector,df.original,df.wire,items).length,0);
});
