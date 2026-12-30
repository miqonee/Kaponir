//! Телеметрия прокси-трафика, поэтапные тайминги (Latency Waterfall), диагностика ошибок
//! и снимки Request Inspector (хранятся в зашифрованном Vault + кольцевом буфере RAM).
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const MAX_INSPECTOR_CHARS: usize = 32_768;
const MAX_ITEMS_PER_EVENT: usize = 128;

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn cap_str(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut cut = max_bytes;
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}… [truncated]", &s[..cut])
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ReplacementItem {
    pub token: String,
    pub kind: String,
    pub category: String,
    pub original: String,
    #[serde(default)]
    pub verdict: String,
    #[serde(default)]
    pub from_cache: bool,
    #[serde(default)]
    pub recognizer: Option<String>,
    #[serde(default)]
    pub origin: Option<kaponir_core::Origin>,
    #[serde(default)]
    pub evidence: Vec<kaponir_core::Evidence>,
    #[serde(default)]
    pub probability: Option<f32>,
    #[serde(default)]
    pub protected: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StageTimings {
    /// Парсинг JSON + локальное маскирование входа (микросекунды).
    pub mask_us: u64,
    /// Классификатор / S1 (микросекунды).
    pub classifier_us: u64,
    /// Чистое время ожидания ответа от внешнего провайдера LLM (микросекунды).
    pub upstream_us: u64,
    /// Обратная демаскировка ответа / потока (микросекунды).
    pub restore_us: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TurnExcerpt {
    pub original: String,
    pub masked: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EventInspector {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) images: Option<crate::image_protection::Audit>,
    pub model: String,
    #[serde(deserialize_with = "crate::image_protection::wire::legacy_snapshot")]
    pub original_request: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) original_blocks: Vec<[usize; 2]>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) masked_blocks: Vec<[usize; 2]>,
    /// UTF-8 byte offset of the final user message header in the retained transcript.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_user_offset: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_span: Option<[usize; 2]>,
    #[serde(deserialize_with = "crate::image_protection::wire::legacy_snapshot")]
    pub masked_request: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub masked_last_user_offset: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub masked_user_span: Option<[usize; 2]>,
    /// Retain the question separately when a long system prompt or tool history
    /// pushes it outside the bounded inspector snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_excerpt: Option<TurnExcerpt>,
    #[serde(default)]
    #[serde(deserialize_with = "crate::image_protection::wire::legacy_snapshot")]
    pub masked_payload_json: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) tool_results: Vec<crate::conversation::ToolResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) reply: Option<crate::conversation::Reply>,
    pub raw_response: String,
    pub restored_response: String,
}

impl EventInspector {
    fn masked_question_span(&self) -> Option<[usize; 2]> {
        self.masked_user_span.or_else(|| {
            let offset = self.masked_last_user_offset?;
            let prefix = "[user]\n";
            self.masked_request
                .get(offset..)?
                .starts_with(prefix)
                .then_some([offset + prefix.len(), self.masked_request.len()])
        })
    }

    pub(crate) fn question_background(
        &self,
    ) -> Option<crate::conversation::BackgroundPresentation> {
        let text = if let Some(excerpt) = &self.turn_excerpt {
            &excerpt.original
        } else {
            // The legacy last-user offset alone does not delimit a complete body.
            let [start, end] = self.user_span?;
            self.original_request.get(start..end)?
        };
        let mut result = crate::conversation::background_presentation(text)?;
        let masked = if let Some(excerpt) = &self.turn_excerpt {
            Some(excerpt.masked.as_str())
        } else {
            self.masked_user_span
                .and_then(|[start, end]| self.masked_request.get(start..end))
        };
        let masked = masked
            .and_then(crate::conversation::background_presentation)
            .filter(|masked| masked.blocks.len() == result.blocks.len());
        // The sidebar is a protected preview. Do not surface a code whose
        // corresponding value is masked or whose association is unverified.
        for (index, block) in result.blocks.iter_mut().enumerate() {
            if !masked
                .as_ref()
                .is_some_and(|masked| masked.blocks[index].exit_code == block.exit_code)
            {
                block.exit_code = None;
            }
        }
        if self.images.as_ref().is_some_and(|images| {
            images
                .attachments
                .iter()
                .any(|attachment| attachment.role == "user" && attachment.latest)
        }) {
            result.standalone = false;
        }
        Some(result)
    }

    pub(crate) fn question_preview(&self) -> Option<String> {
        let question = if let Some(excerpt) = &self.turn_excerpt {
            &excerpt.masked
        } else {
            let [start, end] = self.masked_question_span()?;
            self.masked_request.get(start..end)?
        };
        let mut chars = question.trim().chars();
        let preview: String = chars.by_ref().take(90).collect();
        let mut preview = preview.split_whitespace().collect::<Vec<_>>().join(" ");
        if chars.next().is_some() {
            preview.push('…');
        }
        (!preview.is_empty()).then_some(preview)
    }

