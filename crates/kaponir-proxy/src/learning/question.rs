//! Coalesce proxy calls belonging to the same human turn. Pending text is
//! encrypted with the job. A claimed batch stays immutable until it succeeds.
use super::{
    Job, JobState, MAX_SOURCE, Settings, bounded_message_text, digest, put, queue_has_room, record,
    store_job,
};
use crate::conversation::{Turn, human_block, tool_result};
use crate::traffic::Event;
use kaponir_vault::SqliteVault;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeSet, time::Duration};

mod window;

pub(crate) struct Capture {
    messages: Value,
    pub answer: Answer,
    pub(crate) commands: crate::chat_commands::Active,
}

impl Capture {
    // Used only by the local event transaction to derive a vault reference.
    pub(crate) fn bind_session(&mut self, session: &str) {
        if self.messages["session_events"].is_array() {
            self.messages["memory_session"] = Value::String(session.to_owned());
        }
    }

    pub(crate) fn record_plain_user(&mut self) {
        if let Some(input) = self.messages.as_object_mut() {
            input.insert("exact_openai_user".into(), Value::Bool(true));
        }
    }

    pub(crate) fn into_input(mut self) -> Value {
        if self.messages.is_object() {
            let mut exact = self.messages["exact_openai_user"] == true;
            if let Some(parts) = self.messages["parts"].as_array_mut() {
                for part in parts {
                    if let Some(Value::String(s)) = part.get_mut("content") {
                        exact &= !exact || !self.commands.may_match(s);
                        self.commands.redact_for_learning(s);
                    }
                }
            }
            if !exact || self.commands.may_match(&self.answer.text) {
                self.messages
                    .as_object_mut()
                    .unwrap()
                    .remove("exact_openai_user");
            }
            self.commands.redact_for_learning(&mut self.answer.text);
            for key in ["session_events", "previous_exchange"] {
                for part in self
                    .messages
                    .get_mut(key)
                    .and_then(Value::as_array_mut)
                    .into_iter()
                    .flatten()
                {
                    if let Some(Value::String(text)) = part.get_mut(1) {
                        self.commands.redact_for_learning(text);
                    }
                }
            }
            self.messages["answer"] = Value::String(self.answer.text);
            self.messages["answer_truncated"] = Value::Bool(self.answer.truncated);
        }
        self.messages
    }
}

/// The learning source has its own size limit. The shorter diagnostic excerpt
/// displayed by the traffic inspector must not cut off the end of an answer.
#[derive(Default)]
pub(crate) struct Answer {
    text: String,
    block: Option<u64>,
    truncated: bool,
}

impl Answer {
    pub(crate) fn append(&mut self, slot: [u64; 2], wire: &str) {
        if slot[0] != 0 || wire.is_empty() || self.truncated {
            return;
        }
        let separator = self.block.is_some_and(|block| block != slot[1]);
        self.block = Some(slot[1]);
        if separator && self.text.len() < MAX_SOURCE {
            self.text.push('\n');
        }
        let remaining = MAX_SOURCE - self.text.len();
        self.truncated = crate::conversation::append_bounded(&mut self.text, wire, remaining);
    }
}

const IDLE_MS: u64 = 60_000;

fn human_message(message: &Value) -> bool {
    let content = &message["content"];
    message["role"] == "user"
        && (content.as_str().is_some_and(|s| !s.trim().is_empty())
            || content
                .as_array()
                .is_some_and(|a| a.iter().any(human_block)))
}

/// Capture once on the proxy path. The current question, its number, and
/// optional context must all use the same structured message boundaries.
pub(crate) fn for_analysis(body: &Value, background: bool) -> Capture {
    Capture {
        messages: capture_parts(&body["messages"], background.then_some(body)),
        answer: Answer::default(),
        commands: Default::default(),
    }
}

#[cfg(test)]
pub(crate) fn capture(messages: &Value) -> Capture {
    Capture {
        messages: capture_parts(messages, None),
        answer: Answer::default(),
        commands: Default::default(),
    }
}

fn capture_parts(messages: &Value, session: Option<&Value>) -> Value {
    let Some(messages) = messages.as_array() else {
        return Value::Null;
    };
    let mut number = 0;
    let mut start = 0;
    let mut previous = None;
    for (i, _) in messages
        .iter()
        .enumerate()
        .filter(|(_, m)| human_message(m))
    {
        previous = (number > 0).then_some(start);
        number += 1;
        start = i;
    }
    let tail = &messages[start..];
    let tools_start = tail
        .iter()
        .rposition(|m| m["role"] == "assistant")
        .map_or(0, |i| i + 1);
    let mut parts = Vec::new();
    let (mut user_bytes, mut tool_bytes) = (MAX_SOURCE, MAX_SOURCE);
    let mut partial = false;
    let mut add = |role: &str, content: &Value| {
        let budget = if role == "user" {
            &mut user_bytes
        } else {
            &mut tool_bytes
        };
        let (text, complete) = bounded_message_text(content, *budget);
        *budget -= text.len();
        partial |= !complete;
        if !text.trim().is_empty() {
            parts.push(json!({"role":role, "content":text}));
        }
    };
    for (index, m) in tail.iter().enumerate() {
        match m["role"].as_str() {
            Some("user") => {
                if let Some(blocks) = m["content"].as_array() {
                    for block in blocks {
                        if index >= tools_start && tool_result(block) {
                            add("tool", &block["content"]);
                        } else if index == 0
                            && matches!(block["type"].as_str(), None | Some("text"))
                        {
                            add("user", &block["text"]);
                        }
                    }
                } else if index == 0 {
                    add("user", &m["content"]);
                }
            }
            Some("tool" | "function") if index >= tools_start => add("tool", &m["content"]),
            _ => {}
        }
    }
    let mut input = json!({"number":number,"parts":parts,"source_complete":!partial});
    if partial {
        input["partial"] = Value::Bool(true);
    }
    if let Some(body) = session {
        let active = if previous.is_some() { tail } else { messages };
        let Some(events) = super::session::transcript(body, active, previous.is_none()) else {
            return json!({"too_large":true});
        };
        input["session_events"] = json!(events);
        if let Some(prev) = previous {
            input["previous_exchange"] = Value::Array(window::previous(&messages[prev..start]));
        }
    }
    input
}

