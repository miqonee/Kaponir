import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

const asset = await readFile(new URL("../crates/kaponir-proxy/assets/review.js", import.meta.url), "utf8");
const source = asset.slice(asset.indexOf("function lockReviewResults("), asset.indexOf("function localizeReviewKinds("));

function harness(started=true) {
  const elements = new Map();
  const element = (selector) => {
    if (selector === "#review-result .review-load-error") return elements.get("#review-result")?.querySelector(".review-load-error");
    if (!elements.has(selector)) elements.set(selector, {
      inert: false, attrs: new Map(), children: [],
      replaceChildren(...nodes) { this.children=nodes; },
      contains() { return false; },
      setAttribute(name, value) { this.attrs.set(name, value); },
      querySelector(name) { return this.children.find(x => x.class === name.slice(1)); },
      querySelectorAll(selector) { return this.children.filter(x => x.type === "checkbox"); },
      append(child) {
        child.remove = () => { this.children = this.children.filter(x => x !== child); };
        this.children.push(child);
      },
    });
    return elements.get(selector);
  };
  const row = {type: "checkbox", disabled: false};
  element("#review-list").children.push(row);
  element("#review-result").append({class: "saved-feedback"});
  const data = {items:[{key:"detector:1"}], jobs:[], offset:0, limit:50, total:1};
  element("#review-size").value="50";
  const signature=JSON.stringify({status:"pending",snapshot:null,offset:0,limit:"50"});
  const state = {request:0, offset:0, selected:new Map(), data:started?data:null, signature:started?signature:null, busy:false};
  const calls = [];
  const requests = [];
  const loadReview = vm.runInNewContext(source + "\nloadReview", {
    $: element, URLSearchParams, clearTimeout,
    document: {querySelectorAll: () => [], activeElement: null},
    ReviewUI: state, captureVersion:0, syncCapturePreference(){},
    reviewFilters: () => ({status:"pending"}),
    location:{hash:"#review"}, I18N:{language:"ru"}, skeleton:()=>({}), disposeReviewRows(){},
    panelRead(url) {
      calls.push(url);
      return new Promise((resolve, reject) => requests.push({resolve, reject}));
    },
    renderReview() { row.disabled = false; },
    tr: text=>text,
    reviewError: (err) => err,
    workButton: (text, click) => ({text, click}),
    h: (_tag, props, ...parts) => ({...props, parts}),
  });
  return {data,state,row,requests,element,loadReview,calls};
}

test("failed GET leaves old rows inspectable and keeps saved feedback; retry is GET only", async () => {
  const {data,row,requests,element,loadReview,calls} = harness();
  const list = element("#review-list"), result = element("#review-result");
  const loading = loadReview();
  assert.equal(list.inert, true);
  requests[0].reject(new Error("request failed"));
  await loading;
  assert.equal(list.inert, false);
  assert.equal(list.attrs.get("aria-busy"), "false");
  assert.equal(row.disabled, true);
  assert.equal(element("#review-quick-actions").inert, true);
  assert.equal(element("#finding-detail").inert, true);
  assert.ok(result.querySelector(".saved-feedback"));
  const error = result.querySelector(".review-load-error");
  const retried = error.parts.at(-1).click();
  assert.ok(calls.every(url => url.startsWith("/api/v1/ui/review?")));
  requests[1].resolve(data);
  await retried;
  assert.equal(element("#finding-detail").inert, false);
  assert.equal(element("#review-quick-actions").inert, false);
  assert.equal(row.disabled, false);
});

test("late failure does not unlock or replace a newer request", async () => {
  const {data, requests, element, loadReview} = harness();
  const a = loadReview();
  const b = loadReview();
  requests[0].reject(new Error("stale"));
  await a;
  assert.equal(element("#review-list").inert, true);
  assert.equal(element("#review-list").attrs.get("aria-busy"), "true");
  assert.equal(element("#review-result").querySelector(".review-load-error"), undefined);
  requests[1].resolve(data);
  await b;
  assert.equal(element("#review-list").inert, false);
});

test("initial loading and failed first request do not render an empty state",async()=>{
  const {loadReview,requests,state,element}=harness(false);
  const get=loadReview();
  assert.equal(element("#review-load-state").textContent,"Загружаем находки…");
  requests[0].reject(new Error("offline")); await get;
  assert.equal(state.data,null);
  assert.equal(element("#review-load-state").textContent,"Не удалось загрузить находки.");
});