    /// Records without a parseable wire payload can still have a trusted
    /// question boundary. Link identical retained prefixes only, within the session.
    fn retained_turn(&self, session: &str) -> Option<crate::conversation::Turn> {
        let [start, end] = self.masked_question_span()?;
        let prefix = self.masked_request.get(..end)?;
        let question = self.masked_request.get(start..end)?;
        if question.is_empty() || prefix.ends_with("… [truncated]") {
            return None;
        }
        let mut hash = blake3::Hasher::new_derive_key("Kaponir retained conversation prefix v1");
        hash.update(session.as_bytes());
        hash.update(&(start as u64).to_be_bytes());
        hash.update(prefix.as_bytes());
        Some(crate::conversation::Turn {
            id: hash.finalize().to_hex()[..24].into(),
            step: if self.masked_last_user_offset.is_some() {
                crate::conversation::Step::User
            } else {
                crate::conversation::Step::Continuation
            },
        })
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EventError {
    pub upstream_url: String,
    pub status: u16,
    pub kind: String,
    pub message: String,
}

/// Local mask-cache lookups, not substitutions or provider token-cache usage.
/// Coverage distinguishes an archive without instrumentation from a measured
/// request with no eligible blocks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaskCache {
    pub hits: u64,
    pub misses: u64,
    pub bypassed: u64,
    pub measured_requests: u64,
}

impl MaskCache {
    fn empty(&self) -> bool {
        *self == Self::default()
    }

    fn add(&mut self, other: Self) {
        self.hits += other.hits;
        self.misses += other.misses;
        self.bypassed += other.bypassed;
        self.measured_requests += other.measured_requests;
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Usage {
    #[serde(default, skip_serializing_if = "MaskCache::empty")]
    pub mask_cache: MaskCache,
    /// Новые замены в текущем сообщении (не раздуваются кэшем истории).
    pub replacements: u64,
    /// Повторные подстановки из кэша истории диалога.
    #[serde(default)]
    pub cached_replacements: u64,
    /// credentials, identity, infrastructure, financial, contact, other
    pub categories: [u64; 6],
    pub restored: u64,
    pub unknown: u64,
    pub denied: u64,
    #[serde(default)]
    pub uncertain: u64,
    #[serde(default)]
    pub review_items: Vec<kaponir_core::journal::JournalReference>,
    #[serde(default)]
    pub review_ids: Vec<i64>,
    #[serde(default)]
    pub prompt_tokens: u64,
    #[serde(default)]
    pub completion_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default)]
    pub masked_items: Vec<ReplacementItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub restore_marks: Vec<kaponir_core::engine::RestoreMark>,
    #[serde(default)]
    pub unknown_tokens: Vec<String>,
    #[serde(default)]
    pub denied_tokens: Vec<String>,
    #[serde(skip)]
    pub(crate) contains_rsa: bool,
    #[serde(skip)]
    pub raw_response_buf: String,
    #[serde(skip)]
    pub(crate) reply: Option<crate::conversation::Reply>,
    #[serde(skip)]
    pub(crate) answer_finished: Option<bool>,
    #[serde(skip)]
    pub(crate) primary_tool_call: bool,
    #[serde(skip)]
    pub(crate) learning_review_ids: Vec<i64>,
    #[serde(skip)]
    pub classifier_us: u64,
    #[serde(skip)]
    pub restored_response_buf: String,
}

impl Usage {
    // A transport terminator can follow a tool call or a truncated completion.
    pub(crate) fn record_finish(&mut self, finished: bool) {
        self.answer_finished = Some(self.answer_finished.unwrap_or(true) && finished);
    }

    pub fn add(&mut self, other: &Self) {
        self.mask_cache.add(other.mask_cache);
        self.contains_rsa |= other.contains_rsa;
        self.primary_tool_call |= other.primary_tool_call;
        for item in &other.review_items {
            if self.review_items.len() < 128 {
                self.review_items.push(item.clone());
            }
        }
        for id in &other.review_ids {
            if !self.review_ids.contains(id) && self.review_ids.len() < 128 {
                self.review_ids.push(*id);
            }
        }
        if let Some(finished) = other.answer_finished {
            self.record_finish(finished);
        }
        self.classifier_us += other.classifier_us;
        self.replacements += other.replacements;
        self.cached_replacements += other.cached_replacements;
        for (a, b) in self.categories.iter_mut().zip(other.categories) {
            *a += b;
        }
        self.restored += other.restored;
        self.unknown += other.unknown;
        self.denied += other.denied;
        self.uncertain += other.uncertain;
        self.prompt_tokens += other.prompt_tokens;
        self.completion_tokens += other.completion_tokens;
        self.total_tokens += other.total_tokens;
        kaponir_core::engine::RestoreMark::merge(
            &mut self.restore_marks,
            other.restore_marks.iter().cloned(),
        );
        for item in &other.masked_items {
            if self.masked_items.len() < MAX_ITEMS_PER_EVENT {
                self.masked_items.push(item.clone());
            }
        }
        for tok in &other.unknown_tokens {
            if !self.unknown_tokens.contains(tok) && self.unknown_tokens.len() < 32 {
                self.unknown_tokens.push(tok.clone());
            }
        }
        for tok in &other.denied_tokens {
            if !self.denied_tokens.contains(tok) && self.denied_tokens.len() < 32 {
                self.denied_tokens.push(tok.clone());
            }
        }
        if !other.raw_response_buf.is_empty() && self.raw_response_buf.len() < MAX_INSPECTOR_CHARS {
            let rem = MAX_INSPECTOR_CHARS.saturating_sub(self.raw_response_buf.len());
            self.raw_response_buf
                .push_str(&cap_str(&other.raw_response_buf, rem));
        }
        if !other.restored_response_buf.is_empty()
            && self.restored_response_buf.len() < MAX_INSPECTOR_CHARS
        {
            let rem = MAX_INSPECTOR_CHARS.saturating_sub(self.restored_response_buf.len());
            self.restored_response_buf
                .push_str(&cap_str(&other.restored_response_buf, rem));
        }
    }

