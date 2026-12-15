//! OpenAI Chat Completions: маскирование сообщений и аргументов `tool_calls`, восстановление
//! ответа и потока `chat.completion.chunk`.
//!
//! Рассуждения (`reasoning_content`, `reasoning`) у OpenAI-совместимых провайдеров не подписаны,
//! поэтому восстанавливаются и маскируются наравне с текстом.

use kaponir_core::{Escape, StreamRestorer};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use crate::sse::{Event, Rewriter, encode};
use crate::state::Cx;
use crate::walk::{mask_field, mask_leaves, restore_field, ty};

/// Текстовые поля сообщения и дельты помимо `content`.
const REASONING: &[&str] = &["reasoning_content", "reasoning"];

/// Что восстанавливается внутри одного choice потока.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Slot {
    /// `content` или поле рассуждений.
    Field(&'static str),
    /// Аргументы `tool_calls[index]`.
    Tool(u64),
}

pub fn mask_request(body: &mut Value, cx: &mut Cx<'_>, hint: Option<&str>) -> anyhow::Result<()> {
    let Some(Value::Array(messages)) = body.get_mut("messages") else {
        return Ok(());
    };
    for m in messages.iter_mut() {
        match m.get_mut("content") {
            Some(Value::String(s)) => *s = cx.mask(s)?,
            Some(Value::Array(parts)) => {
                crate::walk::join_rsa_parts(parts, cx);
                for p in parts {
                    if ty(p) == "text" {
                        mask_field(p, "text", cx)?;
                    } else if ty(p) == "file" {
                        crate::inline_file::mask(p, cx)?;
                    }
                }
            }
            _ => {}
        }
        for f in REASONING {
            mask_field(m, f, cx)?;
        }
        if let Some(Value::Array(calls)) = m.get_mut("tool_calls") {
            for c in calls {
                if let Some(Value::String(args)) = c.pointer_mut("/function/arguments") {
                    *args = mask_arguments(args, cx)?;
                }
            }
        }
    }
    if let Some(h) = hint {
        add_hint(messages, h);
    }
    Ok(())
}

/// Аргументы — JSON в строке: маскируются значения, а не сырой текст, иначе оригинал
/// с экранированными символами восстановился бы неверно.
fn mask_arguments(args: &str, cx: &mut Cx<'_>) -> anyhow::Result<String> {
    match serde_json::from_str::<Value>(args) {
        Ok(mut v) => {
            mask_leaves(&mut v, cx)?;
            Ok(serde_json::to_string(&v)?)
        }
        Err(_) => cx.mask(args),
    }
}

fn add_hint(messages: &mut Vec<Value>, hint: &str) {
    let has_system = messages.first().is_some_and(|m| {
        matches!(
            m.get("role").and_then(Value::as_str),
            Some("system" | "developer")
        )
    });
    if !has_system {
        messages.insert(0, json!({"role": "system", "content": hint}));
        return;
    }
    let m = &mut messages[0];
    match m.get_mut("content") {
        Some(Value::String(s)) => {
            s.push_str("\n\n");
            s.push_str(hint);
        }
        Some(Value::Array(parts)) => parts.push(json!({"type": "text", "text": hint})),
        _ => m["content"] = Value::String(hint.into()),
    }
}

pub fn restore_response(body: &mut Value, cx: &mut Cx<'_>) -> anyhow::Result<()> {
    cx.record_token_usage(body);
    if let Some(Value::Array(choices)) = body.get_mut("choices") {
        cx.reply();
        for (index, ch) in choices.iter_mut().enumerate() {
            let ci = ch["index"].as_u64().unwrap_or(index as u64);
            let Some(msg) = ch.get_mut("message") else {
                continue;
            };
            if let Some(Value::String(text)) = msg.get_mut("content") {
                let restored = cx.restore(text, Escape::None)?;
                cx.reply_text([ci, 0], text, &restored);
                *text = restored;
            }
            for field in REASONING {
                restore_field(msg, field, cx, Escape::None)?;
            }
            if let Some(reason) = msg["refusal"].as_str() {
                cx.reply_text([ci, 1], reason, reason);
            }
            if let Some(f) = legacy_function_call(msg) {
                cx.note_client_tool_call(ci);
                cx.reply().call(
                    [ci, 0],
                    &Value::Null,
                    &f["name"],
                    f["arguments"].as_str().unwrap_or_default(),
                );
            }
            if let Some(Value::Array(calls)) = msg.get_mut("tool_calls") {
                for (j, c) in calls.iter_mut().enumerate() {
                    record_call(c, [ci, j as u64], cx);
                    if let Some(f) = c.get_mut("function") {
                        restore_field(f, "arguments", cx, Escape::Json)?;
                    }
                }
            }
        }
    }
    Ok(())
}

