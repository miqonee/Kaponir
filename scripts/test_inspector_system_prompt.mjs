import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

const path = "../crates/kaponir-proxy/assets/";
const asset = name => readFile(new URL(path + name, import.meta.url), "utf8");
const [panel, sessions] = await Promise.all([asset("panel.js"), asset("sessions.js")]);
const extract = (source, start, end) => source.slice(source.indexOf("function " + start), source.indexOf("function " + end));
const f = vm.runInNewContext(extract(sessions, "sessionMaskRanges", "sessionReplyRanges") +
  extract(panel, "inspectorSystemPrefix", "inspectorComparison") +
  "\n({inspectorSystemPrefix,inspectorPreviousRequest,inspectorRepeatedSystem})");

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
  assert.equal(f.inspectorRepeatedSystem(b,a).wire,undefined);
  b.inspector.masked_payload_json=a.inspector.masked_payload_json;
  b.inspector.masked_request+="… [truncated]";
  assert.equal(f.inspectorRepeatedSystem(b,a).wire,undefined);
  b.inspector.masked_request=a.inspector.masked_request;
  b.inspector.masked_payload_json=JSON.stringify({messages:[
    {role:"system",content:"Same prompt"},{role:"user",content:"Question"},{role:"system",content:"Another system prompt"},
  ]});
  assert.equal(f.inspectorRepeatedSystem(b,a).wire,undefined);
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
