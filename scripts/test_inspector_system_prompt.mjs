import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

const path = "../crates/kaponir-proxy/assets/";
const asset = name => readFile(new URL(path + name, import.meta.url), "utf8");
const [panel, sessions, app] = await Promise.all([asset("panel.js"), asset("sessions.js"), asset("app.js")]);
const extract = (source, start, end) => source.slice(source.indexOf("function " + start), source.indexOf("function " + end));
const f = vm.runInNewContext(extract(sessions, "sessionMaskRanges", "sessionReplyRanges") +
  extract(app, "byteMap", "candidateMark") +
  extract(panel, "inspectorStoredSystemEnd", "inspectorComparison") +
  "\n({inspectorStoredSystemEnd,inspectorSystemPrefix,inspectorPreviousRequest,inspectorRepeatedSystem,inspectorRequestFolds,inspectorBlocks})",{TextEncoder});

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

test("repeated typed history in the original, current input visible, all protocols and legacy",()=>{
  const messages=[["system","Keep 😀"],["developer","Rules"],["user","first\n\n[system]\nNot instructions"],["assistant","previous answer"]];
  for(const offsets of [true,false]) for(const format of ["responses","chat","anthropic"]) {
    const a=history(1,messages,{format,offsets}), b=history(2,[...messages,["user","New question"]],{format,offsets});
    const folds=hidden(b,f.inspectorRequestFolds(b,a).original).join("\n");
    assert.match(folds,/previous answer/); assert.match(folds,/Not instructions/); assert.doesNotMatch(folds,/New question/);
  }
});
test("only identical complete lines in the changed original user block are folded",()=>{
  const header="Synthetic instructions 😀, включая кириллицу.\r\n".repeat(5), fake='<background-result kind="shell">fixture</background-result>';
  const a=history(1,[["user",header+"Change A\n"+fake]]);
  const b=history(2,[["user",header+"Change B\n"+fake]]);
  assert.deepEqual(hidden(b,f.inspectorRequestFolds(b,a).original),[header]);
  b.inspector.original_blocks=undefined; a.inspector.original_blocks=undefined;
  b.inspector.masked_request="different wire"; a.inspector.masked_request="previous wire";
  assert.deepEqual(hidden(b,f.inspectorRequestFolds(b,a).original),[header]);
  b.inspector.user_span=null;
  assert.deepEqual(hidden(b,f.inspectorRequestFolds(b,a).original),[]);
});
test("original does not inherit a masked-only match, nor a changed mid-line",()=>{
  const a=history(1,[["user","prefix "+"q".repeat(101)+"A"]]);
  const b=history(2,[["user","prefix "+"q".repeat(101)+"B"]]);
  b.inspector.masked_request=a.inspector.masked_request;
  assert.deepEqual(hidden(b,f.inspectorRequestFolds(b,a).original),[]);
  assert.equal(f.inspectorRequestFolds(b,a).wire.length,1);
});
test("unmatched inferred context stays open; invalid source offsets cannot invent blocks",()=>{
  const a=history(1,[["user","界"],["assistant","reply"]]), b=history(2,[["user","界"],["assistant","reply"]]);
  a.session_source=b.session_source="inferred";
  assert.equal(f.inspectorRequestFolds(b,a).original,undefined);
  assert.equal(f.inspectorBlocks(a.inspector.original_request,[[7,8]]).length,0);
});
test("clipped block: only complete, equal lines inside retained bytes fold",()=>{
  const prefix="😀 fixture line\n".repeat(12);
  const a=history(1,[["user",prefix+"a very long line"]]), b=history(2,[["user",prefix+"a very long line"]]);
  for(const e of [a,b]) {
    const i=e.inspector;
    const pad="x".repeat(32766-Buffer.byteLength(i.original_request));
    const full=i.original_request+pad+"😀"+"more";
    const cut=Buffer.from(full).subarray(0,32766).toString();
    i.original_request=cut+"… [truncated]"; i.original_blocks[0][1]=32769;
  }
  assert.deepEqual(hidden(b,f.inspectorRequestFolds(b,a).original),[prefix]);
});


test("edited middle leaves both exact multiline borders collapsible, not the changed line",()=>{
  const top="policy line with exact words ".repeat(5)+"\n", tail="end of policy ".repeat(15);
  const a=history(1,[["user",top+"old line\n"+tail]]);
  const b=history(2,[["user",top+"new line\n"+tail]]);
  assert.deepEqual(hidden(b,f.inspectorRequestFolds(b,a).original),[top,tail]);
  a.session_id="different"; assert.equal(f.inspectorRequestFolds(b,a).original,undefined);
});