fn legacy_function_call(message: &Value) -> Option<&Value> {
    let call = message.get("function_call")?;
    (call["name"].is_string() || call["arguments"].is_string()).then_some(call)
}

fn record_call(call: &Value, slot: [u64; 2], cx: &mut Cx<'_>) {
    let f = &call["function"];
    let custom = &call["custom"];
    let typed_function = f["name"].is_string() || f["arguments"].is_string();
    let typed_custom = custom["name"].is_string() || custom["input"].is_string();
    // Tool type can be omitted from continuation deltas.
    let valid = match call["type"].as_str() {
        Some("function") => typed_function,
        Some("custom") => typed_custom,
        None => typed_function || typed_custom,
        Some(_) => false,
    };
    if !valid {
        return;
    }
    cx.note_client_tool_call(slot[0]);
    cx.reply().call(
        slot,
        &call["id"],
        &f["name"],
        f["arguments"].as_str().unwrap_or_default(),
    );
}

/// Восстановители по (choice, слот). Хвост дописывается в дельту
/// чанка с `finish_reason`, а если его не было — отдельным чанком перед `[DONE]`.
#[derive(Default)]
pub struct StreamRewriter {
    restorers: BTreeMap<(u64, Slot), StreamRestorer>,
    expected_choices: u64,
    finished_choices: BTreeSet<u64>,
    invalid_finish: bool,
    done: bool,
    /// Поля чанка (id, model, created) для синтетического чанка с хвостами.
    template: Option<Value>,
}

impl StreamRewriter {
    pub(crate) fn for_request(request: &Value) -> Self {
        Self {
            expected_choices: request["n"].as_u64().unwrap_or(1),
            ..Self::default()
        }
    }

    fn flush_all(&mut self, cx: &mut Cx<'_>) -> anyhow::Result<Vec<String>> {
        let mut choices: BTreeMap<u64, Value> = BTreeMap::new();
        for ((ci, slot), mut r) in std::mem::take(&mut self.restorers) {
            let rest = cx.flush(&mut r)?;
            if rest.is_empty() {
                continue;
            }
            if slot == Slot::Field("content") {
                cx.reply_text([ci, 0], "", &rest);
            }
            let ch = choices
                .entry(ci)
                .or_insert_with(|| json!({"index": ci, "delta": {}, "finish_reason": null}));
            append(ch, slot, &rest);
        }
        if choices.is_empty() {
            return Ok(Vec::new());
        }
        let mut chunk = self
            .template
            .clone()
            .unwrap_or_else(|| json!({"object": "chat.completion.chunk"}));
        chunk["choices"] = Value::Array(choices.into_values().collect());
        Ok(vec![encode(None, &chunk.to_string())])
    }
}

impl Rewriter for StreamRewriter {
    fn completed(&self) -> bool {
        self.done
    }

