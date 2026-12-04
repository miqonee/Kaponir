//! Fail-closed native Responses adapter. Only audited stateless fields enter
//! the shared conversation, policy, masking and provider pipeline.
mod egress;
mod schema;
mod stream;
use crate::{state::Cx, walk};
use axum::http::{HeaderMap, HeaderValue, header};
pub(crate) use egress::{Edits, Evidence};
use egress::{Path, Trust};
use kaponir_core::Escape;
use serde_json::{Value, json};
pub(crate) use stream::StreamRewriter;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct Unsupported(pub &'static str);
type Result<T> = std::result::Result<T, Unsupported>;
fn check(ok: bool, msg: &'static str) -> Result<()> {
    if ok { Ok(()) } else { Err(Unsupported(msg)) }
}
fn fields(v: &Value, allowed: &[&str], msg: &'static str) -> Result<()> {
    check(
        v.as_object()
            .is_some_and(|o| o.keys().all(|k| allowed.contains(&k.as_str()))),
        msg,
    )
}
fn word(v: &Value, allowed: &[&str]) -> bool {
    v.as_str().is_some_and(|s| allowed.contains(&s))
}
fn optional(v: &Value, key: &str, valid: impl FnOnce(&Value) -> bool) -> bool {
    v.get(key).is_none_or(valid)
}
fn ident(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}
fn id(v: &Value) -> bool {
    v.as_str().is_some_and(ident)
}
fn empty(v: &Value) -> bool {
    v.as_array().is_some_and(Vec::is_empty)
}
fn take(v: &mut Value, key: &str) -> Option<Value> {
    v.as_object_mut()?.remove(key)
}
fn move_field(source: &mut Value, key: &str, to: &mut Value, field: &str) {
    if let Some(v) = take(source, key) {
        to[field] = v;
    }
}

pub(crate) fn normalize(body: &mut Value) -> Result<()> {
    fields(
        body,
        &[
            "model",
            "input",
            "instructions",
            "stream",
            "store",
            "background",
            "previous_response_id",
            "conversation",
            "tools",
            "tool_choice",
            "parallel_tool_calls",
            "max_output_tokens",
            "temperature",
            "top_p",
            "text",
            "reasoning",
            "include",
            "metadata",
        ],
        "Unsupported Responses request field; only stateless text and client function calls are supported",
    )?;
    check(
        body["model"].as_str().is_some_and(|s| {
            !s.is_empty()
                && s.len() <= 256
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-/:".contains(&b))
        }),
        "Missing or invalid Responses model",
    )?;
    check(
        optional(body, "store", |v| v == false || v.is_null())
            && optional(body, "background", |v| v == false || v.is_null())
            && body["previous_response_id"].is_null()
            && body["conversation"].is_null(),
        "Stored/background Responses and server-side continuation are unsupported; send full history, store:false",
    )?;
    check(
        optional(body, "include", |v| v.is_null() || empty(v))
            && optional(body, "metadata", |v| {
                v.is_null() || v.as_object().is_some_and(|o| o.is_empty())
            }),
        "Responses include and nonempty metadata are not supported",
    )?;
    for key in [
        "previous_response_id",
        "conversation",
        "background",
        "include",
        "metadata",
    ] {
        take(body, key);
    }
    body["store"] = json!(false);
    check(
        optional(body, "stream", Value::is_boolean),
        "Invalid Responses streaming option",
    )?;
    check(
        optional(body, "parallel_tool_calls", Value::is_boolean),
        "Invalid Responses boolean option",
    )?;
    check(
        optional(body, "temperature", |v| {
            v.as_f64().is_some_and(|n| (0.0..=2.0).contains(&n))
        }) && optional(body, "top_p", |v| {
            v.as_f64().is_some_and(|n| (0.0..=1.0).contains(&n))
        }) && optional(body, "max_output_tokens", |v| {
            v.as_u64().is_some_and(|n| (1..=1_000_000).contains(&n))
        }),
        "Invalid Responses sampling option",
    )?;
    if let Some(t) = body.get("text") {
        fields(
            t,
            &["format", "verbosity"],
            "Unsupported Responses text option",
        )?;
        check(
            optional(t, "format", |v| v == &json!({"type":"text"}))
                && optional(t, "verbosity", |v| word(v, &["low", "medium", "high"])),
            "Only plain Responses text is supported",
        )?;
    }
    if let Some(r) = body.get("reasoning") {
        fields(
            r,
            &["effort"],
            "Reasoning summaries and encrypted items are not supported",
        )?;
        check(
            optional(r, "effort", |v| {
                word(v, &["none", "minimal", "low", "medium", "high", "xhigh"])
            }),
            "Invalid reasoning effort",
        )?;
    }
    if let Some(h) = take(body, "instructions").filter(|v| !v.is_null()) {
        check(h.is_string(), "Responses instructions must be text")?;
        body["system"] = h;
    }
    if let Some(tools) = body.get("tools") {
        for t in tools
            .as_array()
            .ok_or(Unsupported("Responses tools must be an array"))?
        {
            fields(
                t,
                &["type", "name", "description", "parameters", "strict"],
                "Only ordinary client function definitions are supported",
            )?;
            check(
                t["type"] == "function"
                    && id(&t["name"])
                    && optional(t, "description", Value::is_string)
                    && optional(t, "strict", |v| v.is_boolean() || v.is_null()),
                "Only ordinary named function tools are supported",
            )?;
            if let Some(p) = t.get("parameters").filter(|v| !v.is_null()) {
                schema::validate(p, 0)?;
            }
        }
    }
    if let Some(choice) = body.get("tool_choice") {
        if choice.is_object() {
            fields(
                choice,
                &["type", "name"],
                "Unsupported Responses tool choice",
            )?;
            check(
                choice["type"] == "function" && id(&choice["name"]),
                "Unsupported function choice",
            )?;
        } else {
            check(
                word(choice, &["none", "auto", "required"]),
                "Unsupported Responses tool choice",
            )?;
        }
    }
    let input = take(body, "input").ok_or(Unsupported("Responses input is required"))?;
    let messages = match input {
        Value::String(s) => vec![json!({"role":"user","content":s})],
        Value::Array(items) if !items.is_empty() => {
            items.into_iter().map(message).collect::<Result<Vec<_>>>()?
        }
        _ => {
            return Err(Unsupported(
                "Responses input must be text or a nonempty array of supported items",
            ));
        }
    };
    body["messages"] = Value::Array(messages);
    Ok(())
}
fn message(mut item: Value) -> Result<Value> {
    let mut m = match item["type"].as_str() {
        Some("message") | None if item.get("type").is_none() || item["type"] == "message" => {
            fields(
                &item,
                &["type", "id", "status", "role", "content", "phase"],
                "Unsupported Responses message field",
            )?;
            check(
                word(&item["role"], &["user", "assistant", "system", "developer"]),
                "Unsupported Responses message role",
            )?;
            check(
                optional(&item, "phase", |v| {
                    v.is_null()
                        || (item["role"] == "assistant" && word(v, &["commentary", "final_answer"]))
                }),
                "Unsupported assistant phase",
            )?;
            let (c, output) = content(
                take(&mut item, "content").unwrap_or(Value::Null),
                item["role"] == "assistant",
            )?;
            let mut m = json!({"role":item["role"],"content":c});
            if output {
                m["_output_text"] = json!(true);
            }
            move_field(&mut item, "phase", &mut m, "_phase");
            m
        }
        Some("function_call") => {
            fields(
                &item,
                &["type", "id", "status", "call_id", "name", "arguments"],
                "Unsupported function call field",
            )?;
            check(
                id(&item["call_id"]) && id(&item["name"]),
                "Invalid Responses function name or call_id",
            )?;
            let a = item["arguments"]
                .as_str()
                .ok_or(Unsupported("Function arguments must be JSON object text"))?;
            check(
                serde_json::from_str::<Value>(a).is_ok_and(|v| v.is_object()),
                "Invalid function arguments",
            )?;
            json!({"role":"assistant","tool_calls":[{"type":"function","id":item["call_id"],
                "function":{"name":item["name"],"arguments":item["arguments"]}}]})
        }
        Some("function_call_output") => {
            fields(
                &item,
                &["type", "id", "status", "call_id", "output"],
                "Unsupported function result field",
            )?;
            check(
                id(&item["call_id"]),
                "Invalid Responses function result call_id",
            )?;
            let (c, _) = content(take(&mut item, "output").unwrap_or(Value::Null), false)?;
            json!({"role":"tool","tool_call_id":item["call_id"],"content":c})
        }
        _ => {
            return Err(Unsupported(
                "Unsupported Responses input item; send full local text/function history without references, hosted tools or reasoning items",
            ));
        }
    };
    check(
        optional(&item, "id", id)
            && optional(&item, "status", |v| {
                word(v, &["completed", "in_progress", "incomplete"])
            }),
        "Invalid Responses item ID or status",
    )?;
    move_field(&mut item, "id", &mut m, "_item_id");
    move_field(&mut item, "status", &mut m, "_status");
    Ok(m)
}
fn content(v: Value, assistant: bool) -> Result<(Value, bool)> {
    if v.is_string() {
        return Ok((v, false));
    }
    let Value::Array(parts) = v else {
        return Err(Unsupported("Responses content must be text or text parts"));
    };
    let output = assistant && parts.first().is_some_and(|p| p["type"] == "output_text");
    let mut out = Vec::with_capacity(parts.len());
    for mut p in parts {
        if output {
            fields(
                &p,
                &["type", "text", "annotations", "logprobs"],
                "Unsupported output text field",
            )?;
            check(
                p["type"] == "output_text"
                    && optional(&p, "annotations", empty)
                    && optional(&p, "logprobs", empty),
                "Annotated output and logprobs cannot be replayed",
            )?;
        } else {
            fields(
                &p,
                &["type", "text"],
                "Only text content parts are supported (no attachments or audio)",
            )?;
            check(
                p["type"] == "input_text",
                "Unsupported Responses content type",
            )?;
        }
        let text = take(&mut p, "text").ok_or(Unsupported("Missing text"))?;
        check(text.is_string(), "Responses text must be a string")?;
        out.push(json!({"type":"text","text":text}));
    }
    Ok((Value::Array(out), output))
}
pub(crate) fn session_anchor(body: &Value) -> Option<&Value> {
    let c = &body["messages"]
        .as_array()?
        .iter()
        .find(|m| m["role"] == "user")?["content"];
    let v = c
        .as_array()
        .filter(|a| a.len() == 1)
        .map_or(c, |a| &a[0]["text"]);
    (!empty(v) && !v.as_str().is_some_and(|s| s.trim().is_empty())).then_some(v)
}

const ROUTING: &[(&str, &str)] = &[("openai-organization", "org-"), ("openai-project", "proj_")];
pub(crate) fn forwarding_headers(input: &HeaderMap) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(
        header::ACCEPT_ENCODING,
        HeaderValue::from_static("identity"),
    );
    for key in [
        "authorization",
        "x-api-key",
        "openai-organization",
        "openai-project",
    ] {
        if let Some(v) = input.get(key) {
            h.insert(key, v.clone());
        }
    }
    if let Some(v) = input.get(header::ACCEPT).filter(|v| {
        v.to_str()
            .is_ok_and(|s| matches!(s, "text/event-stream" | "application/json" | "*/*"))
    }) {
        h.insert(header::ACCEPT, v.clone());
    }
    h
}
fn hash_part(h: &mut blake3::Hasher, b: &[u8]) {
    h.update(&(b.len() as u64).to_le_bytes());
    h.update(b);
}
pub(crate) fn recipient_key(
    url: &str,
    connection: Option<&str>,
    effective: &HeaderMap,
) -> [u8; 32] {
    let mut h = blake3::Hasher::new_derive_key("Kaponir Responses HTTP recipient v1");
    hash_part(&mut h, url.as_bytes());
    hash_part(&mut h, connection.unwrap_or_default().as_bytes());
    for key in [
        "authorization",
        "x-api-key",
        "openai-organization",
        "openai-project",
    ] {
        h.update(&[u8::from(effective.contains_key(key))]);
        hash_part(&mut h, effective.get(key).map_or(&[], |v| v.as_bytes()));
    }
    *h.finalize().as_bytes()
}
pub(crate) fn id_scope(caller: &str, recipient: &[u8; 32]) -> [u8; 32] {
    let mut h = blake3::Hasher::new_keyed(recipient);
    hash_part(&mut h, caller.as_bytes());
    *h.finalize().as_bytes()
}
fn digest(scope: &[u8; 32], kind: &str, id: &str) -> [u8; 32] {
    let mut h = blake3::Hasher::new_keyed(scope);
    hash_part(&mut h, kind.as_bytes());
    hash_part(&mut h, id.as_bytes());
    *h.finalize().as_bytes()
}
fn admit_id(v: &Value, kind: &str, scope: &[u8; 32], cx: &mut Cx<'_>) -> anyhow::Result<()> {
    if let Some(value) = v.as_str() {
        if let Some(needs_exception) =
            cx.issued_response_id_policy(&digest(scope, kind, value), value)
        {
            // Entropy-only exception is issuer-specific; ordinary message IDs do not need it.
            cx.disclosed |= needs_exception;
        } else {
            schema::stable(value, cx)?;
        }
    }
    Ok(())
}