    /// Учитывает попадание в кэш истории диалога: не увеличивает счётчик новых скрытых значений `replacements`,
    /// а записывает подстановки в `cached_replacements`.
    pub fn add_cached(&mut self, cached: &Self) {
        self.contains_rsa |= cached.contains_rsa;
        self.cached_replacements += cached.replacements + cached.cached_replacements;
        for item in &cached.masked_items {
            if self.masked_items.len() < MAX_ITEMS_PER_EVENT {
                let mut cached_item = item.clone();
                cached_item.from_cache = true;
                self.masked_items.push(cached_item);
            }
        }
    }

    pub fn masked(m: &kaponir_core::Masked) -> Self {
        let mut usage = Self {
            uncertain: m.uncertain as u64,
            classifier_us: m.classifier_us,
            review_items: m.review_items.clone(),
            review_ids: m.review_items.iter().filter_map(|item| item.id).collect(),
            ..Self::default()
        };
        for replacement in &m.replacements {
            let (group, cat_str) = match replacement.category {
                kaponir_core::Category::Credential => (0, "credential"),
                kaponir_core::Category::Identity => (1, "identity"),
                kaponir_core::Category::Infra | kaponir_core::Category::Network => (2, "infra"),
                kaponir_core::Category::Financial => (3, "financial"),
                kaponir_core::Category::Contact => (4, "contact"),
                kaponir_core::Category::Custom => (5, "custom"),
            };
            let rsa = replacement.kind == "RSA";
            usage.contains_rsa |= rsa;
            usage.categories[group] += 1;
            usage.replacements += 1;
            if usage.masked_items.len() < MAX_ITEMS_PER_EVENT {
                usage.masked_items.push(ReplacementItem {
                    token: replacement.token.clone(),
                    kind: replacement.kind.clone(),
                    category: cat_str.into(),
                    original: if rsa {
                        replacement.token.clone()
                    } else {
                        replacement.original.clone()
                    },
                    verdict: format!("{:?}", replacement.verdict).to_lowercase(),
                    from_cache: false,
                    recognizer: Some(replacement.recognizer.clone()),
                    origin: Some(replacement.origin.clone()),
                    evidence: replacement.evidence.clone(),
                    probability: Some(replacement.probability),
                    protected: replacement.protected,
                });
            }
        }
        usage
    }

    pub fn restored(r: &kaponir_core::Restored) -> Self {
        let mut unknown_tokens = Vec::new();
        for u in &r.unknown {
            if !unknown_tokens.contains(u) && unknown_tokens.len() < 32 {
                unknown_tokens.push(u.clone());
            }
        }
        let mut denied_tokens = Vec::new();
        for d in &r.denied {
            if !denied_tokens.contains(d) && denied_tokens.len() < 32 {
                denied_tokens.push(d.clone());
            }
        }
        Self {
            contains_rsa: r.known.iter().any(|known| known.kind == "RSA"),
            restored: r.restored as u64,
            restore_marks: r.marks.clone(),
            unknown: r.unknown.len() as u64,
            denied: r.denied.len() as u64,
            unknown_tokens,
            denied_tokens,
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Event {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) review_memory: Vec<crate::review::remember::Observation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) stop_phrase: Option<crate::stop_phrases::Hit>,
    pub id: u64,
    pub time_ms: u64,
    #[serde(default)]
    pub started_at_ms: u64,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub session_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) opencode: Option<crate::opencode::SessionEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) turn: Option<crate::conversation::Turn>,
    #[serde(default)]
    pub streaming: bool,
    #[serde(default)]
    pub request_kind: String,
    #[serde(default)]
    pub attempts: Vec<String>,
    pub provider: String,
    pub connection_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub upstream_url: Option<String>,
    pub status: u16,
    pub outcome: String,
    pub duration_ms: u64,
    pub sent: bool,
    pub usage: Usage,
    #[serde(default)]
    pub timings: StageTimings,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<EventError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inspector: Option<EventInspector>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) image_progress: Option<crate::image_protection::Progress>,
}

impl Event {
    pub(crate) fn mark_legacy_images(&mut self) -> bool {
        let Some(insp) = &mut self.inspector else {
            return false;
        };
        if insp.images.is_none()
            && [
                &insp.masked_payload_json,
                &insp.original_request,
                &insp.masked_request,
            ]
            .iter()
            .any(|snapshot| snapshot.contains("\"kaponir_image\""))
        {
            insp.images = Some(crate::image_protection::Audit {
                stage: crate::image_protection::Stage::Legacy,
                ..Default::default()
            });
            return true;
        }
        false
    }
}

