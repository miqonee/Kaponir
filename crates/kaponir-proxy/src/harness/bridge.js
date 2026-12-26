"use strict";
let resume, output;
function start(raw){
    const {events,cuts,mode,deepseek}=JSON.parse(raw);
    // URLs, actual model selection, credentials and authorization stay in Rust.
    function send(body) {
        output={request:{messages:body.messages, max_tokens:body.max_tokens}};
        return new Promise(resolve=>{resume=resolve;});
    }
    require("index.cjs").analyze(events,{mode,cuts,provider:deepseek?'ds':'terra',send})
      .then(({masks,review,incomplete,blocked})=>{
          output=blocked ? {error:'unsafe'} : {result:{masks,review,incomplete}};
      },()=>{ output={error:'invalid'}; });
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
