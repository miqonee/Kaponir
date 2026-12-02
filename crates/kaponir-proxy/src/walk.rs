//! Обход JSON: маскирование и восстановление строковых полей и листьев.

use kaponir_core::Escape;
use serde_json::Value;

use crate::state::Cx;

pub(crate) fn ty(v: &Value) -> String {
    v.get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

pub(crate) fn mask_field(obj: &mut Value, field: &str, cx: &mut Cx<'_>) -> anyhow::Result<()> {
    if let Some(Value::String(s)) = obj.get_mut(field) {
        *s = cx.mask(s)?;
    }
    Ok(())
}

pub(crate) fn restore_field(
    obj: &mut Value,
    field: &str,
    cx: &mut Cx<'_>,
    escape: Escape,
) -> anyhow::Result<()> {
    if let Some(Value::String(s)) = obj.get_mut(field) {
        *s = cx.restore(s, escape)?;
    }
    Ok(())
}

/// Маскирует все строковые значения (ключи объектов — нет: это схема инструмента).
pub(crate) fn mask_leaves(v: &mut Value, cx: &mut Cx<'_>) -> anyhow::Result<()> {
    match v {
        Value::String(s) => *s = cx.mask(s)?,
        Value::Array(a) => {
            for x in a {
                mask_leaves(x, cx)?;
            }
        }
        Value::Object(o) => {
            let name = o.get("name").and_then(Value::as_str).map(str::to_owned);
            for (key, x) in o.iter_mut() {
                if let Value::String(value) = x {
                    let field = if key == "value" {
                        name.as_deref().unwrap_or(key)
                    } else {
                        key
                    };
                    *value = cx.mask_tool_field(field, value)?;
                } else {
                    mask_leaves(x, cx)?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// Восстанавливает строковые значения уже разобранного JSON — без экранирования.
pub(crate) fn restore_leaves(v: &mut Value, cx: &mut Cx<'_>) -> anyhow::Result<()> {
    match v {
        Value::String(s) => *s = cx.restore(s, Escape::None)?,
        Value::Array(a) => {
            for x in a {
                restore_leaves(x, cx)?;
            }
        }
        Value::Object(o) => {
            for (_, x) in o.iter_mut() {
                restore_leaves(x, cx)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Join only seams inside one complete envelope. Keep a trailing cache checkpoint
/// on its original block; other text metadata may refer to original offsets.
pub(crate) fn join_rsa_parts(parts: &mut Vec<Value>, cx: &Cx<'_>) {
    use kaponir_core::kinds::RSA_PEM_HEADER;
    if !cx.whole_rsa_enabled()
        || parts.len() < 2
        || !parts.iter().any(|p| {
            p["text"]
                .as_str()
                .is_some_and(|s| s.contains(RSA_PEM_HEADER))
        })
    {
        return;
    }
    let eligible = |p: &Value| {
        p.as_object()
            .is_some_and(|o| o.len() == 2 || (o.len() == 3 && o.contains_key("cache_control")))
            && p["type"] == "text"
            && p["text"].as_str().is_some_and(|s| !s.is_empty())
    };
    let mut edits = Vec::new();
    let mut offset = 0;
    for run in parts.chunk_by(|a, b| eligible(a) && a.get("cache_control").is_none() && eligible(b))
    {
        if run.len() >= 2
            && run
                .iter()
                .any(|p| p["text"].as_str().unwrap().contains(RSA_PEM_HEADER))
        {
            let mut text = String::new();
            let mut starts = Vec::with_capacity(run.len());
            for p in run {
                let next = p["text"].as_str().unwrap();
                // Preserve explicit line endings. Bare line parts use the LF
                // representation already used by Transcript::capture.
                if !text.is_empty()
                    && !text.ends_with(['\r', '\n'])
                    && !next.starts_with(['\r', '\n'])
                {
                    text.push('\n');
                }
                starts.push(text.len());
                text.push_str(next);
            }
            let mut joined = vec![false; run.len()];
            for range in kaponir_recognizers::secrets::rsa_line_envelopes(&text) {
                let first = starts.partition_point(|&start| start <= range.start) - 1;
                let end = starts.partition_point(|&start| start < range.end);
                // Do not invent a newline in the middle of a multi-line chunk.
                // A missing separator is defined only for an array of bare lines.
                let mut bare = true;
                let mut inserted = false;
                for i in first..end {
                    let stop = starts[i] + run[i]["text"].as_str().unwrap().len();
                    bare &= !text[starts[i].max(range.start)..stop.min(range.end)]
                        .contains(['\r', '\n']);
                    inserted |= i + 1 < end && starts[i + 1] > stop;
                }
                if bare || !inserted {
                    joined[first + 1..end].fill(true);
                }
            }
            let mut first = 0;
            for end in 1..=run.len() {
                if joined.get(end) == Some(&true) {
                    continue;
                }
                if end > first + 1 {
                    let stop = starts[end - 1] + run[end - 1]["text"].as_str().unwrap().len();
                    edits.push((
                        offset + first..offset + end,
                        text[starts[first]..stop].to_owned(),
                    ));
                }
                first = end;
            }
        }
        offset += run.len();
    }
    if edits.is_empty() {
        return;
    }
    let mut edits = edits.into_iter().peekable();
    let mut index = 0;
    parts.retain_mut(|part| {
        let i = index;
        index += 1;
        let Some((range, text)) = edits.peek_mut() else {
            return true;
        };
        if i < range.start {
            return true;
        }
        let last = i + 1 == range.end;
        if last {
            part["text"] = Value::String(std::mem::take(text));
            edits.next();
        }
        last
    });
}