#[derive(Default, Clone, Debug, Serialize, Deserialize)]
pub struct Bucket {
    pub hour: u64,
    pub requests: u64,
    pub errors: u64,
    pub blocked: u64,
    pub cancelled: u64,
    pub usage: Usage,
    #[serde(default)]
    pub timings_sum: StageTimings,
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub struct Archive {
    pub last_id: u64,
    pub hours: BTreeMap<u64, Bucket>,
    pub total: Bucket,
}

type EventPersister = Arc<dyn Fn(&Event, &Archive, Option<&serde_json::Value>) + Send + Sync>;

#[derive(Default)]
struct History {
    archive: Archive,
    events: VecDeque<Event>,
    active: BTreeMap<u64, Weak<Span>>,
}

#[derive(Default)]
pub struct Traffic {
    history: Mutex<History>,
    persister: Mutex<Option<EventPersister>>,
    next: AtomicU64,
    in_flight: AtomicU64,
}

#[derive(Serialize)]
pub struct Snapshot {
    pub in_flight: u64,
    pub total: Bucket,
    pub hours: Vec<Bucket>,
    pub events: Vec<Event>,
    pub active: Vec<Event>,
}

fn add_to_bucket(bucket: &mut Bucket, event: &Event) {
    bucket.requests += 1;
    bucket.errors += u64::from(event.outcome == "error" || event.outcome == "restore_error");
    bucket.blocked += u64::from(!event.sent);
    bucket.cancelled += u64::from(event.outcome == "cancelled");
    bucket.usage.add(&event.usage);
    bucket.usage.masked_items.clear();
    bucket.usage.restore_marks.clear();
    bucket.usage.review_items.clear();
    bucket.usage.review_ids.clear();
    bucket.usage.unknown_tokens.clear();
    bucket.usage.denied_tokens.clear();
    bucket.usage.raw_response_buf.clear();
    bucket.usage.restored_response_buf.clear();
    bucket.timings_sum.mask_us += event.timings.mask_us;
    bucket.timings_sum.classifier_us += event.timings.classifier_us;
    bucket.timings_sum.upstream_us += event.timings.upstream_us;
    bucket.timings_sum.restore_us += event.timings.restore_us;
}
fn accumulate(archive: &mut Archive, event: &Event) {
    archive.last_id = archive.last_id.max(event.id);
    let hour = event.time_ms / 3_600_000;
    let bucket = archive.hours.entry(hour).or_insert_with(|| Bucket {
        hour,
        ..Default::default()
    });
    add_to_bucket(bucket, event);
    add_to_bucket(&mut archive.total, event);
    archive
        .hours
        .retain(|hour, _| *hour + 168 > now_ms() / 3_600_000);
}

impl Traffic {
    pub fn set_persister(&self, p: EventPersister) {
        *self
            .persister
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(p);
    }

    pub fn restore_events(&self, events: Vec<Event>) {
        let mut h = self
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for mut event in events {
            if event.request_kind != "session_title"
                && let Some(insp) = &mut event.inspector
                && (event.turn.is_none() || (insp.reply.is_none() && insp.tool_results.is_empty()))
                && let Ok(payload) = serde_json::from_str(&insp.masked_payload_json)
            {
                if event.turn.is_none()
                    && let Some(session) = &event.session_id
                {
                    event.turn = crate::conversation::Turn::from_payload(session, &payload);
                }
                if insp.tool_results.is_empty() {
                    insp.tool_results = crate::conversation::incoming_tools(&payload);
                }
            }
            if event.request_kind != "session_title"
                && event.turn.is_none()
                && let (Some(insp), Some(session)) = (&event.inspector, &event.session_id)
            {
                event.turn = insp.retained_turn(session);
            }
            accumulate(&mut h.archive, &event);
            if h.events.len() == 200 {
                h.events.pop_front();
            }
            h.events.push_back(event);
        }
        self.next.fetch_max(h.archive.last_id, Relaxed);
    }
    pub fn restore_archive(&self, mut archive: Archive) {
        archive
            .hours
            .retain(|hour, _| *hour + 168 > now_ms() / 3_600_000);
        self.next.fetch_max(archive.last_id, Relaxed);
        self.history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .archive = archive;
    }

    fn record(&self, mut event: Event, messages: Option<serde_json::Value>) {
        // Serialize persistence with recording so concurrent completions cannot
        // overwrite a newer aggregate with an older snapshot.
        let persister = self
            .persister
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let archive = {
            let mut h = self
                .history
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            h.active.remove(&event.id);
            // Carry the launch evidence into later calls, including calls made
            // after OpenCode compacts its messages or the first event rotates out.
            if let (Some(id), Some(observation)) = (&event.session_id, &mut event.opencode)
                && let Some(previous) = h
                    .events
                    .iter()
                    .rev()
                    .filter(|e| e.session_id.as_ref() == Some(id))
                    .find_map(|e| e.opencode.as_ref())
            {
                observation.merge(previous);
            }
            accumulate(&mut h.archive, &event);
            if h.events.len() == 200 {
                h.events.pop_front();
            }
            h.events.push_back(event.clone());
            h.archive.clone()
        };
        if let Some(p) = &*persister {
            p(&event, &archive, messages.as_ref());
        }
    }