pub(super) fn complete_capture(input: &Value) -> bool {
    input["source_complete"] == true
        && input["partial"] != true
        && input["answer_truncated"] != true
}

#[derive(Clone, Serialize, Deserialize)]
struct Piece {
    event: u64,
    text: String,
    // Old jobs deliberately cannot attest to an incoming user text.
    #[serde(default)]
    user: bool,
    #[serde(default)]
    review_eligible: bool,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Release {
    Answer,
    Inactivity,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Question {
    session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) memory: Option<kaponir_vault::SessionRef>,
    turn_id: String,
    number: usize,
    events: BTreeSet<u64>,
    seen: BTreeSet<String>,
    pending: Vec<Piece>,
    #[serde(default)]
    pending_review: BTreeSet<i64>,
    #[serde(default)]
    current_review: BTreeSet<i64>,
    #[serde(default)]
    reviewed: BTreeSet<i64>,
    // Byte boundaries in Job.source for the current batch, used by findings.
    origins: Vec<(usize, u64)>,
    #[serde(default)]
    user_origins: Vec<(usize, usize, u64)>,
    /// Uniqueness in the deduplicated source is not enough across roles/events.
    #[serde(default)]
    ambiguous_review_provenance: bool,
    pub(super) deadline: u64,
    release: Option<Release>,
    current_release: Option<Release>,
    completed_once: bool,
    processing_ms: u64,
    passes: usize,
    counted: usize,
    partial: bool,
    #[serde(default)]
    capture_complete: bool,
    #[serde(default)]
    pending_snapshot: bool,
    // Only the immutable batch advances the cursor. Arrivals during inference
    // compare against that batch, never against an unclaimed replacement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_window: Option<window::Window>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    window: Option<window::Window>,
    // A structured transcript has message positions, not byte offsets into Job.source.
    // Keep an in-flight batch separate from the next copy of the conversation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pending_event_ids: Vec<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    snapshot_event_ids: Vec<u64>,
    // A message position alone does not prove that the original request
    // consisted of exactly one unmodified, plain OpenAI user message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    snapshot_user_event: Option<u64>,
}

impl Question {
    fn has_pending(&self) -> bool {
        !self.pending.is_empty() || !self.pending_review.is_empty()
    }

    pub(super) fn review_ids(&self) -> &BTreeSet<i64> {
        &self.current_review
    }

    pub(super) fn detector_keys(&self) -> BTreeSet<String> {
        self.reviewed
            .iter()
            .chain(&self.current_review)
            .map(|id| format!("detector:{id}"))
            .collect()
    }

    pub(super) fn summary(&self) -> Value {
        json!({"session_id":self.session_id,"turn_id":self.turn_id,"number":self.number,
            "event_id":self.events.first(),"requests":self.events.len(),"release":self.current_release.or(self.release),
            "passes":self.passes,"partial":self.partial,
            "detector_findings":self.reviewed.len()+self.current_review.len()})
    }

    fn add(&mut self, event: u64, text: &str, user: bool, review_eligible: bool) {
        let normalized = text.trim();
        if !normalized.is_empty() && self.seen.insert(digest(normalized)) {
            self.pending.push(Piece {
                event,
                text: text.into(),
                user,
                review_eligible,
            });
        } else if !normalized.is_empty() {
            self.ambiguous_review_provenance = true;
            if self.events.last().is_some_and(|latest| *latest > event)
                && let Some(part) = self
                    .pending
                    .iter_mut()
                    .find(|p| p.event > event && p.user == user && p.text.trim() == normalized)
            {
                part.event = event;
                part.review_eligible = review_eligible;
            }
        }
    }

    pub(super) fn clear_input(&mut self) {
        self.pending.clear();
        self.pending_snapshot = false;
        self.pending_window = None;
        self.window = None;
        self.memory = None;
        self.pending_event_ids.clear();
        self.snapshot_event_ids.clear();
        self.snapshot_user_event = None;
        self.pending_review.clear();
        self.current_review.clear();
        self.origins.clear();
        self.user_origins.clear();
    }

    pub(super) fn user_origin(
        &self,
        start: usize,
        end: usize,
        event: u64,
    ) -> Option<(usize, usize)> {
        if self.ambiguous_review_provenance {
            return None;
        }
        self.user_origins.iter().find_map(|&(lo, hi, id)| {
            (id == event && lo <= start && start < end && end <= hi).then_some((lo, hi))
        })
    }

    pub(super) fn origin_at(&self, offset: usize) -> Option<u64> {
        self.origins
            .iter()
            .find(|(end, _)| *end > offset)
            .map(|(_, event)| *event)
    }

    pub(super) fn snapshot_origin(&self, position: usize) -> Option<u64> {
        if position <= self.context_len() {
            return None;
        }
        self.snapshot_event_ids
            .get(position.checked_sub(1)?)
            .copied()
    }

    pub(super) fn context_len(&self) -> usize {
        self.window.as_ref().map_or(0, |w| w.context)
    }

    pub(super) fn turn_position(&self, position: usize) -> Option<usize> {
        let w = self.window.as_ref()?;
        (position > w.context).then(|| w.skipped + (position - w.context))
    }

    pub(super) fn exact_snapshot_user(&self, event: u64) -> bool {
        self.snapshot_user_event == Some(event) && self.snapshot_origin(1) == Some(event)
    }

