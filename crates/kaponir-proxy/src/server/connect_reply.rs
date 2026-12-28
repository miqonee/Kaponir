//! Wire formats for local Connect replies. No provider, session or tool state.
use super::Api;
use crate::sse;
use axum::{
    Json,
    http::{HeaderValue, header},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Responses has already been normalized to messages here. Tool definitions
/// are common in agents, but a mandatory tool call cannot take a text reply.
pub(super) fn last_user(body: &Value, api: Api) -> Option<&str> {
    let optional = |v: &Value| v.is_null() || matches!(v.as_str(), Some("auto" | "none"));
    let choice = &body["tool_choice"];
    if body["model"].as_str()?.is_empty()
        || body.get("stream").is_some_and(|s| !s.is_boolean())
        || !body["previous_response_id"].is_null()
        || !body["conversation"].is_null()
        || !optional(&body["function_call"])
        || !(optional(choice)
            || (api == Api::Anthropic && matches!(choice["type"].as_str(), Some("auto" | "none"))))
        || ["attachments", "audio", "tool_calls", "tool_call_id"]
            .iter()
            .any(|k| body.get(*k).is_some())
    {
        return None;
    }
    let last = body["messages"].as_array()?.last()?;
    // Allow only message metadata. Never skip a later turn or extract a
    // command from one part of a mixed user/tool result.
    if last["role"] != "user"
        || !last.as_object()?.iter().all(|(k, v)| match k.as_str() {
            "role" | "content" => true,
            "type" => v == "message",
            "name" => api == Api::OpenAi && v.is_string(),
            "_item_id" => api == Api::Responses && v.is_string(),
            "_status" => api == Api::Responses && v == "completed",
            "_phase" => api == Api::Responses && v.is_null(),
            _ => false,
        })
    {
        return None;
    }
    let content = &last["content"];
    if let Some(text) = content.as_str() {
        return Some(text);
    }
    let [part] = content.as_array()?.as_slice() else {
        return None;
    };
    if part["type"] != "text"
        || !part.as_object()?.keys().all(|k| {
            matches!(k.as_str(), "type" | "text") || (k == "cache_control" && api == Api::Anthropic)
        })
    {
        return None;
    }
    part["text"].as_str()
}

pub(super) fn reply(api: Api, body: &Value, help: &str) -> Response {
    // IDs distinguish local turns only. They never grant continuation or
    // enter the cache of IDs issued by a Responses provider.
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let now = crate::traffic::now_ms();
    let id = format!("{now:x}_{:x}", NEXT.fetch_add(1, Relaxed));
    let mut response = match api {
        Api::OpenAi => chat(body, help, &id, now / 1000),
        Api::Anthropic => messages(body, help, &id),
        Api::Responses => responses(body, help, &id, now / 1000),
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn stream(api: Api, frames: impl IntoIterator<Item = Value>) -> Response {
    let mut data = String::new();
    for (i, mut frame) in frames.into_iter().enumerate() {
        if api == Api::Responses {
            frame["sequence_number"] = json!(i);
        }
        data.push_str(&sse::encode(frame["type"].as_str(), &frame.to_string()));
    }
    if api == Api::OpenAi {
        data.push_str(&sse::encode(None, "[DONE]"));
    }
    ([(header::CONTENT_TYPE, "text/event-stream")], data).into_response()
}

fn chat(body: &Value, help: &str, id: &str, created: u64) -> Response {
    let mut reply = json!({
        "id":format!("chatcmpl-kaponir-connect-{id}"),"model":body["model"],"created":created
    });
    let usage = json!({"prompt_tokens":0,"completion_tokens":0,"total_tokens":0});
    if body["stream"] != true {
        reply["object"] = json!("chat.completion");
        reply["choices"] = json!([{"index":0,"message":{"role":"assistant","content":help},"finish_reason":"stop"}]);
        reply["usage"] = usage;
        return Json(reply).into_response();
    }
    reply["object"] = json!("chat.completion.chunk");
    let include_usage = body["stream_options"]["include_usage"] == true;
    if include_usage {
        reply["usage"] = Value::Null;
    }
    reply["choices"] =
        json!([{"index":0,"delta":{"role":"assistant","content":help},"finish_reason":null}]);
    let mut frames = vec![reply.clone()];
    reply["choices"] = json!([{"index":0,"delta":{},"finish_reason":"stop"}]);
    frames.push(reply.clone());
    if include_usage {
        reply["choices"] = json!([]);
        reply["usage"] = usage;
        frames.push(reply);
    }
    stream(Api::OpenAi, frames)
}

fn messages(body: &Value, help: &str, id: &str) -> Response {
    let mut message = json!({
        "id":format!("msg_kpn_{id}"),"type":"message","role":"assistant","model":body["model"],
        "content":[],"stop_reason":null,"stop_sequence":null,
        "usage":{"input_tokens":0,"output_tokens":0}
    });
    if body["stream"] != true {
        message["content"] = json!([{"type":"text","text":help}]);
        message["stop_reason"] = json!("end_turn");
        return Json(message).into_response();
    }
    stream(
        Api::Anthropic,
        [
            json!({"type":"message_start","message":message}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":help}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":0}}),
            json!({"type":"message_stop"}),
        ],
    )
}

fn responses(body: &Value, help: &str, id: &str, created: u64) -> Response {
    let item_id = format!("msg_k_{id}");
    let mut response = json!({
        "id":format!("resp_kpn_{id}"),"object":"response","created_at":created,
        "model":body["model"],"store":false,"previous_response_id":null,
        "status":"in_progress","completed_at":null,"output":[],"usage":null,
        "error":null,"incomplete_details":null,"instructions":null,"metadata":{},
        "parallel_tool_calls":false,"tools":[],"tool_choice":"none",
        "text":{"format":{"type":"text"}},"temperature":null,"top_p":null
    });
    let mut item = json!({
        "id":item_id,"type":"message","role":"assistant","status":"in_progress","content":[]
    });
    let mut part = json!({"type":"output_text","text":"","annotations":[],"logprobs":[]});
    let mut events = Vec::new();
    if body["stream"] == true {
        events.extend([
            json!({"type":"response.created","response":response}),
            json!({"type":"response.in_progress","response":response}),
            json!({"type":"response.output_item.added","output_index":0,"item":item}),
            json!({"type":"response.content_part.added","output_index":0,"item_id":item_id,
                "content_index":0,"part":part}),
            json!({"type":"response.output_text.delta","output_index":0,"item_id":item_id,
                "content_index":0,"delta":help,"logprobs":[]}),
            json!({"type":"response.output_text.done","output_index":0,"item_id":item_id,
                "content_index":0,"text":help,"logprobs":[]}),
        ]);
    }

    part["text"] = json!(help);
    item["status"] = json!("completed");
    item["content"] = json!([part]);
    response["status"] = json!("completed");
    response["completed_at"] = json!(created);
    response["output"] = json!([item]);
    response["usage"] = json!({
        "input_tokens":0,"input_tokens_details":{"cached_tokens":0},
        "output_tokens":0,"output_tokens_details":{"reasoning_tokens":0},"total_tokens":0
    });
    if body["stream"] != true {
        return Json(response).into_response();
    }
    events.extend([
        json!({"type":"response.content_part.done","output_index":0,"item_id":item_id,
            "content_index":0,"part":part}),
        json!({"type":"response.output_item.done","output_index":0,"item":item}),
        json!({"type":"response.completed","response":response}),
    ]);
    stream(Api::Responses, events)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_single_user_text_can_open_the_wizard() {
        let user = json!({"role":"user","content":"help"});
        let mut body = json!({"model":"m","messages":[user],"tools":[{"type":"function"}]});
        assert_eq!(last_user(&body, Api::OpenAi), Some("help"));
        body["tool_choice"] = json!("required");
        assert_eq!(last_user(&body, Api::OpenAi), None);
        body["tool_choice"] = json!({"type":"tool","name":"call"});
        assert_eq!(last_user(&body, Api::Anthropic), None);
        body["tool_choice"] = json!({"type":"auto"});
        let text = json!({"type":"text","text":"help","cache_control":{"type":"ephemeral"}});
        body["messages"][0]["content"] = json!([text]);
        assert_eq!(last_user(&body, Api::Anthropic), Some("help"));
        for last in [
            json!({"role":"tool","content":"help"}),
            json!({"role":"user","type":"tool_result","content":"help"}),
            json!({"role":"user","content":[text,{"type":"tool_result"}]}),
            json!({"role":"user","content":[text,text]}),
            json!({"role":"user","content":[{"type":"text","text":"help","image_url":"url"}]}),
            json!({"role":"user","content":"help","attachments":[]}),
            json!({"role":"user","content":"help","tool_call_id":"t"}),
            json!({"role":"user","content":"help","audio":null}),
            json!({"role":"user","content":"help","function_call":{}}),
        ] {
            body["messages"] = json!([user, last]);
            assert_eq!(last_user(&body, Api::Anthropic), None);
        }
    }

    #[test]
    fn only_complete_normalized_user_items_are_eligible() {
        let mut body = json!({"model":"m","input":[{"type":"message","role":"user","id":"msg_1",
            "status":"completed","content":[{"type":"input_text","text":"help"}]}]});
        crate::responses::normalize(&mut body).unwrap();
        assert_eq!(last_user(&body, Api::Responses), Some("help"));
        body["messages"][0]["_status"] = json!("incomplete");
        assert_eq!(last_user(&body, Api::Responses), None);
    }
}