    pub(crate) fn active_turn_ids(&self) -> BTreeSet<String> {
        let spans: Vec<_> = self
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active
            .values()
            .cloned()
            .collect();
        spans
            .into_iter()
            .filter_map(|span| {
                let span = span.upgrade()?;
                if span
                    .request_kind
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .as_str()
                    != "completion"
                {
                    return None;
                }
                let turn = span
                    .turn
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                turn.as_ref().map(|t| t.id.clone())
            })
            .collect()
    }

    /// Per-event references retain multiplicity, unlike the aggregate journal.
    /// Do not clone the request inspector or any source values into the index.
    pub(crate) fn journal_counts(
        &self,
        include: impl Fn(u64) -> bool,
    ) -> BTreeMap<i64, BTreeMap<u64, usize>> {
        let history = self
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut counts = BTreeMap::<i64, BTreeMap<u64, usize>>::new();
        for event in history.events.iter().filter(|e| include(e.id)) {
            for id in event.usage.review_items.iter().filter_map(|r| r.id) {
                *counts.entry(id).or_default().entry(event.id).or_default() += 1;
            }
            for &id in event
                .usage
                .review_ids
                .iter()
                .chain(&event.usage.learning_review_ids)
            {
                counts.entry(id).or_default().entry(event.id).or_default();
            }
        }
        counts
    }

    pub fn snapshot(&self) -> Snapshot {
        let (mut snap, active) = {
            let h = self
                .history
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                Snapshot {
                    in_flight: self.in_flight.load(Relaxed),
                    total: h.archive.total.clone(),
                    hours: h.archive.hours.values().cloned().collect(),
                    events: h.events.iter().rev().cloned().collect(),
                    active: Vec::new(),
                },
                h.active.values().cloned().collect::<Vec<_>>(),
            )
        };
        // Never drop the last strong Span reference while holding History's lock.
        snap.active = active
            .into_iter()
            .filter_map(|s| s.upgrade())
            .map(|s| s.event(false))
            .collect();
        snap
    }

    /// Dashboard/Prometheus never need message bodies or replacement originals.
    pub fn summary_snapshot(&self) -> Snapshot {
        let mut snapshot = self.snapshot();
        for event in snapshot.events.iter_mut().chain(snapshot.active.iter_mut()) {
            event.inspector = None;
            event.review_memory.clear();
            if let Some(hit) = &mut event.stop_phrase {
                hit.rule_name = None;
            }
            event.usage.masked_items.clear();
            event.usage.restore_marks.clear();
            event.usage.review_items.clear();
            event.usage.unknown_tokens.clear();
            event.usage.denied_tokens.clear();
            event.upstream_url = None;
            if let Some(error) = &mut event.error {
                error.message.clear();
                error.upstream_url.clear();
            }
        }
        snapshot
    }

    pub(crate) fn finding_review_evidence(
        &self,
        event_id: u64,
        ingress: &crate::review::remember::Ingress,
    ) -> Option<crate::review::remember::FindingEvidence> {
        let history = self
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let event = history
            .events
            .iter()
            .rev()
            .find(|event| event.id == event_id)?;
        crate::review::remember::finding_evidence(event.id, &event.review_memory, ingress)
    }

    pub(crate) fn recent_conflict_activity(
        &self,
        confirmed: Option<bool>,
        kind: Option<&str>,
        displayed: &std::collections::HashSet<(u64, String)>,
    ) -> Vec<serde_json::Value> {
        self.history.lock().unwrap_or_else(std::sync::PoisonError::into_inner).events.iter().rev()
            .flat_map(|event| event.review_memory.iter().filter_map(move |row| {
                if confirmed.is_some_and(|expected| row.confirmed != expected)
                    || kind.is_some_and(|expected| row.kind != expected)
                    || displayed.contains(&(event.id, row.id.clone()))
                {
                    return None;
                }
                Some(serde_json::json!({
                    "event_id": event.id, "time_ms": event.time_ms, "kind": row.kind, "scope": row.scope,
                    "state": if row.confirmed { "mask_confirmed" } else { "requires_review" },
                }))
            })).take(20).collect()
    }

    pub fn event_by_id(&self, id: u64) -> Option<Event> {
        let active = {
            let h = self
                .history
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(e) = h.events.iter().rev().find(|e| e.id == id) {
                return Some(e.clone());
            }
            h.active.get(&id)?.upgrade()?
        };
        Some(active.event(false))
    }
}

#[derive(Clone)]
pub(crate) struct SessionInfo {
    pub tag: String,
    pub source: String,
    pub opencode: Option<crate::opencode::SessionEvidence>,
}