    fn event(&mut self, ev: Event, cx: &mut Cx<'_>) -> anyhow::Result<Vec<String>> {
        self.invalid_finish |= ev.event.as_deref() == Some("error");
        if ev.data.trim() == "[DONE]" {
            let mut out = self.flush_all(cx)?;
            // A bare sentinel cannot account for missing choices.
            self.done |= !self.invalid_finish && self.expected_choices <= 1;
            if self.done {
                cx.finish_stream();
            }
            out.push(ev.raw);
            return Ok(out);
        }
        let Ok(mut v) = serde_json::from_str::<Value>(&ev.data) else {
            self.invalid_finish |= !ev.data.is_empty();
            return Ok(vec![ev.raw]);
        };
        self.invalid_finish |= !v["error"].is_null() || v["type"] == "error";
        cx.record_token_usage(&v);
        let Some(choices) = v.get_mut("choices").and_then(Value::as_array_mut) else {
            return Ok(vec![ev.raw]);
        };
        cx.reply();
        let mut finished = false;
        for ch in choices.iter_mut() {
            let ci = ch.get("index").and_then(Value::as_u64).unwrap_or(0);
            if let Some(delta) = ch.get_mut("delta") {
                for f in std::iter::once("content").chain(REASONING.iter().copied()) {
                    if let Some(Value::String(s)) = delta.get_mut(f) {
                        let r = self
                            .restorers
                            .entry((ci, Slot::Field(f)))
                            .or_insert_with(|| StreamRestorer::new(Escape::None));
                        let out = cx.push(r, s)?;
                        if f == "content" {
                            cx.reply_text([ci, 0], s, &out);
                        }
                        *s = out;
                    }
                }
                if let Some(reason) = delta["refusal"].as_str() {
                    cx.reply_text([ci, 1], reason, reason);
                }
                if let Some(f) = legacy_function_call(delta) {
                    cx.note_client_tool_call(ci);
                    cx.reply().call(
                        [ci, 0],
                        &Value::Null,
                        &f["name"],
                        f["arguments"].as_str().unwrap_or_default(),
                    );
                }
                if let Some(Value::Array(calls)) = delta.get_mut("tool_calls") {
                    for call in calls {
                        let ti = call.get("index").and_then(Value::as_u64).unwrap_or(0);
                        record_call(call, [ci, ti], cx);
                        if let Some(Value::String(a)) = call.pointer_mut("/function/arguments") {
                            let r = self
                                .restorers
                                .entry((ci, Slot::Tool(ti)))
                                .or_insert_with(|| StreamRestorer::new(Escape::Json));
                            let out = cx.push(r, a)?;
                            *a = out;
                        }
                    }
                }
            }
            if ch.get("finish_reason").is_some_and(|f| !f.is_null()) {
                // A tool call also completes this API request, even though
                // the agent will need another request to answer the user.
                let keys: Vec<_> = self
                    .restorers
                    .keys()
                    .filter(|k| k.0 == ci)
                    .copied()
                    .collect();
                for k in keys {
                    let mut r = self.restorers.remove(&k).expect("key from map");
                    let rest = cx.flush(&mut r)?;
                    if !rest.is_empty() {
                        if k.1 == Slot::Field("content") {
                            cx.reply_text([ci, 0], "", &rest);
                        }
                        append(ch, k.1, &rest);
                    }
                }
                let expected = self.expected_choices.max(1);
                self.invalid_finish |= ci >= expected
                    || ch["index"].as_u64().is_none()
                    || ch.get("delta").is_some_and(|d| !d.is_object())
                    || !matches!(
                        ch["finish_reason"].as_str(),
                        Some("stop" | "tool_calls" | "function_call" | "length" | "content_filter")
                    );
                if !self.invalid_finish && expected > 1 {
                    self.finished_choices.insert(ci);
                }
                finished = expected == 1 || self.finished_choices.len() as u64 == expected;
            }
        }
        self.done |= !self.invalid_finish && finished;
        if self.template.is_none() {
            let mut t = v.clone();
            if let Some(o) = t.as_object_mut() {
                o.remove("usage");
            }
            self.template = Some(t);
        }
        Ok(vec![encode(ev.event.as_deref(), &v.to_string())])
    }

    fn end(&mut self, cx: &mut Cx<'_>) -> anyhow::Result<Vec<String>> {
        self.flush_all(cx)
    }
}

fn append(ch: &mut Value, slot: Slot, text: &str) {
    if !ch.get("delta").is_some_and(Value::is_object) {
        ch["delta"] = json!({});
    }
    let delta = &mut ch["delta"];
    match slot {
        Slot::Field(f) => {
            let cur = delta
                .get(f)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            delta[f] = Value::String(cur + text);
        }
        Slot::Tool(ti) => {
            if !delta.get("tool_calls").is_some_and(Value::is_array) {
                delta["tool_calls"] = json!([]);
            }
            let calls = delta["tool_calls"].as_array_mut().expect("array");
            match calls
                .iter_mut()
                .find(|c| c.get("index").and_then(Value::as_u64) == Some(ti))
            {
                Some(c) => {
                    let cur = c
                        .pointer("/function/arguments")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    c["function"]["arguments"] = Value::String(cur + text);
                }
                None => calls.push(json!({"index": ti, "function": {"arguments": text}})),
            }
        }
    }
}