    fn replace_snapshot(
        &mut self,
        event: u64,
        batch: window::Batch<'_>,
        exact_user: bool,
    ) -> anyhow::Result<()> {
        // Only an unchanged prefix is known to have crossed the proxy earlier.
        // Equal values later in the transcript can belong to different calls.
        let shared = if self.pending_snapshot
            && self.pending_window.as_ref().is_none_or(|w| {
                w.skipped == batch.window.skipped && w.context == batch.window.context
            })
            && let [previous] = self.pending.as_slice()
        {
            let old: Vec<Value> = serde_json::from_str(&previous.text)?;
            old.iter()
                .zip(batch.events.iter().copied())
                .take_while(|(a, b)| a == b)
                .count()
        } else {
            0
        };
        self.pending_event_ids.truncate(shared);
        self.pending_event_ids.resize(batch.events.len(), event);
        self.pending_window = Some(batch.window);
        self.pending = vec![Piece {
            event,
            text: batch.text,
            user: false,
            review_eligible: exact_user,
        }];
        self.pending_snapshot = true;
        self.capture_complete = true;
        Ok(())
    }
}

pub(super) fn answer<'a>(event: &Event, input: &'a Value) -> Option<&'a str> {
    if event.usage.answer_finished == Some(false)
        || ((event.streaming || event.outcome != "ok") && event.usage.answer_finished != Some(true))
        || event.usage.primary_tool_call
    {
        return None;
    }
    input["answer"].as_str().filter(|s| !s.trim().is_empty())
}

pub(super) fn encode_snapshot(
    input: &Value,
    answer: Option<&str>,
) -> anyhow::Result<Option<String>> {
    if input["answer_truncated"] == true {
        return Ok(None);
    }
    let Some(events) = input["session_events"].as_array() else {
        return Ok(None);
    };
    // Without a turn there is no place to persist context provenance.
    // Only the active exchange may contribute findings.
    let reply = answer.map(|t| json!(["assistant", t]));
    Ok(match window::select(events, &[], reply.as_ref(), None)? {
        window::Selection::Batch(batch) => Some(batch.text),
        _ => None,
    })
}

pub(super) fn collect(
    v: &SqliteVault,
    settings: &Settings,
    event: &Event,
    turn: &Turn,
    input: &Value,
    now: u64,
) -> anyhow::Result<()> {
    let Some(parts) = input.get("parts").unwrap_or(input).as_array() else {
        return Ok(());
    };
    let id = format!("learning:job:question:{}", turn.id);
    let old = record::<Job>(v, &id)?;
    if old.as_ref().is_some_and(|j| {
        matches!(
            j.state,
            JobState::Cancelled | JobState::Evicted | JobState::Expired
        )
    }) {
        return Ok(());
    }
    let previous_state = old.as_ref().map(|job| job.state);
    let mut job = old.unwrap_or_else(|| {
        let session_id = event
            .session_id
            .clone()
            .unwrap_or_else(|| format!("request-{}", event.id));
        Job {
            name: session_id.clone(),
            id,
            kind: "turn".into(),
            state: JobState::Collecting,
            created: now,
            updated: now,
            revision: settings.revision,
            model: settings.analysis.model.clone(),
            scenario: (!settings.analysis.background).then_some(settings.categorization.scenario),
            attempts: 0,
            extracted: 0,
            request_key: None,
            last_call: None,
            progress: None,
            started: None,
            source: String::new(),
            snapshot: false,
            source_complete: false,
            context: String::new(),
            error: String::new(),
            inference: Vec::new(),
            diagnostics: None,
            question: Some(Question {
                session_id,
                memory: None,
                turn_id: turn.id.clone(),
                number: input["number"].as_u64().unwrap_or(0) as usize,
                events: BTreeSet::new(),
                seen: BTreeSet::new(),
                pending: Vec::new(),
                pending_review: BTreeSet::new(),
                current_review: BTreeSet::new(),
                reviewed: BTreeSet::new(),
                origins: Vec::new(),
                user_origins: Vec::new(),
                ambiguous_review_provenance: false,
                deadline: now + IDLE_MS,
                release: None,
                current_release: None,
                completed_once: false,
                processing_ms: 0,
                passes: 0,
                counted: 0,
                partial: false,
                capture_complete: true,
                pending_snapshot: false,
                pending_window: None,
                window: None,
                pending_event_ids: Vec::new(),
                snapshot_event_ids: Vec::new(),
                snapshot_user_event: None,
            }),
        }
    });
    let q = job.question.as_mut().expect("question job namespace");
    if !q.events.insert(event.id) {
        return Ok(());
    }
    let final_answer = answer(event, input);
    if settings.analysis.background
        && let Some(messages) = input["session_events"].as_array()
    {
        // A replayed history replaces the unclaimed snapshot, never the one
        // being analyzed. Older concurrent completions cannot roll it back.
        if q.events.last() == Some(&event.id) {
            let reply = final_answer.map(|t| json!(["assistant", t]));
            let context = input["previous_exchange"]
                .as_array()
                .map_or(&[][..], Vec::as_slice);
            let selection = if input["answer_truncated"] == true {
                window::Selection::Unavailable
            } else {
                window::select(messages, context, reply.as_ref(), q.window.as_ref())?
            };
            let batch = match selection {
                window::Selection::Batch(batch) => batch,
                // Count a real proxy call even when the analyst has already
                // seen the identical transcript. Leave any later batch intact.
                window::Selection::Unchanged => return store_arrival(v, job, now, previous_state),
                window::Selection::Unavailable => {
                    super::counter(v, |c| c.skipped += 1)?;
                    return Ok(());
                }
            };
            let exact_user = input["exact_openai_user"] == true
                && complete_capture(input)
                && q.events.len() == 1
                && matches!((messages.as_slice(), parts.as_slice()), ([msg], [part])
                    if msg[0] == "user" && part["role"] == "user"
                    && msg[1].is_string() && msg[1] == part["content"]);
            q.replace_snapshot(event.id, batch, exact_user)?;
            if let Some(session) = input["memory_session"].as_str()
                && crate::server::session_tag(session) == q.session_id
            {
                q.memory = Some(v.session_ref(session));
            }
        }
    } else if settings.analysis.background {
        for part in parts {
            if matches!(part["role"].as_str(), Some("user" | "tool" | "function"))
                && let Some(text) = part["content"].as_str()
            {
                let user = part["role"] == "user";
                q.add(
                    event.id,
                    text,
                    user,
                    user && input["exact_openai_user"] == true,
                );
            }
        }
        q.capture_complete &= complete_capture(input);
        q.partial |=
            input["partial"] == true || final_answer.is_some() && input["answer_truncated"] == true;
        if let Some(text) = final_answer {
            q.add(event.id, text, false, false);
        }
    }
    if settings.analysis.review_after_answer() {
        q.pending_review.extend(
            event
                .usage
                .review_ids
                .iter()
                .chain(&event.usage.learning_review_ids)
                .copied()
                .filter(|id| !q.reviewed.contains(id) && !q.current_review.contains(id)),
        );
    }
    if q.events.last() == Some(&event.id) && (q.has_pending() || final_answer.is_some()) {
        q.deadline = now + IDLE_MS;
        q.release = final_answer.is_some().then_some(Release::Answer);
    }
    if previous_state.is_none() && !q.has_pending() {
        return Ok(());
    }
    if q.has_pending()
        && !matches!(job.state, JobState::Running | JobState::Failed)
        && job.source.is_empty()
        && q.current_review.is_empty()
    {
        let ready = q.release.is_some();
        job.requeue();
        job.state = if ready {
            JobState::Queued
        } else {
            JobState::Collecting
        };
        job.revision = settings.revision;
        job.model.clone_from(&settings.analysis.model);
        job.scenario = (!settings.analysis.background).then_some(settings.categorization.scenario);
    }
    store_arrival(v, job, now, previous_state)
}