pub struct Span {
    pub(crate) review_memory: Mutex<Vec<crate::review::remember::Observation>>,
    pub(crate) stop_phrase: Mutex<Option<crate::stop_phrases::Hit>>,
    history: Arc<Traffic>,
    pub(crate) turn: Mutex<Option<crate::conversation::Turn>>,
    pub usage: Mutex<Usage>,
    pub connection_id: Mutex<Option<String>>,
    pub model: Mutex<Option<String>>,
    pub upstream_url: Mutex<Option<String>>,
    pub(crate) session: Mutex<Option<SessionInfo>>,
    pub request_kind: Mutex<String>,
    pub attempts: Mutex<Vec<String>>,
    pub mask_us: AtomicU64,
    pub classifier_us: AtomicU64,
    pub upstream_us: AtomicU64,
    pub restore_us: AtomicU64,
    pub error: Mutex<Option<EventError>>,
    pub inspector: Mutex<Option<EventInspector>>,
    pub learning_input: Mutex<Option<crate::learning::question::Capture>>,
    pub status: AtomicU16,
    pub sent: AtomicBool,
    pub streaming: AtomicBool,
    pub complete: AtomicBool,
    pub failed: AtomicBool,
    pub restore_failed: AtomicBool,
    provider: &'static str,
    pub(crate) id: u64,
    pub(crate) started_at_ms: u64,
    start: Instant,
}

impl Span {
    pub fn new(history: Arc<Traffic>, provider: &'static str) -> Arc<Self> {
        history.in_flight.fetch_add(1, Relaxed);
        let id = history.next.fetch_add(1, Relaxed) + 1;
        let span = Arc::new(Self {
            review_memory: Default::default(),
            stop_phrase: Default::default(),
            history: history.clone(),
            provider,
            id,
            start: Instant::now(),
            started_at_ms: now_ms(),
            usage: Mutex::new(Usage {
                mask_cache: MaskCache {
                    measured_requests: 1,
                    ..Default::default()
                },
                ..Default::default()
            }),
            connection_id: Default::default(),
            model: Default::default(),
            upstream_url: Default::default(),
            session: Default::default(),
            turn: Default::default(),
            request_kind: Default::default(),
            attempts: Default::default(),
            mask_us: AtomicU64::new(0),
            classifier_us: AtomicU64::new(0),
            upstream_us: AtomicU64::new(0),
            restore_us: AtomicU64::new(0),
            error: Default::default(),
            inspector: Default::default(),
            learning_input: Default::default(),
            status: AtomicU16::new(0),
            sent: AtomicBool::new(false),
            streaming: AtomicBool::new(false),
            complete: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            restore_failed: AtomicBool::new(false),
        });
        history
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active
            .insert(id, Arc::downgrade(&span));
        span
    }

    pub(crate) fn retain_inspector_text(&self) -> bool {
        self.stop_phrase
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_none()
    }

    pub(crate) fn plain_reply_wire(&self, openai: bool) -> Option<String> {
        self.usage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reply
            .as_ref()?
            .plain_wire(openai)
    }

    pub(crate) fn add_mask_cache(&self, cache: MaskCache) {
        self.usage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .mask_cache
            .add(cache);
    }

