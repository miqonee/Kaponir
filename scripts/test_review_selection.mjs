import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

const asset=await readFile(new URL("../crates/kaponir-proxy/assets/review.js",import.meta.url),"utf8");
const source=asset.slice(asset.indexOf("function clearPicking("),asset.indexOf("function findingSource("));
function harness(mocks={}) {
  const state={data:{total:2},request:1,selectionVersion:1,stale:false,snapshot:null,
    selected:new Map(),excluded:new Set(),resolvedPicks:new Map()};
  return {state,...vm.runInNewContext(source+"\n({explicitReviewMembership,reviewPick,updateReviewPick,reconcileReviewPick,pickedCount,selectedPayload,selectAllByFilter})",
    {ReviewUI:state,location:{hash:"#review"},defaultDirectory:()=>null,...mocks})};
}

const original={key:"a",occurrence_keys:["a","b"]};
const live={key:"c",occurrence_keys:["c","a","b","backdated"],selection_groups:{a:{size:2,ids:["a","b"]}}};
const other={key:"x",selection_groups:{x:{size:1,ids:["x"]}}};

test("explicit choices stay frozen on refresh; a card decision removes the old representative",async()=>{
  const h=harness(), owners=h.explicitReviewMembership();
  h.updateReviewPick(original,true,owners);
  h.updateReviewPick(other,true,owners);
  assert.equal(h.reviewPick(live,owners).partial,true);
  h.updateReviewPick(live,true,owners);
  assert.equal(JSON.stringify(await h.selectedPayload(undefined,true)),JSON.stringify({keys:["a","b","x"]}));
  h.reconcileReviewPick(live,["c","a","b","backdated"],null);
  assert.equal(h.pickedCount(),1);
  assert.equal(JSON.stringify(await h.selectedPayload(undefined,true)),JSON.stringify({keys:["x"]}));
});
test("all-filter snapshot tracks the same two original groups after a representative change",async()=>{
  const h=harness();
  const pinned=h.state.snapshot={snapshot:"pinned",total:2};
  const owners=h.explicitReviewMembership();
  const newcomer={key:"only-new",selection_groups:{}};
  h.updateReviewPick(newcomer,false,owners);
  assert.equal(h.pickedCount(),2);
  assert.equal(h.reviewPick(newcomer,owners).enabled,false);
  h.reconcileReviewPick(live,["a","c"],pinned);
  assert.equal(h.pickedCount(),2,"one member of the selected group still remains");
  assert.equal(h.reviewPick(live,owners).selected,1);
  h.reconcileReviewPick(live,["b"],pinned);
  assert.equal(h.pickedCount(),1);
  assert.equal(JSON.stringify(await h.selectedPayload()),JSON.stringify({snapshot:"pinned",excluded:["a"]}));
});


function delayedSelectAll() {
  const {promise,resolve,reject}=Promise.withResolvers();
  const calls=[];
  let reloads=0;
  const h=harness({
    api(url,options) { calls.push({url,options}); return promise; },
    reviewFilters:()=>({status:"pending",snapshot:"browsed-membership"}),
    loadReview:async()=>{ reloads++; },
  });
  h.state.selected.set(original.key,original);
  return {h,calls,resolve,reject,reloads:()=>reloads};
}

for (const [name, invalidate] of [
  ["a refresh starts", state=>{state.request++;}],
  ["the filter changes", state=>{state.selectionVersion++;}],
  ["the list has become stale", state=>{state.stale=true;}],
  ["an already-running refresh replaces the list", state=>{state.data={...state.data};}],
]) {
  test("an obsolete Select All reply changes nothing when "+name, async()=>{
    const task=delayedSelectAll();
    const done=task.h.selectAllByFilter();
    assert.equal(task.calls.length,1);
    invalidate(task.h.state);
    task.resolve({snapshot:"obsolete",total:2});
    await done;
    assert.equal(task.h.state.snapshot,null);
    assert.equal(task.h.state.selected.get(original.key),original);
    assert.equal(task.reloads(),0);
  });
}

test("a current Select All reply uses exactly the server snapshot and reloads once",async()=>{
  const task=delayedSelectAll();
  const done=task.h.selectAllByFilter();
  assert.equal(task.calls[0].options.body.snapshot,"browsed-membership");
  const snapshot={snapshot:"current",total:2};
  task.resolve(snapshot);
  await done;
  assert.equal(task.h.state.snapshot,snapshot);
  assert.equal(task.h.pickedCount(),2);
  assert.equal(task.reloads(),1);
});

test("an error from an obsolete Select All request does not interrupt the current page",async()=>{
  const task=delayedSelectAll();
  const done=task.h.selectAllByFilter();
  task.h.state.request++;
  task.reject(new Error("old response failed"));
  await done;
  assert.equal(task.h.pickedCount(),1);
  assert.equal(task.reloads(),0);
});

test("folder summaries retain exact records without assigning a prefix",async()=>{
  const h=harness();
  const item={key:"a",occurrence_keys:["a","a2","b","c"],
    folder_group:{parent:"/home/zoe/prj/",files:3,targets:["a","b","c"]}};
  h.updateReviewPick(item,true,h.explicitReviewMembership());
  assert.equal(JSON.stringify(await h.selectedPayload()),JSON.stringify({keys:["a","b","c"]}));
  assert.equal(JSON.stringify(await h.selectedPayload(null,true)),JSON.stringify({keys:["a","a2","b","c"]}));
});