fn store_arrival(
    v: &SqliteVault,
    mut job: Job,
    now: u64,
    previous_state: Option<JobState>,
) -> anyhow::Result<()> {
    job.updated = now;
    if job.state != JobState::Succeeded && !queue_has_room(v, &job, previous_state)? {
        return Ok(());
    }
    // A later request can arrive while the model is running. Progress is owned
    // by the worker and stored separately, so preserve its latest snapshot.
    if job.state == JobState::Running {
        put(v, &job.id, "learning-job-running", &job)?;
        let key = format!("meta:{}", job.id);
        let mut meta: Value = record(v, &key)?.unwrap_or_default();
        meta["question"] = job
            .question
            .as_ref()
            .map(Question::summary)
            .unwrap_or_default();
        meta["updated"] = json!(now);
        put(v, &key, "learning-job-meta", &meta)
    } else {
        store_job(v, &job)
    }
}

pub(super) fn release_due(
    v: &SqliteVault,
    now: u64,
    active: &BTreeSet<String>,
) -> anyhow::Result<()> {
    let due = v.due_questions(now, 64)?;
    if due.is_empty() {
        return Ok(());
    }
    v.transaction(|| {
        for id in due {
            if id
                .strip_prefix("learning:job:question:")
                .is_some_and(|turn| active.contains(turn))
            {
                v.set_question_deadline(&id, Some(now + 1000))?;
                continue;
            }
            if let Some(mut job) = record::<Job>(v, &id)?
                && job.state == JobState::Collecting
                && let Some(q) = &mut job.question
                && q.deadline <= now
            {
                q.release = Some(Release::Inactivity);
                job.requeue();
                store_job(v, &job)?;
            } else {
                v.set_question_deadline(&id, None)?;
            }
        }
        Ok(())
    })
}

pub(super) fn claim(job: &mut Job) {
    if job.has_claimed_input() {
        return;
    } // retry or process restart
    let Some(q) = &mut job.question else { return };
    job.snapshot = std::mem::take(&mut q.pending_snapshot);
    q.window = q.pending_window.take();
    q.snapshot_event_ids = std::mem::take(&mut q.pending_event_ids);
    q.snapshot_user_event = match q.pending.as_slice() {
        [part] if job.snapshot && part.review_eligible => Some(part.event),
        _ => None,
    };
    q.current_release = q.release;
    q.current_review = std::mem::take(&mut q.pending_review);
    q.pending.sort_by_key(|part| part.event);
    q.origins.clear();
    q.user_origins.clear();
    for part in &q.pending {
        if job.source.len() + usize::from(!job.source.is_empty()) + part.text.len() > MAX_SOURCE {
            break;
        }
        if !job.source.is_empty() {
            job.source.push('\n');
        }
        let start = job.source.len();
        job.source.push_str(&part.text);
        q.origins.push((job.source.len(), part.event));
        if part.user && part.review_eligible {
            q.user_origins.push((start, job.source.len(), part.event));
        }
    }
    q.pending.drain(..q.origins.len());
    job.source_complete = q.capture_complete
        && q.passes == 0
        && q.pending.is_empty()
        && matches!(q.current_release, Some(Release::Answer));
}

/// Reload arrivals accepted during inference. A late continuation reuses this
/// job's URL and findings, and only unread material enters its next pass.
pub(super) fn finish(
    job: &mut Job,
    current: Option<Question>,
    succeeded: bool,
    elapsed: Duration,
) -> (Option<Duration>, usize) {
    job.question = current;
    let Some(q) = &mut job.question else {
        return (succeeded.then_some(elapsed), job.extracted);
    };
    if !succeeded {
        return (None, 0);
    }
    q.processing_ms += elapsed.as_millis() as u64;
    q.reviewed.append(&mut q.current_review);
    let completion_time =
        (!q.has_pending() && !q.completed_once).then(|| Duration::from_millis(q.processing_ms));
    q.completed_once |= completion_time.is_some();
    let batch_release = q.current_release.take();
    if !q.has_pending() {
        q.release = batch_release.or(q.release);
        q.memory = None;
    }
    let extracted = job.extracted.saturating_sub(q.counted);
    q.counted = job.extracted;
    q.passes += 1;
    q.snapshot_event_ids.clear();
    q.snapshot_user_event = None;
    q.origins.clear();
    q.user_origins.clear();
    if q.has_pending() {
        if q.deadline <= job.updated && q.release.is_none() {
            q.release = Some(Release::Inactivity);
        }
        let collecting = q.release.is_none();
        job.requeue();
        if collecting {
            job.state = JobState::Collecting;
        }
    }
    (completion_time, extracted)
}

