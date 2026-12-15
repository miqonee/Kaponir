//! Restore Responses deltas and final snapshots in their native event format.
use super::{restore_item, restore_part, snapshot};
use crate::{
    sse::{Event, Rewriter, encode},
    state::Cx,
    walk::restore_field,
};
use kaponir_core::{Escape, StreamRestorer};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Lane {
    Text,
    Refusal,
    Args,
}
impl Lane {
    fn escape(self) -> Escape {
        if self == Self::Args {
            Escape::Json
        } else {
            Escape::None
        }
    }
    fn delta(self) -> &'static str {
        match self {
            Self::Text => "response.output_text.delta",
            Self::Refusal => "response.refusal.delta",
            Self::Args => "response.function_call_arguments.delta",
        }
    }
    fn field(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Refusal => "refusal",
            Self::Args => "arguments",
        }
    }
    fn classify(event: &str) -> Option<(Self, bool)> {
        for (prefix, lane) in [
            ("response.output_text.", Self::Text),
            ("response.refusal.", Self::Refusal),
            ("response.function_call_arguments.", Self::Args),
        ] {
            match event.strip_prefix(prefix) {
                Some("delta") => return Some((lane, false)),
                Some("done") => return Some((lane, true)),
                _ => {}
            }
        }
        None
    }
}
type Slot = (u64, u64, Lane);
struct Pending {
    restorer: StreamRestorer,
    item_id: Value,
}

pub(crate) struct StreamRewriter {
    pending: BTreeMap<Slot, Pending>,
    next_sequence: u64,
    scope: [u8; 32],
    done: bool,
}
impl StreamRewriter {
    pub(crate) fn new(scope: [u8; 32]) -> Self {
        Self {
            pending: BTreeMap::new(),
            next_sequence: 0,
            scope,
            done: false,
        }
    }
    fn emit(&mut self, event: Option<&str>, data: &mut Value) -> String {
        // Preserve increasing sequence numbers, including when a buffered literal prefix
        // needs one extra native delta before a done event. No completion is fabricated.
        if let Some(seq) = data["sequence_number"].as_u64() {
            let assigned = seq.max(self.next_sequence);
            data["sequence_number"] = json!(assigned);
            self.next_sequence = assigned.saturating_add(1);
        }
        encode(event, &data.to_string())
    }
    fn flush(
        &mut self,
        cx: &mut Cx<'_>,
        include: impl Fn(Slot) -> bool,
        out: &mut Vec<String>,
    ) -> anyhow::Result<()> {
        let keys: Vec<_> = self
            .pending
            .keys()
            .copied()
            .filter(|&slot| include(slot))
            .collect();
        for key @ (oi, ci, lane) in keys {
            let mut p = self.pending.remove(&key).expect("tracked lane");
            let text = cx.flush(&mut p.restorer)?;
            if text.is_empty() {
                continue;
            }
            if lane != Lane::Args {
                cx.reply_text([oi, ci], "", &text);
            }
            let mut delta = json!({"type":lane.delta(),"item_id":p.item_id,"output_index":oi,
                "sequence_number":self.next_sequence,"delta":text});
            if lane != Lane::Args {
                delta["content_index"] = json!(ci);
            }
            out.push(self.emit(Some(lane.delta()), &mut delta));
        }
        Ok(())
    }
}
impl Rewriter for StreamRewriter {
    fn completed(&self) -> bool {
        self.done
    }

    fn event(&mut self, ev: Event, cx: &mut Cx<'_>) -> anyhow::Result<Vec<String>> {
        let mut out = Vec::new();
        if ev.data.trim() == "[DONE]" {
            self.flush(cx, |_| true, &mut out)?;
            out.push(ev.raw);
            return Ok(out);
        }
        let Ok(mut v) = serde_json::from_str::<Value>(&ev.data) else {
            return Ok(vec![ev.raw]);
        };
        let kind = v["type"].as_str().unwrap_or_default().to_owned();
        let oi = v["output_index"].as_u64().unwrap_or(0);
        let ci = v["content_index"].as_u64().unwrap_or(0);
        if let Some((lane, done)) = Lane::classify(&kind) {
            let key = (oi, ci, lane);
            if done {
                self.flush(cx, |slot| slot == key, &mut out)?;
                restore_field(&mut v, lane.field(), cx, lane.escape())?;
            } else {
                let id = v["item_id"].clone();
                if let Some(Value::String(wire)) = v.get_mut("delta") {
                    anyhow::ensure!(
                        self.pending.contains_key(&key) || self.pending.len() < 256,
                        "too many concurrent Responses output fields"
                    );
                    let pending = self.pending.entry(key).or_insert_with(|| Pending {
                        restorer: StreamRestorer::new(lane.escape()),
                        item_id: id,
                    });
                    let restored = cx.push(&mut pending.restorer, wire)?;
                    if lane == Lane::Args {
                        cx.reply().call([oi, 0], &Value::Null, &Value::Null, wire);
                    } else {
                        cx.reply_text([oi, ci], wire, &restored);
                    }
                    *wire = restored;
                }
            }
        } else {
            match kind.as_str() {
                "response.content_part.added" | "response.content_part.done" => {
                    if kind.ends_with(".done") {
                        self.flush(cx, |(o, c, _)| o == oi && c == ci, &mut out)?;
                    }
                    if let Some(part) = v.get_mut("part") {
                        restore_part(part, cx, [oi, ci], false)?;
                    }
                }
                "response.output_item.added" | "response.output_item.done" => {
                    if kind.ends_with(".done") {
                        self.flush(cx, |(o, _, _)| o == oi, &mut out)?;
                    }
                    if let Some(item) = v.get_mut("item") {
                        if kind.ends_with(".added") && item["type"] == "function_call" {
                            cx.reply().call(
                                [oi, 0],
                                &item["call_id"],
                                &item["name"],
                                item["arguments"].as_str().unwrap_or_default(),
                            );
                        }
                        restore_item(item, cx, oi, false, &self.scope)?;
                    }
                }
                "response.created"
                | "response.in_progress"
                | "response.completed"
                | "response.failed"
                | "response.incomplete"
                | "response.cancelled" => {
                    if !matches!(kind.as_str(), "response.created" | "response.in_progress") {
                        self.flush(cx, |_| true, &mut out)?;
                    }
                    if let Some(response) = v.get_mut("response") {
                        snapshot(response, cx, false, &self.scope)?;
                        self.done |= kind == "response.completed"
                            && ev.event.as_deref().is_none_or(|name| name == kind)
                            && response["status"] == "completed"
                            && response["error"].is_null()
                            && response["incomplete_details"].is_null()
                            && v["error"].is_null();
                    }
                }
                "error" => {
                    cx.record_token_usage(&json!({"type":"error"}));
                    self.flush(cx, |_| true, &mut out)?;
                }
                _ => {}
            }
        }
        out.push(self.emit(ev.event.as_deref(), &mut v));
        Ok(out)
    }
    fn end(&mut self, cx: &mut Cx<'_>) -> anyhow::Result<Vec<String>> {
        let mut out = Vec::new();
        self.flush(cx, |_| true, &mut out)?;
        Ok(out)
    }
}