    pub fn add(&self, usage: &Usage) {
        let mut current = self
            .usage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let prompt = current.prompt_tokens.max(usage.prompt_tokens);
        let completion = current.completion_tokens.max(usage.completion_tokens);
        let total = current
            .total_tokens
            .max(usage.total_tokens)
            .max(prompt + completion);
        current.add(usage);
        if let Some(reply) = &usage.reply {
            current
                .reply
                .get_or_insert_with(Default::default)
                .merge(reply);
        }
        current.prompt_tokens = prompt;
        current.completion_tokens = completion;
        current.total_tokens = total;
    }
    pub fn finish(&self) {
        self.complete.store(true, Relaxed);
    }
    pub fn set_error(
        &self,
        upstream_url: impl Into<String>,
        status: Option<u16>,
        kind: impl Into<String>,
        message: impl Into<String>,
    ) {
        self.failed.store(true, Relaxed);
        *self
            .error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(EventError {
            upstream_url: upstream_url.into(),
            status: status.unwrap_or(0),
            kind: kind.into(),
            message: cap_str(&message.into(), 1024),
        });
    }
    fn event(&self, final_event: bool) -> Event {
        let status = self.status.load(Relaxed);
        let outcome = if !final_event {
            "in_progress"
        } else if self.failed.load(Relaxed) || status >= 400 {
            "error"
        } else if self.restore_failed.load(Relaxed) {
            "restore_error"
        } else if !self.complete.load(Relaxed) {
            "cancelled"
        } else {
            "ok"
        };
        let mut usage = self
            .usage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let stop_phrase = self
            .stop_phrase
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let mut inspector = stop_phrase
            .is_none()
            .then(|| {
                self.inspector
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone()
            })
            .flatten();
        if let Some(insp) = &mut inspector {
            use crate::image_protection::Stage;
            if final_event && let Some(audit) = &mut insp.images {
                if outcome == "cancelled" && !matches!(audit.stage, Stage::Sent | Stage::Disabled) {
                    audit.stage = Stage::Cancelled;
                } else if outcome == "error" && audit.stage != Stage::Disabled {
                    audit.stage = if self.sent.load(Relaxed) {
                        Stage::ProviderError
                    } else {
                        Stage::Blocked
                    };
                }
            }
            if insp.raw_response.is_empty() {
                insp.raw_response = usage.raw_response_buf.clone();
            }
            if insp.restored_response.is_empty() {
                insp.restored_response = usage.restored_response_buf.clone();
            }
            if usage.contains_rsa {
                insp.restored_response.clone_from(&insp.raw_response);
                if let Some(reply) = &mut usage.reply {
                    for part in &mut reply.parts {
                        if part.kind == crate::conversation::PartKind::Text {
                            part.text.clone_from(&part.wire);
                        }
                    }
                }
            }
            // A plain answer is already saved byte-for-byte in the inspector.
            // Keep an explicit empty reply for reasoning-only responses.
            insp.reply = usage.reply.take().filter(|reply| {
                !matches!(reply.parts.as_slice(), [p] if !reply.truncated &&
                    p.kind == crate::conversation::PartKind::Text &&
                    p.text == insp.restored_response && p.wire == insp.raw_response)
            });
        }
        let session = self
            .session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let mut event = Event {
            review_memory: if final_event {
                let mut rows = self
                    .review_memory
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                for row in &mut rows {
                    row.confirmed &= outcome == "ok" && self.sent.load(Relaxed);
                }
                rows
            } else {
                Vec::new()
            },
            stop_phrase,
            image_progress: inspector
                .as_ref()
                .and_then(|i| i.images.as_ref())
                .map(Into::into),
            id: self.id,
            time_ms: now_ms(),
            started_at_ms: self.started_at_ms,
            session_id: session.as_ref().map(|s| s.tag.clone()),
            session_source: session.as_ref().map(|s| s.source.clone()),
            opencode: session.and_then(|s| s.opencode),
            turn: self
                .turn
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
            streaming: self.streaming.load(Relaxed),
            request_kind: self
                .request_kind
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
            attempts: self
                .attempts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
            provider: self.provider.to_string(),
            connection_id: self
                .connection_id
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
            model: self
                .model
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
            upstream_url: self
                .upstream_url
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
            status,
            outcome: outcome.to_string(),
            sent: self.sent.load(Relaxed),
            duration_ms: self.start.elapsed().as_millis() as u64,
            usage,
            timings: StageTimings {
                mask_us: self.mask_us.load(Relaxed),
                classifier_us: self.classifier_us.load(Relaxed),
                upstream_us: self.upstream_us.load(Relaxed),
                restore_us: self.restore_us.load(Relaxed),
            },
            error: self
                .error
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
            inspector,
        };
        if event.stop_phrase.is_some() {
            event.usage.review_items.clear();
            event.usage.learning_review_ids = std::mem::take(&mut event.usage.review_ids);
            event.usage.masked_items.clear();
            event.usage.restore_marks.clear();
            event.usage.unknown_tokens.clear();
            event.usage.denied_tokens.clear();
            event.usage.raw_response_buf.clear();
            event.usage.restored_response_buf.clear();
            event.usage.reply = None;
            event.opencode = None;
            event.model = None;
            event.upstream_url = None;
            if let Some(error) = &mut event.error {
                error.upstream_url.clear();
                if error.kind != "policy_blocked" {
                    error.message.clear();
                }
            }
        }
        event
    }
}
impl Drop for Span {
    fn drop(&mut self) {
        self.history.record(
            self.event(true),
            self.learning_input
                .get_mut()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
                .map(crate::learning::question::Capture::into_input),
        );
        self.history.in_flight.fetch_sub(1, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absent_legacy_coverage_is_not_the_same_as_measured_zero() {
        let mut old = serde_json::to_value(Bucket::default()).unwrap();
        old["requests"] = 3.into();
        assert!(old["usage"].get("mask_cache").is_none());
        let mut bucket: Bucket = serde_json::from_value(old).unwrap();
        assert!(bucket.usage.mask_cache.empty());
        let span = Span::new(Arc::new(Traffic::default()), "openai");
        span.finish();
        add_to_bucket(&mut bucket, &span.event(true));
        let wire = serde_json::to_value(&bucket).unwrap();
        assert_eq!(wire["requests"], 4);
        assert_eq!(
            wire["usage"]["mask_cache"],
            serde_json::json!({
                "hits":0, "misses":0, "bypassed":0, "measured_requests":1,
            })
        );
        let bucket: Bucket = serde_json::from_value(wire).unwrap();
        assert_eq!(bucket.requests, 4);
        assert_eq!(bucket.usage.mask_cache.measured_requests, 1);
    }

    #[test]
    fn legacy_turns_require_a_retained_structural_boundary() {
        let mut insp = EventInspector {
            masked_request: "[user]\nliteral [user]\nvalue".into(),
            ..Default::default()
        };
        assert!(insp.retained_turn("session").is_none());
        insp.masked_last_user_offset = Some(0);
        let id = insp.retained_turn("session").unwrap().id;
        assert_eq!(
            insp.question_preview().as_deref(),
            Some("literal [user] value")
        );
        assert_ne!(id, insp.retained_turn("elsewhere").unwrap().id);
        insp.masked_request.push_str("… [truncated]");
        assert!(insp.retained_turn("session").is_none());
    }

    #[test]
    fn restore_failure_before_stream_completion_is_not_a_client_cancellation() {
        let span = Span::new(Arc::new(Traffic::default()), "openai");
        span.streaming.store(true, Relaxed);
        span.status.store(200, Relaxed);
        span.restore_failed.store(true, Relaxed);
        assert_eq!(span.event(true).outcome, "restore_error");
    }

    #[test]
    fn stream_has_one_record_and_cumulative_usage_is_not_added_twice() {
        let traffic = Arc::new(Traffic::default());
        let span = Span::new(traffic.clone(), "openai");
        span.streaming.store(true, Relaxed);
        span.sent.store(true, Relaxed);
        span.status.store(200, Relaxed);
        for output in [1, 2, 5, 5, 3] {
            span.add(&Usage {
                prompt_tokens: 10,
                completion_tokens: output,
                total_tokens: 10 + output,
                ..Default::default()
            });
        }
        assert_eq!(traffic.snapshot().active.len(), 1);
        assert_eq!(traffic.snapshot().total.requests, 0);
        span.finish();
        span.finish();
        drop(span);
        let snapshot = traffic.snapshot();
        assert!(snapshot.active.is_empty());
        assert_eq!(snapshot.in_flight, 0);
        assert_eq!(snapshot.events.len(), 1);
        assert_eq!(snapshot.total.requests, 1);
        assert_eq!(snapshot.total.usage.total_tokens, 15);
        assert_eq!(snapshot.events[0].outcome, "ok");

        // A second request can report input and output separately, with an explicit total.
        let second = Span::new(traffic.clone(), "anthropic");
        second.add(&Usage {
            prompt_tokens: 8,
            total_tokens: 19,
            ..Default::default()
        });
        second.add(&Usage {
            completion_tokens: 4,
            ..Default::default()
        });
        second.finish();
        drop(second);
        let totals = traffic.snapshot().total.usage;
        assert_eq!(totals.prompt_tokens, 18);
        assert_eq!(totals.completion_tokens, 9);
        assert_eq!(totals.total_tokens, 34);
    }

    #[test]
    fn dashboard_is_metadata_only_and_inspector_retains_details() {
        let traffic = Arc::new(Traffic::default());
        let span = Span::new(traffic.clone(), "anthropic");
        *span.inspector.lock().unwrap() = Some(EventInspector {
            original_request: "private-value".into(),
            ..Default::default()
        });
        span.add(&Usage {
            masked_items: vec![ReplacementItem {
                original: "private-value".into(),
                ..Default::default()
            }],
            ..Default::default()
        });
        let id = span.id;
        assert!(
            !serde_json::to_string(&traffic.summary_snapshot())
                .unwrap()
                .contains("private-value")
        );
        span.finish();
        drop(span);
        assert!(
            !serde_json::to_string(&traffic.summary_snapshot())
                .unwrap()
                .contains("private-value")
        );
        assert!(
            traffic
                .event_by_id(id)
                .unwrap()
                .inspector
                .unwrap()
                .original_request
                .contains("private-value")
        );
    }

    #[test]
    fn legacy_turns_use_only_complete_structured_snapshots() {
        let history = Arc::new(Traffic::default());
        let span = Span::new(history, "openai");
        let mut old = span.event(true);
        old.session_id = Some("session".into());
        let payload = serde_json::json!({"messages":[{"role":"user","content":"a private-looking question"},
            {"role":"tool","content":"output"}]});
        let expected = crate::conversation::Turn::from_payload("session", &payload).unwrap();
        old.inspector = Some(EventInspector {
            masked_payload_json: payload.to_string(),
            ..Default::default()
        });
        let mut clipped = old.clone();
        clipped.id += 1;
        clipped.inspector.as_mut().unwrap().masked_payload_json = "{… [truncated]".into();
        let restored = Traffic::default();
        restored.restore_events(vec![old, clipped]);
        let summary = restored.summary_snapshot();
        assert!(summary.events[0].turn.is_none());
        assert_eq!(summary.events[1].turn.as_ref().unwrap().id, expected.id);
        assert!(
            !serde_json::to_string(&summary)
                .unwrap()
                .contains("private-looking")
        );
    }

    #[test]
    fn rolling_aggregates_survive_detail_rotation_and_restart_without_recounting() {
        let traffic = Arc::new(Traffic::default());
        for _ in 0..205 {
            let span = Span::new(traffic.clone(), "openai");
            span.finish();
        }
        let snapshot = traffic.snapshot();
        assert_eq!(snapshot.events.len(), 200);
        assert_eq!(snapshot.total.requests, 205);
        let archive = traffic.history.lock().unwrap().archive.clone();
        let restored = Arc::new(Traffic::default());
        let mut events = snapshot.events;
        events.reverse();
        restored.restore_events(events);
        restored.restore_archive(archive);
        assert_eq!(restored.snapshot().total.requests, 205);
        let next = Span::new(restored.clone(), "openai");
        assert_eq!(next.id, 206);
        next.finish();
        drop(next);
        assert_eq!(restored.snapshot().total.requests, 206);
    }

    #[test]
    fn aborted_and_failed_streams_are_finalized_once() {
        let traffic = Arc::new(Traffic::default());
        let cancelled = Span::new(traffic.clone(), "openai");
        drop(cancelled);
        let failed = Span::new(traffic.clone(), "openai");
        failed.set_error("", None, "stream_error", "disconnected");
        drop(failed);
        let snapshot = traffic.snapshot();
        assert_eq!(snapshot.total.requests, 2);
        assert_eq!(snapshot.total.cancelled, 1);
        assert_eq!(snapshot.total.errors, 1);
        assert_eq!(snapshot.in_flight, 0);
    }
}