#[cfg(test)]
mod tests {
    use super::super::{Learning, list};
    use super::*;
    use crate::traffic::{EventInspector, Usage};

    fn vault() -> SqliteVault {
        SqliteVault::open_in_memory(&[47; 32]).unwrap()
    }

    fn step(
        v: &SqliteVault,
        call: u64,
        time: u64,
        messages: &Value,
        finished: bool,
        visible: &str,
    ) -> String {
        let turn = Turn::from_payload("session", &json!({"messages":messages})).unwrap();
        let id = format!("learning:job:question:{}", turn.id);
        let mut event:Event=serde_json::from_value(json!({"id":call,"time_ms":time,"provider":"openai","status":200,
            "outcome":"ok","duration_ms":1,"sent":true,"usage":Usage::default(),"session_id":"session"})).unwrap();
        event.streaming = true;
        event.usage.record_finish(finished);
        let mut input = capture(messages);
        input.answer.append([0, 0], visible);
        collect(
            v,
            &Settings::default(),
            &event,
            &turn,
            &input.into_input(),
            time,
        )
        .unwrap();
        id
    }

    fn read(v: &SqliteVault, id: &str) -> Job {
        record(v, id).unwrap().unwrap()
    }

    fn start_job(v: &SqliteVault, id: &str) -> Job {
        let mut job = read(v, id);
        assert_eq!(job.state, JobState::Queued);
        claim(&mut job);
        job.state = JobState::Running;
        store_job(v, &job).unwrap();
        job
    }

    fn complete(v: &SqliteVault, job: &mut Job, time: u64) -> (bool, usize) {
        job.updated = time;
        job.source.clear();
        job.state = JobState::Succeeded;
        let (elapsed, extracted) = finish(
            job,
            read(v, &job.id).question,
            true,
            Duration::from_millis(10),
        );
        store_job(v, job).unwrap();
        (elapsed.is_some(), extracted)
    }

    #[test]
    fn completed_provider_answers_do_not_depend_on_inspector_or_server_tools() {
        let st = crate::State::new(
            kaponir_core::Engine::builder([4; 32]).build().unwrap(),
            vault(),
            "test",
            crate::ProxyConfig::default(),
        )
        .unwrap();
        let mut event: Event =
            serde_json::from_value(json!({"id":1,"time_ms":100,"provider":"openai",
            "status":200,"outcome":"ok","duration_ms":1,"sent":true,"usage":Usage::default()}))
            .unwrap();
        let input = json!({"answer":"A finished fixture answer"});
        for (mut body, anthropic, complete) in [
            (
                json!({"choices":[{"finish_reason":"stop","message":{"content":"A finished fixture answer","function_call":null,"tool_calls":null}}]}),
                false,
                true,
            ),
            (
                json!({"choices":[{"finish_reason":"function_call","message":{"function_call":{"name":"fixture","arguments":"{}"}}}]}),
                false,
                false,
            ),
            (
                json!({"stop_reason":"end_turn","content":[
                    {"type":"server_tool_use","id":"srvtool_fixture","name":"fixture_search","input":{"query":"rain"}},
                    {"type":"web_search_tool_result","tool_use_id":"srvtool_fixture","content":[]},
                    {"type":"text","text":"A finished fixture answer"}
                ]}),
                true,
                true,
            ),
            (
                json!({"stop_reason":"tool_use","content":[
                    {"type":"tool_use","id":"tool_fixture","name":"fixture","input":{}}
                ]}),
                true,
                false,
            ),
        ] {
            let (_, usage) = st
                .with_usage("fixture", false, |cx| {
                    if anthropic {
                        crate::anthropic::restore_response(&mut body, cx)
                    } else {
                        crate::openai::restore_response(&mut body, cx)
                    }
                })
                .unwrap();
            event.usage = usage;
            assert!(event.inspector.is_none());
            assert_eq!(answer(&event, &input).is_some(), complete);
            assert_eq!(event.usage.primary_tool_call, !complete);
        }
    }

    #[test]
    fn deferred_detector_review_reuses_the_question_job() {
        let v = vault();
        let mut settings = Settings::default();
        settings.analysis.background = false;
        settings.analysis.auto_review = true;
        settings.analysis.review_timing = super::super::ReviewTiming::AfterAnswer;
        let input = json!({"parts": [{"role":"user","content":"do not retain this"}]});
        let turn = Turn::from_payload("session", &json!({"messages":input["parts"]})).unwrap();
        let id = format!("learning:job:question:{}", turn.id);
        let mut event: Event = serde_json::from_value(json!({"id":1,"time_ms":100,"provider":"openai",
            "status":200,"outcome":"ok","duration_ms":1,"sent":true,"usage":Usage::default(),"session_id":"session"})).unwrap();
        event.inspector = Some(EventInspector::default());
        event.usage.review_ids = vec![42, 43];
        collect(&v, &settings, &event, &turn, &input, 100).unwrap();
        assert_eq!(read(&v, &id).state, JobState::Collecting);
        release_due(&v, 101, &BTreeSet::new()).unwrap();
        assert_eq!(read(&v, &id).state, JobState::Collecting);

        event.id = 2;
        event.usage.review_ids = vec![43, 44];
        collect(
            &v,
            &settings,
            &event,
            &turn,
            &json!({"parts":[],"answer":"done"}),
            110,
        )
        .unwrap();
        let mut job = start_job(&v, &id);
        assert!(job.source.is_empty());
        assert_eq!(
            *job.question.as_ref().unwrap().review_ids(),
            BTreeSet::from([42, 43, 44])
        );
        assert_eq!(complete(&v, &mut job, 120), (true, 0));

        event.id = 3;
        event.usage.review_ids = vec![43, 45];
        collect(&v, &settings, &event, &turn, &input, 130).unwrap();
        release_due(&v, 130 + IDLE_MS, &BTreeSet::new()).unwrap();
        let job = start_job(&v, &id);
        assert_eq!(
            *job.question.as_ref().unwrap().review_ids(),
            BTreeSet::from([45])
        );
    }

