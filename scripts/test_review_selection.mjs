
import assert from "node:assert/strict";
import {readFile} from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

const asset=await readFile(new URL("../crates/kaponir-proxy/assets/review.js",import.meta.url),"utf8");
const source=asset.slice(asset.indexOf("function reviewMembers("),asset.indexOf("function findingSource("));
function harness() {
  const state={snapshot:null,selected:new Map(),excluded:new Set(),resolvedPicks:new Map()};
  return {state,...vm.runInNewContext(source+"\n({explicitReviewMembership,reviewPick,updateReviewPick,reconcileReviewPick,pickedCount,selectedPayload})",
    {ReviewUI:state,defaultDirectory:()=>null})};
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