pub(crate) fn mask_request(
    body: &mut Value,
    cx: &mut Cx<'_>,
    hint: Option<&str>,
    scope: &[u8; 32],
) -> anyhow::Result<()> {
    if let Some(hint) = hint {
        let mut s = body["system"].as_str().unwrap_or_default().to_owned();
        if !s.is_empty() {
            s.push_str("\n\n");
        }
        s.push_str(hint);
        body["system"] = Value::String(s);
    }
    // Do not move field paths after any provenance is recorded.
    for m in body["messages"].as_array_mut().expect("validated history") {
        if let Some(parts) = m["content"].as_array_mut() {
            walk::join_rsa_parts(parts, cx);
        }
    }
    let mut trust = Trust::default();
    cx.refresh_responses_knowledge();
    mask_once(body, cx, scope, &mut trust)?;
    if cx.refresh_responses_knowledge() {
        mask_once(body, cx, scope, &mut trust)?;
    }
    if let Some(evidence) = &mut cx.responses_evidence {
        evidence.trust = trust;
    }
    Ok(())
}
fn args_path(path: &Path) -> Path {
    path.child("tool_calls")
        .index(0)
        .child("function")
        .child("arguments")
}
fn mask_once(
    body: &mut Value,
    cx: &mut Cx<'_>,
    scope: &[u8; 32],
    trust: &mut Trust,
) -> anyhow::Result<()> {
    if let Some(s) = body.get_mut("system") {
        trust.field(&Path::root("system"), s, cx)?;
    }
    if let Some(tools) = body.get_mut("tools").and_then(Value::as_array_mut) {
        for (i, t) in tools.iter_mut().enumerate() {
            let path = Path::root("tools").index(i);
            if let Some(v) = t.get_mut("description") {
                trust.field(&path.child("description"), v, cx)?;
            }
            if let Some(p) = t.get_mut("parameters").filter(|v| !v.is_null()) {
                schema::mask(p, &path.child("parameters"), trust, cx)?;
            }
            schema::structural(&t["name"], cx)?;
        }
    }
    for (i, m) in body["messages"]
        .as_array_mut()
        .expect("validated history")
        .iter_mut()
        .enumerate()
    {
        let path = Path::root("messages").index(i);
        let tool = m["role"] == "tool";
        let mut mask_text =
            |text: &mut String, path: &Path, cx: &mut Cx<'_>| -> anyhow::Result<()> {
                if tool
                    && let Ok(mut data @ (Value::Object(_) | Value::Array(_))) =
                        serde_json::from_str(text)
                {
                    schema::mask_data(&mut data, path, trust, cx)?;
                    *text = serde_json::to_string(&data)?;
                } else {
                    trust.mask(path, text, None, cx)?;
                }
                Ok(())
            };
        if let Some(f) = m.pointer_mut("/tool_calls/0/function") {
            let mut a =
                serde_json::from_str(f["arguments"].as_str().expect("validated arguments"))?;
            schema::mask_data(&mut a, &args_path(&path), trust, cx)?;
            f["arguments"] = Value::String(serde_json::to_string(&a)?);
        } else {
            let path = path.child("content");
            match m.get_mut("content") {
                Some(Value::String(s)) => mask_text(s, &path, cx)?,
                Some(Value::Array(parts)) => {
                    for (j, p) in parts.iter_mut().enumerate() {
                        if let Some(Value::String(s)) = p.get_mut("text") {
                            mask_text(s, &path.index(j).child("text"), cx)?;
                        }
                    }
                }
                _ => {}
            }
        }
        for (ptr, kind) in [
            ("/_item_id", "item"),
            ("/tool_call_id", "call"),
            ("/tool_calls/0/id", "call"),
        ] {
            if let Some(v) = m.pointer(ptr) {
                admit_id(v, kind, scope, cx)?;
            }
        }
        if let Some(v) = m.pointer("/tool_calls/0/function/name") {
            schema::structural(v, cx)?;
        }
    }
    schema::structural(&body["model"], cx)?;
    schema::structural(&body["tool_choice"]["name"], cx)?;
    Ok(())
}
pub(crate) fn validate_egress(
    body: &Value,
    effective: &HeaderMap,
    cx: &mut Cx<'_>,
) -> anyhow::Result<()> {
    for &(name, prefix) in ROUTING {
        if let Some(v) = effective.get(name) {
            let v = v.to_str().ok().filter(|s| ident(s)).ok_or(Unsupported(
                "OpenAI organization and project headers must be identifiers",
            ))?;
            if !v.starts_with(prefix) || cx.structural_id_entropy(v).is_none() {
                schema::stable(v, cx)?;
                // Chat-scoped permission never changes an HTTP destination identity.
                if cx.commands.open_in(v) {
                    let active = std::mem::take(&mut cx.commands);
                    let res = schema::stable(v, cx);
                    cx.commands = active;
                    res?;
                }
            }
        }
    }
    for key in ["temperature", "top_p", "max_output_tokens"] {
        schema::structural(&body[key], cx)?;
    }
    let Some(scan) = cx
        .responses_evidence
        .as_ref()
        .map(Evidence::checker)
        .transpose()?
        .flatten()
    else {
        return Ok(());
    };
    for &(name, _) in ROUTING {
        if let Some(v) = effective.get(name) {
            scan.literal(v.to_str().expect("validated header"))?;
        }
    }
    for key in ["model", "temperature", "top_p", "max_output_tokens"] {
        scan.structural(&body[key])?;
    }
    scan.content(&Path::root("system"), &body["system"], false)?;
    scan.structural(&body["tool_choice"]["name"])?;
    for (i, t) in body["tools"].as_array().into_iter().flatten().enumerate() {
        let path = Path::root("tools").index(i);
        scan.structural(&t["name"])?;
        scan.content(&path.child("description"), &t["description"], false)?;
        schema::check_wire(&t["parameters"], &path.child("parameters"), &scan)?;
    }
    for (i, m) in body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        let path = Path::root("messages").index(i);
        scan.structural(&m["_item_id"])?;
        scan.structural(&m["tool_call_id"])?;
        scan.content(&path.child("content"), &m["content"], m["role"] == "tool")?;
        if let Some(call) = m.pointer("/tool_calls/0") {
            scan.structural(&call["id"])?;
            scan.structural(&call["function"]["name"])?;
            let a = serde_json::from_str(
                call["function"]["arguments"]
                    .as_str()
                    .expect("protected arguments"),
            )?;
            scan.data(&args_path(&path), &a)?;
        }
    }
    Ok(())
}
fn native_content(mut content: Value, output: bool) -> Value {
    if let Some(parts) = content.as_array_mut() {
        for p in parts {
            p["type"] = json!(if output { "output_text" } else { "input_text" });
            if output {
                p["annotations"] = json!([]);
            }
        }
    }
    content
}
/// Rebuild the actual request solely from the masked representation.
pub(crate) fn wire(body: &mut Value) {
    if let Some(s) = take(body, "system") {
        body["instructions"] = s;
    }
    let Value::Array(messages) = take(body, "messages").expect("validated history") else {
        unreachable!("validated history")
    };
    let mut input = Vec::with_capacity(messages.len());
    for mut m in messages {
        let mut item = if m["role"] == "tool" {
            let c = take(&mut m, "content").expect("validated result");
            json!({"type":"function_call_output","call_id":m["tool_call_id"],"output":native_content(c,false)})
        } else if let Some(c) = m.pointer("/tool_calls/0") {
            json!({"type":"function_call","call_id":c["id"],"name":c["function"]["name"],"arguments":c["function"]["arguments"]})
        } else {
            let c = take(&mut m, "content").expect("validated text");
            json!({"type":"message","role":m["role"],"content":native_content(c,m["_output_text"]==true)})
        };
        move_field(&mut m, "_phase", &mut item, "phase");
        move_field(&mut m, "_status", &mut item, "status");
        move_field(&mut m, "_item_id", &mut item, "id");
        input.push(item);
    }
    body["input"] = Value::Array(input);
}