test("unchanged background refresh keeps the displayed result and leaves actions accessible", async () => {
  const {data, element, state, loadReview, requests} = harness();
  state.renderedLanguage = "ru";
  const refresh = loadReview({background:true});
  assert.equal(element("#review-list").inert, false);
  requests[0].resolve(structuredClone(data));
  assert.equal(await refresh, data);
  assert.equal(state.data, data);
  assert.equal(element("#review-list").attrs.get("aria-busy"), "false");
});

test("navigation shares identical reads and aborts superseded filters without deleting a newer read", async () => {
  const app = await readFile(new URL("../crates/kaponir-proxy/assets/app.js", import.meta.url), "utf8");
  const calls = [];
  const {panelRead, cancelPanelRead} = vm.runInNewContext(
    app.slice(app.indexOf("const panelReads ="),app.indexOf("async function api(")) + "\n({panelRead,cancelPanelRead})", {
      AbortController,
      api(path, {signal}) {
        return new Promise((resolve,reject) => {
          calls.push({path,signal,resolve});
          signal.addEventListener("abort", () => reject(signal.reason));
        });
      }
    });
  const a = panelRead("/review?q=a","review");
  assert.equal(a,panelRead("/review?q=a","review"));
  const b = panelRead("/review?q=b","review");
  await assert.rejects(a, {name:"AbortError"});
  assert.equal(b,panelRead("/review?q=b","review"));
  assert.equal(calls.length,2);
  cancelPanelRead("review");
  await assert.rejects(b, {name:"AbortError"});
});

test("the finding card distinguishes a reviewed type from an extraction guess", () => {
  const labels = asset.slice(asset.indexOf("function categoryStage("), asset.indexOf("function detectorReason("));
  const stageText = vm.runInNewContext(labels + "\nstageText", {
    kindLabel: kind => kind, tr: (text, args) => text.replace("{{0}}", args?.[0]),
  });
  const item = {categorization_state:"not_run", kind:"PATH"};
  const confirmed = "Тип определён при пересмотре · PROJ";
  for (const action of ["mask", "keep"]) {
    assert.equal(stageText({...item, recommendation:{state:"succeeded", kind:"PROJ", action}}), confirmed);
  }
  assert.equal(stageText({...item, recommendation:{state:"needs_review", kind:"PROJ", reason:"configured_categorizer"}}), confirmed);
  for (const recommendation of [undefined, {state:"failed"}, {state:"stale", kind:"PROJ"},
    {state:"needs_review", reason:"type_format_conflict"}, {state:"succeeded", kind:"PATH", verdict_only:true}]) {
    assert.equal(stageText({...item, recommendation}), "Тип не подтверждён");
  }
  assert.equal(stageText({categorization_state:"failed"}), "Категоризация завершилась ошибкой");
  assert.equal(stageText({classification_confidence:0.9}), "Тип проверен категоризацией");
});

test("job and finding links load fresh traffic without painting hidden tabs or reopening cancelled sessions", async () => {
  const panel = await readFile(new URL("../crates/kaponir-proxy/assets/dashboard.js", import.meta.url), "utf8");
  const calls = [], opened = [];
  const ctx = {
    dashboard:null, dashboardRequest:0, trafficVersion:0, initialInfo:true,
    $:()=>({hidden:true}), tr:text=>text, time:()=>"", setConnected(){},
    panelRead:()=>new Promise((resolve,reject)=>calls.push({resolve,reject})),
    openSession:event=>opened.push([event.id,ctx.dashboard.traffic.events[0].id]),
    renderDashboard:()=>assert.fail("hidden dashboard rendered"),
  };
  const {openLinkedSession,loadDashboard} = vm.runInNewContext(
    panel.slice(panel.indexOf("async function openLinkedSession("),panel.indexOf('for (const id of ["overview-refresh"')) +
    "\n({openLinkedSession,loadDashboard})", ctx);
  const background = loadDashboard();
  calls[0].resolve({traffic:{events:[]}});
  await background;
  assert.equal(ctx.dashboard,null);
  const first = openLinkedSession({id:1});
  const second = openLinkedSession({id:2});
  calls[2].resolve({traffic:{events:[{id:2}]}});
  await second;
  calls[1].resolve({traffic:{events:[{id:1}]}});
  await first;
  const cancelled = openLinkedSession({id:3});
  calls[3].reject({name:"AbortError"});
  await cancelled;
  assert.deepEqual(opened,[[2,2]]);
  assert.equal(ctx.trafficVersion,1);
});
