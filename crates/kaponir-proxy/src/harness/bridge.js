"use strict";
let resume, output;
// Only fixed categories cross the bridge. Exception text can contain input.
function failed(err) {
    const message = err?.message;
    if (message === "out of memory") return "memory";
    if (message === "stack overflow") return "stack";
    if (typeof message === "string" && (/ capacity( exceeded)?$/.test(message)
        || message === "too many private intervals")) return "capacity";
    return "runtime";
}
function start(raw){
    const {events,cuts,mode,deepseek}=JSON.parse(raw);
    // URLs, actual model selection, credentials and authorization stay in Rust.
    function send(body) {
        output={request:{messages:body.messages, max_tokens:body.max_tokens}};
        return new Promise(resolve=>{resume=resolve;});
    }
    require("index.cjs").analyze(events,{mode,cuts,provider:deepseek?'ds':'terra',send})
      .then(({masks,review,incomplete,blocked})=>{
          output=blocked ? {error:blocked === "review-format" ? "review_format" : "unsafe"}
                         : {result:{masks,review,incomplete}};
      },err=>{ output={error:failed(err)}; });
}
function answer(raw){
    const next=resume;
    resume=undefined;
    next(JSON.parse(raw));
}
function poll(){
    const result=output;
    output=undefined;
    return JSON.stringify(result);
}