    #[test]
    fn snapshot_review_provenance_requires_one_attested_plain_message() {
        let body = json!({"messages":[{"role":"user","content":"Проект \"Cedar\""}]});
        let turn = Turn::from_payload("session", &body).unwrap();
        let id = format!("learning:job:question:{}", turn.id);
        for case in [
            "plain",
            "no_attestation",
            "partial",
            "changed",
            "tool",
            "replay",
        ] {
            let v = vault();
            let mut capture = for_analysis(&body, true);
            if case != "no_attestation" {
                capture.record_plain_user();
            }
            capture.answer.append([0, 0], "done");
            let mut input = capture.into_input();
            match case {
                "partial" => input["partial"] = json!(true),
                "changed" => input["session_events"][0][1] = json!("changed"),
                "tool" => input["session_events"][0][0] = json!("tool_result#t1"),
                _ => {}
            }
            let mut event: Event = serde_json::from_value(json!({"id":1,"time_ms":100,
                "provider":"openai","status":200,"outcome":"ok","duration_ms":1,
                "sent":true,"usage":Usage::default(),"session_id":"session"}))
            .unwrap();
            collect(&v, &Settings::default(), &event, &turn, &input, 100).unwrap();
            if case == "replay" {
                event.id = 2;
                collect(&v, &Settings::default(), &event, &turn, &input, 101).unwrap();
            }
            start_job(&v, &id);
            let mut restored = read(&v, &id);
            let q = restored.question.as_mut().unwrap();
            assert_eq!(q.exact_snapshot_user(1), case == "plain", "{case}");
            assert!(!q.exact_snapshot_user(2));
            q.clear_input();
            assert!(!q.exact_snapshot_user(1));
        }
        assert!(super::super::unique_review_value("cedar\ndone", "Cedar"));
        assert!(!super::super::unique_review_value("cedar\ncedar", "Cedar"));
        assert!(!super::super::unique_review_value("aaa", "aa"));
    }

