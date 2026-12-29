//! Select model input at structured message boundaries, before detector offsets
//! exist. The frozen harness only ever sees whole fields with their original roles.
use super::{MAX_SOURCE, Value, json};
use serde::{Deserialize, Serialize};

const CONTEXT_BYTES: usize = 4096;
const MAX_EVENTS: usize = 8192;

/// Keep only visible text from the preceding question and its final reply.
/// Don't decode old files or replay tools. Never split a value to fit a limit.
pub(super) fn previous(history: &[Value]) -> Vec<Value> {
    let mut remaining = CONTEXT_BYTES;
    let mut out = Vec::new();
    let mut add = |role: &str, text: &str| {
        if !text.trim().is_empty() && text.len() <= remaining && out.len() < 8 {
            remaining -= text.len();
            out.push(json!([role, text]));
        }
    };
    for msg in history
        .first()
        .into_iter()
        .chain(history.last().filter(|m| m["role"] == "assistant"))
    {
        let role = msg["role"].as_str().unwrap_or_default();
        if let Some(text) = msg["content"].as_str() {
            add(role, text);
        }
        for part in msg["content"].as_array().into_iter().flatten() {
            if matches!(
                part["type"].as_str(),
                Some("text" | "input_text" | "output_text") | None
            ) && let Some(text) = part["text"].as_str()
            {
                add(role, text);
            }
        }
    }
    out
}

/// Stored only in the encrypted job. A single fixed-size fingerprint is enough
/// to prove the client repeated a prefix, including role and tool associations.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Window {
    pub context: usize,
    pub skipped: usize,
    consumed: usize,
    signature: String,
}

fn signature(events: &[&Value]) -> anyhow::Result<String> {
    let mut hash = blake3::Hasher::new();
    serde_json::to_writer(&mut hash, events)?;
    Ok(hash.finalize().to_hex().to_string())
}

pub(super) struct Batch<'a> {
    pub events: Vec<&'a Value>,
    pub text: String,
    pub window: Window,
}

pub(super) enum Selection<'a> {
    Batch(Batch<'a>),
    Unchanged,
    Unavailable,
}

pub(super) fn select<'a>(
    messages: &'a [Value],
    previous: &'a [Value],
    answer: Option<&'a Value>,
    claimed: Option<&Window>,
) -> anyhow::Result<Selection<'a>> {
    // Only copy references while the event transaction is open.
    let events: Vec<_> = messages.iter().chain(answer).collect();
    let consumed = events.len();
    if events.is_empty() || consumed > MAX_EVENTS {
        return Ok(Selection::Unavailable);
    }
    let skipped = if let Some(old) = claimed
        && let Some(prefix) = events.get(..old.consumed)
        && signature(prefix)? == old.signature
    {
        old.consumed
    } else {
        // An edited or compacted history cannot attest to the same positions.
        0
    };
    if skipped == consumed {
        return Ok(Selection::Unchanged);
    }
    let signature = signature(&events)?;
    let mut context = if skipped == 0 {
        previous.iter().collect::<Vec<_>>()
    } else {
        // Late continuation after inactivity. Only the original question may
        // return as context, never the already processed tool output.
        let question = events[..skipped]
            .iter()
            .find(|e| e[0] == "user")
            .filter(|e| e[1].as_str().is_some_and(|s| s.len() <= CONTEXT_BYTES));
        question.into_iter().copied().collect()
    };
    let mut count = context.len();
    context.extend(events.into_iter().skip(skipped));
    let mut text = serde_json::to_string(&context)?;
    // Optional evidence must never crowd out the current question.
    if count > 0 && (text.len() > MAX_SOURCE || context.len() > MAX_EVENTS) {
        context.drain(..count);
        count = 0;
        text = serde_json::to_string(&context)?;
    }
    if text.len() > MAX_SOURCE {
        return Ok(Selection::Unavailable);
    }
    Ok(Selection::Batch(Batch {
        events: context,
        text,
        window: Window {
            context: count,
            skipped,
            consumed,
            signature,
        },
    }))
}