fn restore_part(
    part: &mut Value,
    cx: &mut Cx<'_>,
    slot: [u64; 2],
    record: bool,
) -> anyhow::Result<()> {
    let key = match part["type"].as_str() {
        Some("output_text") => "text",
        Some("refusal") => "refusal",
        _ => return Ok(()),
    };
    if let Some(Value::String(wire)) = part.get_mut(key) {
        let clear = cx.restore(wire, Escape::None)?;
        if record {
            cx.reply_text(slot, wire, &clear);
        }
        *wire = clear;
    }
    Ok(())
}
fn restore_item(
    v: &mut Value,
    cx: &mut Cx<'_>,
    i: u64,
    record: bool,
    scope: &[u8; 32],
) -> anyhow::Result<()> {
    for (field, kind) in [("id", "item"), ("call_id", "call")] {
        if matches!(v["type"].as_str(), Some("message" | "function_call"))
            && (field != "call_id" || v["type"] == "function_call")
            && let Some(id) = v[field].as_str().filter(|v| ident(v))
        {
            cx.remember_response_id(digest(scope, kind, id));
        }
    }
    match v["type"].as_str() {
        Some("message") => {
            for (j, p) in v
                .get_mut("content")
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
                .enumerate()
            {
                restore_part(p, cx, [i, j as u64], record)?;
            }
        }
        Some("function_call") => {
            if record {
                cx.reply().call(
                    [i, 0],
                    &v["call_id"],
                    &v["name"],
                    v["arguments"].as_str().unwrap_or_default(),
                );
            }
            walk::restore_field(v, "arguments", cx, Escape::Json)?;
        }
        _ => {}
    }
    Ok(())
}
fn snapshot(v: &mut Value, cx: &mut Cx<'_>, record: bool, scope: &[u8; 32]) -> anyhow::Result<()> {
    if let Some(u) = v.get("usage").filter(|v| v.is_object()) {
        cx.record_token_usage(&json!({"usage":u}));
    }
    if v["status"] == "completed" {
        cx.finish_stream();
    }
    if matches!(
        v["status"].as_str(),
        Some("incomplete" | "failed" | "cancelled")
    ) {
        cx.record_token_usage(&json!({"type":"error"}));
    }
    walk::restore_field(v, "instructions", cx, Escape::None)?;
    for t in v
        .get_mut("tools")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if t["type"] == "function" {
            walk::restore_field(t, "description", cx, Escape::None)?;
            if let Some(p) = t.get_mut("parameters") {
                walk::restore_leaves(p, cx)?;
            }
        }
    }
    for (i, item) in v
        .get_mut("output")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .enumerate()
    {
        restore_item(item, cx, i as u64, record, scope)?;
    }
    Ok(())
}
pub(crate) fn restore_response(
    v: &mut Value,
    cx: &mut Cx<'_>,
    scope: &[u8; 32],
) -> anyhow::Result<()> {
    snapshot(v, cx, true, scope)
}