    #[test]
    fn bounded_previous_exchange_excludes_old_tools_and_hidden_fields() {
        let body = json!({"system":"old policy", "messages":[
            {"role":"user","content":"first"},
            {"role":"assistant","content":"reply"},
            {"role":"user","content":[{"type":"text","text":"previous"},
                {"type":"document","source":{"type":"text","data":"old file"}}]},
            {"role":"assistant","tool_calls":[{"id":"a","function":{"arguments":"old args"}}]},
            {"role":"tool","tool_call_id":"a","content":"x".repeat(MAX_SOURCE + 10)},
            {"role":"assistant","content":[{"type":"thinking","text":"private"},
                {"type":"text","text":"short reply"},{"type":"text","text":"я".repeat(2048)}]},
            {"role":"user","content":"current"},
            {"role":"assistant","content":[{"type":"tool_use","id":"b","input":{"x":1}}]},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"b","content":"new result"}]}
        ]});
        let captured = for_analysis(&body, true).into_input();
        assert_eq!(
            captured["previous_exchange"],
            json!([["user", "previous"], ["assistant", "short reply"]])
        );
        assert_eq!(
            captured["session_events"],
            json!([
                ["user", "current"],
                ["tool_call#t1", r#"{"x":1}"#],
                ["tool_result#t1", "new result"]
            ])
        );
        assert_eq!(captured["number"], 3);
        assert!(captured.to_string().len() < 1024);
    }

    #[test]
    fn late_tools_use_claimed_prefix_across_restart_and_edits() {
        let v = vault();
        let mut body = json!({"messages":[
            {"role":"user","content":"previous"},
            {"role":"assistant","content":"reply"},
            {"role":"user","content":"current"},
            {"role":"assistant","tool_calls":[{"id":"a","function":{"arguments":"{}"}}]},
            {"role":"tool","tool_call_id":"a","content":"old result"}
        ]});
        let turn = Turn::from_payload("session", &body).unwrap();
        let id = format!("learning:job:question:{}", turn.id);
        let send = |call: u64, body: &Value, answer: &str| {
            assert_eq!(turn.id, Turn::from_payload("session", body).unwrap().id);
            let mut input = for_analysis(body, true);
            input.answer.append([0, 0], answer);
            let mut event: Event = serde_json::from_value(json!({"id":call,"time_ms":call,
                "provider":"openai","status":200,"outcome":"ok","duration_ms":1,
                "sent":true,"usage":Usage::default(),"session_id":"session"}))
            .unwrap();
            event.streaming = true;
            event.usage.record_finish(!answer.is_empty());
            collect(
                &v,
                &Settings::default(),
                &event,
                &turn,
                &input.into_input(),
                call,
            )
            .unwrap();
        };
        send(1, &body, "");
        assert_eq!(read(&v, &id).state, JobState::Collecting);
        release_due(&v, IDLE_MS + 1, &BTreeSet::new()).unwrap();
        let first = start_job(&v, &id);
        let q = first.question.as_ref().unwrap();
        assert_eq!(q.context_len(), 2);
        assert_eq!(q.snapshot_origin(1), None);
        assert_eq!(q.snapshot_origin(3), Some(1));
        assert_eq!(q.turn_position(5), Some(3));
        body["messages"].as_array_mut().unwrap().extend([
            json!({"role":"assistant","tool_calls":[{"id":"b","function":{"arguments":"new args"}}]}),
            json!({"role":"tool","tool_call_id":"b","content":"new result"})
        ]);
        send(2, &body, "");
        send(3, &body, "done");
        // Restart with an immutable pass and unclaimed arrivals. Retrying
        // must never advance the prefix until that pass completes.
        Learning::load(&v).unwrap();
        let mut restored = start_job(&v, &id);
        assert_eq!(first.source, restored.source);
        assert_eq!(complete(&v, &mut restored, 4), (false, 0));
        let mut next = start_job(&v, &id);
        assert_eq!(
            serde_json::from_str::<Value>(&next.source).unwrap(),
            json!([
                ["user", "current"],
                ["tool_call#t2", "new args"],
                ["tool_result#t2", "new result"],
                ["assistant", "done"]
            ])
        );
        let q = next.question.as_ref().unwrap();
        assert_eq!(q.snapshot_origin(1), None);
        assert_eq!(q.snapshot_origin(3), Some(2));
        assert_eq!(q.snapshot_origin(4), Some(3));
        assert_eq!(q.turn_position(3), Some(5));
        assert_eq!(complete(&v, &mut next, 5), (true, 0));
        send(6, &body, "done");
        let replay = read(&v, &id);
        assert_eq!(replay.state, JobState::Succeeded);
        assert_eq!(replay.question.unwrap().summary()["requests"], 4);
        body["messages"][4]["content"] = json!("edited");
        send(7, &body, "done");
        let edited = start_job(&v, &id);
        assert!(edited.source.contains("edited"));
        assert_eq!(edited.question.unwrap().turn_position(5), Some(3));
    }

    #[test]
    fn snapshot_keeps_request_links_only_for_the_unchanged_prefix() {
        let v = vault();
        let input = json!({"messages":[{"role":"user","content":"read both"}]});
        let turn = Turn::from_payload("session", &input).unwrap();
        let id = format!("learning:job:question:{}", turn.id);
        let mut captured = for_analysis(&input, true).into_input();
        for n in 1..=3 {
            let event: Event = serde_json::from_value(json!({"id":n,"time_ms":n,
                "provider":"openai","status":200,"outcome":"ok","duration_ms":1,
                "sent":true,"usage":Usage::default(),"session_id":"session"}))
            .unwrap();
            captured["session_events"]
                .as_array_mut()
                .unwrap()
                .push(json!(["tool_result#t1", "same"]));
            if n == 3 {
                captured["session_events"][2][1] = json!("edited");
                captured["answer"] = json!("done");
            }
            collect(&v, &Settings::default(), &event, &turn, &captured, n).unwrap();
        }
        let job = start_job(&v, &id);
        let q = job.question.unwrap();
        assert_eq!(q.snapshot_event_ids, [1, 1, 3, 3, 3]);
        assert_eq!(q.snapshot_origin(0), None);
        assert_eq!(q.snapshot_origin(2), Some(1));
        assert_eq!(q.snapshot_origin(6), None);
    }

    #[test]
    fn question_tool_chain_has_one_batch_and_one_source_per_finding() {
        let v = vault();
        let user = json!({"role":"user","content":"read the project"});
        let call =
            json!({"role":"assistant","content":"internal commentary","tool_calls":[{"id":"a"}]});
        let tool = json!({"role":"tool","tool_call_id":"a","content":"CedarTool"});
        let id = step(&v, 1, 100, &json!([user]), false, "intermediate commentary");
        assert_eq!(read(&v, &id).state, JobState::Collecting);
        assert_eq!(v.app_record_count("learning-job-queued").unwrap(), 0);
        assert_eq!(id, step(&v, 2, 110, &json!([user, call, tool]), false, ""));
        let final_input = json!([user,call,tool,call,{"role":"tool","content":"second tool"}]);
        assert_eq!(
            id,
            step(&v, 3, 120, &final_input, true, "visible final answer")
        );
        step(&v, 3, 125, &final_input, true, "visible final answer");
        let mut job = start_job(&v, &id);
        assert_eq!(
            job.source,
            "read the project\nCedarTool\nsecond tool\nvisible final answer"
        );
        let q = job.question.as_ref().unwrap();
        assert_eq!(q.origin_at(job.source.find("CedarTool").unwrap()), Some(2));
        assert_eq!(q.summary()["requests"], 3);
        let meta: Value = record(&v, &format!("meta:{id}")).unwrap().unwrap();
        assert!(!meta.to_string().contains("CedarTool"));
        assert_eq!(complete(&v, &mut job, 130), (true, 0));
        assert!(
            !String::from_utf8(v.app_record(&id).unwrap().unwrap())
                .unwrap()
                .contains("CedarTool")
        );
        assert_eq!(
            id,
            step(&v, 4, 140, &final_input, true, "visible final answer")
        );
        assert_eq!(read(&v, &id).state, JobState::Succeeded);
        let next = step(
            &v,
            5,
            150,
            &json!([user,call,tool,{"role":"user","content":"another question"}]),
            true,
            "another answer",
        );
        assert_ne!(id, next);
        assert_eq!(
            start_job(&v, &next).source,
            "another question\nanother answer"
        );
    }

    #[test]
    fn inactivity_restart_and_continuation_during_inference_keep_unseen_text() {
        let v = vault();
        let user = json!({"role":"user","content":"old input"});
        let id = step(&v, 10, 100, &json!([user]), false, "");
        let active = BTreeSet::from([read(&v, &id).question.unwrap().turn_id]);
        release_due(&v, 100 + IDLE_MS - 1, &BTreeSet::new()).unwrap();
        assert_eq!(read(&v, &id).state, JobState::Collecting);
        release_due(&v, 100 + IDLE_MS, &active).unwrap();
        assert_eq!(read(&v, &id).state, JobState::Collecting);
        // A restart retains both the pending input and the wall-clock deadline.
        Learning::load(&v).unwrap();
        release_due(&v, 1100 + IDLE_MS, &BTreeSet::new()).unwrap();
        let mut first = start_job(&v, &id);
        assert_eq!(first.source, "old input");
        assert_eq!(
            first.question.as_ref().unwrap().summary()["release"],
            "inactivity"
        );
        let history = json!([user,{"role":"assistant","content":null},{"role":"tool","content":"new result"}]);
        step(&v, 11, 1200 + IDLE_MS, &history, true, "final");
        assert_eq!(read(&v, &id).source, "old input");
        assert_eq!(complete(&v, &mut first, 1300 + IDLE_MS), (false, 0));
        let second = start_job(&v, &id);
        assert_eq!(second.source, "new result\nfinal");
        // A process interrupted after claiming replays the same immutable batch.
        Learning::load(&v).unwrap();
        let mut second = start_job(&v, &id);
        assert_eq!(second.source, "new result\nfinal");
        second.extracted = 2;
        assert_eq!(complete(&v, &mut second, 1500 + IDLE_MS), (true, 2));
        step(&v, 12, 1800 + IDLE_MS, &history, true, "later answer");
        assert_eq!(start_job(&v, &id).source, "later answer");
        assert_eq!(list::<Value>(&v, "learning-job-meta", 10).unwrap().len(), 1);
    }

    #[test]
    fn anthropic_blocks_do_not_turn_tool_results_reasoning_or_images_into_questions() {
        let user = json!({"role":"user","content":[{"type":"image","source":{"data":"binary"}},{"type":"text","text":"question"}]});
        let history = json!([{"role":"user","content":"older question"},{"role":"assistant","content":"old answer"},user,
            {"role":"assistant","content":[{"type":"thinking","thinking":"scratchpad"},{"type":"tool_use","id":"a","input":{"text":"arguments"}}]},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"a","content":[{"type":"text","text":"tool result"},{"type":"image","source":{"data":"binary"}}]}]}]);
        let input = capture_parts(&history, None);
        assert_eq!(
            input,
            json!({"number":2,"parts":[{"role":"user","content":"question"},{"role":"tool","content":"tool result"}],"source_complete":true})
        );
        let v = vault();
        let id = step(&v, 7, 100, &history, true, "done");
        assert_eq!(start_job(&v, &id).source, "question\ntool result\ndone");
    }

    #[test]
    fn late_earlier_request_cannot_reopen_a_completed_answer_or_lose_its_tool() {
        let v = vault();
        let user = json!({"role":"user","content":"q"});
        let id = step(&v, 12, 100, &json!([user]), true, "answer");
        step(
            &v,
            11,
            120,
            &json!([user,{"role":"tool","content":"earlier output"}]),
            false,
            "",
        );
        assert_eq!(start_job(&v, &id).source, "q\nearlier output\nanswer");
    }

    #[test]
    fn switching_models_preserves_collecting_and_discard_forgets_pending_content() {
        use super::super::settings_api::{QueueAction, queue_counts, switch_queue};
        let v = vault();
        let messages = json!([{"role":"user","content":"a pending question"}]);
        let id = step(&v, 1, 100, &messages, false, "");
        let engine = kaponir_core::Engine::builder([11; 32]).build().unwrap();
        let mut settings = Settings::default();
        settings.revision += 1;
        settings.analysis.provider = "api".into();
        settings.analysis.model = "next model".into();
        assert_eq!(queue_counts(&v).unwrap().0, 1);
        switch_queue(&v, &settings, QueueAction::Transfer, None, &engine).unwrap();
        let job = read(&v, &id);
        assert_eq!(
            (job.state, job.model.as_str()),
            (JobState::Collecting, "next model")
        );
        assert_eq!(
            v.due_questions(100 + IDLE_MS, 10).unwrap(),
            std::slice::from_ref(&id)
        );
        settings.revision += 1;
        switch_queue(&v, &settings, QueueAction::Discard, None, &engine).unwrap();
        assert!(v.due_questions(100 + IDLE_MS, 10).unwrap().is_empty());
        assert!(
            !String::from_utf8(v.app_record(&id).unwrap().unwrap())
                .unwrap()
                .contains("a pending question")
        );
        step(&v, 2, 200, &messages, true, "late answer");
        assert_eq!(read(&v, &id).state, JobState::Cancelled);
        assert_eq!(queue_counts(&v).unwrap().0, 0);
    }

    #[test]
    fn large_tool_results_do_not_hide_the_question_or_the_final_reply() {
        let v = vault();
        let output = "a".repeat(MAX_SOURCE + 20);
        let messages =
            json!([{"role":"user","content":"read file"},{"role":"tool","content":output}]);
        let id = step(&v, 1, 100, &messages, true, "final answer");
        let mut first = start_job(&v, &id);
        assert_eq!(first.source, "read file");
        assert_eq!(first.question.as_ref().unwrap().summary()["partial"], true);
        assert_eq!(complete(&v, &mut first, 110), (false, 0));
        let mut second = start_job(&v, &id);
        assert_eq!(second.source.len(), MAX_SOURCE);
        assert_eq!(complete(&v, &mut second, 120), (false, 0));
        let mut last = start_job(&v, &id);
        assert_eq!(last.source, "final answer");
        assert_eq!(complete(&v, &mut last, 130), (true, 0));
    }

    #[test]
    fn visible_answer_uses_its_own_utf8_budget_and_only_the_first_choice() {
        let mut answer = Answer::default();
        answer.append([1, 0], "alternate");
        answer.append([0, 0], &"a".repeat(40_000));
        answer.append([0, 0], "after the inspector limit");
        answer.append([0, 1], "second block");
        assert!(
            answer
                .text
                .ends_with("after the inspector limit\nsecond block")
        );
        assert!(!answer.text.contains("alternate"));
        answer.append([0, 1], &"я".repeat(MAX_SOURCE / 2));
        assert!(answer.truncated && (MAX_SOURCE - 1..=MAX_SOURCE).contains(&answer.text.len()));
    }
}
