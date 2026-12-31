//! Document intake, chunk planning and grounding findings in source text.
use super::*;

pub(super) fn routes() -> Router<Shared> {
    Router::new().route("/api/v1/ui/analysis/documents", post(documents))
}

#[derive(Deserialize)]
pub(super) struct Documents {
    pub(super) revision: Option<u64>,
    documents: Vec<kaponir_core::discover::Document>,
}
async fn documents(
    AxumState(st): AxumState<Shared>,
    h: HeaderMap,
    Json(req): Json<Documents>,
) -> Result<Json<Value>, ApiError> {
    authorized(&st, &h, true)?;
    queue_documents(&st, req.documents, "document", req.revision).await
}
pub(crate) async fn queue_sessions(
    st: &Shared,
    docs: Vec<kaponir_core::discover::Document>,
    revision: u64,
) -> Result<Json<Value>, ApiError> {
    queue_documents(st, docs, "session", Some(revision)).await
}
pub(super) async fn queue_documents(
    st: &Shared,
    documents: Vec<kaponir_core::discover::Document>,
    kind: &str,
    expected_revision: Option<u64>,
) -> Result<Json<Value>, ApiError> {
    let _guard = st.learning_changes.lock().await;
    kaponir_core::discover::validate_documents(&documents)
        .map_err(|_| bad(anyhow::anyhow!("invalid_documents")))?;
    let s = st.learning.snapshot();
    if expected_revision.is_some_and(|r| r != s.revision) {
        return Err(bad(anyhow::anyhow!("configuration_changed")));
    }
    if !s.analysis.enabled || s.analysis.provider == "none" {
        return Err(bad(anyhow::anyhow!("analysis_disabled")));
    }
    let categorization = s.categorization.clone();
    validate_categorization(&categorization).map_err(bad)?;
    let (ids, existing) = st
        .with_vault(|engine, v| {
            let mut ids = Vec::new();
            let mut existing = Vec::new();
            v.begin()?;
            let result = (|| {
                for d in documents {
                    let key =
                        document_key(kind, &d.name, &d.text, &s.analysis, &categorization, engine);
                    let alias = record::<String>(v, &format!("alias:{key}"))?;
                    let mut id = alias.unwrap_or_else(|| key.clone());
                    if let Some(old) = record::<Job>(v, &id)? {
                        if old.request_key.as_ref().unwrap_or(&old.id) != &key {
                            id = format!("{key}:{}", crate::rule_policy::random_id()?);
                        } else if !can_resubmit(&old) {
                            existing.push(id);
                            continue;
                        }
                    }
                    let mut job = Job {
                        question: None,
                        request_key: None,
                        last_call: None,
                        progress: None,
                        started: None,
                        scenario: (kind == "document").then_some(categorization.scenario),
                        snapshot: false,
                        id: id.clone(),
                        name: d.name,
                        model: s.analysis.model.clone(),
                        kind: kind.into(),
                        state: JobState::Queued,
                        created: now_ms(),
                        updated: now_ms(),
                        source: d.text,
                        // Saved session excerpts may contain gaps in the original conversation.
                        source_complete: kind == "document",
                        context: String::new(),
                        revision: s.revision,
                        attempts: 0,
                        extracted: 0,
                        error: String::new(),
                        inference: Vec::new(),
                        diagnostics: None,
                    };
                    bind_document(v, &mut job, key)?;
                    if enqueue(v, job)? {
                        ids.push(id);
                    } else {
                        anyhow::bail!(DecisionError::QueueFull);
                    }
                }
                v.commit()?;
                Ok((ids, existing))
            })();
            if result.is_err() {
                let _ = v.rollback();
            }
            if result.as_ref().is_err_and(|e: &anyhow::Error| {
                e.downcast_ref::<DecisionError>() == Some(&DecisionError::QueueFull)
            }) {
                counter(v, |c| c.skipped += 1)?;
            }
            result
        })
        .map_err(bad)?;
    Ok(Json(
        json!({"queued":ids.len(),"ids":ids,"existing_ids":existing}),
    ))
}
pub(super) fn unique_review_value(folded: &str, value: &str) -> bool {
    let needle = value.to_lowercase();
    folded.find(&needle).is_some_and(|start| {
        let next = start + needle.chars().next().map_or(0, char::len_utf8);
        !needle.is_empty() && !folded[next..].contains(&needle)
    })
}

pub(super) fn bind_review_ingress(
    st: &Shared,
    v: &SqliteVault,
    e: &mut Entry,
    text: &str,
    at: usize,
) {
    e.review_ingress = crate::review::remember::ingress(v, st.owner(), &e.value, text, &e.kind, at);
    if let (Some(event), Some(ingress)) = (e.event_id, e.review_ingress.as_ref()) {
        e.review_evidence = crate::review::remember::seal_finding(st, v, event, ingress);
    }
}

pub(super) fn new_entry(
    job_id: &str,
    name: &str,
    (source, exact): (&str, Option<usize>),
    value: &str,
    kind: &str,
    p: Option<f64>,
    model: &str,
) -> Entry {
    let occurrence = exact.or_else(|| source.find(value));
    let start = occurrence.unwrap_or(0);
    let mut lo = start.saturating_sub(96);
    while !source.is_char_boundary(lo) {
        lo -= 1;
    }
    let mut hi = (start + value.len() + 96).min(source.len());
    while !source.is_char_boundary(hi) {
        hi -= 1;
    }
    let id = format!(
        "learning:entry:{}",
        digest(&format!("{job_id}:{}", value.to_lowercase()))
    );
    Entry {
        review_ingress: None,
        review_evidence: None,
        review_user_text: None,
        event_id: None,
        scenario_result: None,
        detector_match: None,
        id: id.clone(),
        job_id: job_id.into(),
        source: name.into(),
        created: now_ms(),
        updated: now_ms(),
        value: value.into(),
        quote: source[lo..hi].into(),
        path_suffix: false,
        context_span: occurrence
            .filter(|at| {
                !value.is_empty()
                    && (exact.is_some() || !source[at + value.len()..].contains(value))
            })
            .map(|at| [at - lo, at - lo + value.len()]),
        kind: kind.into(),
        scope: kaponir_core::s1::default_scope_for_kind(kind),
        extraction_confidence: valid_confidence(p),
        classification_confidence: None,
        s1_score: None,
        classification_action: None,
        confidence: None,
        model: model.into(),
        classifier: String::new(),
        state: EntryState::Pending,
        reason: String::new(),
        rule_id: format!("learn-{}", &digest(&id)[..24]),
        domain: None,
        automatic: false,
        categorization_state: "not_run".into(),
        proposed_kind: kind.into(),
        validation_reason: String::new(),
        classification_proposed_kind: String::new(),
    }
}
pub(super) fn grounded(source: &str, c: &Candidate) -> bool {
    (3..=512).contains(&c.value.len())
        && c.value.trim() == c.value
        && !c.value.chars().any(char::is_control)
        && source.contains(&c.value)
        && KINDS.contains(&c.kind.as_str())
        && !c.value.starts_with("ANON_")
        && !matches!(c.value.as_str(), "KNOWN" | "[KNOWN]")
        && !source.match_indices(&c.value).all(|(position, _)| {
            source[position + c.value.len()..]
                .trim_start_matches(['\"', '\''])
                .trim_start()
                .starts_with([':', '=', '：'])
        })
}
pub(super) fn weak(c: &Candidate) -> bool {
    // Preserve quoted identifiers with a wrong model type for review; dates and quantities
    // such as "96 lines" are not person candidates.
    let identifier = !c.value.chars().any(char::is_whitespace)
        && c.value.chars().any(char::is_alphabetic)
        && c.value.chars().any(|c| c.is_ascii_digit())
        && c.value.contains(['-', '_', '/', '#']);
    kaponir_core::discover::weak_business_value(&c.kind, &c.value)
        || (c.kind == "AMOUNT"
            && !kaponir_core::kinds::financial_value(&c.value)
            && c.value.chars().any(char::is_alphabetic))
        || (matches!(c.kind.as_str(), "PERSON" | "FNAME" | "LNAME" | "MNAME")
            && c.value.chars().any(|ch| ch.is_ascii_digit())
            && !kaponir_core::kinds::financial_value(&c.value)
            && !identifier)
        || c.value.chars().all(|c| !c.is_alphanumeric())
        || (c.kind == "DOM" && (!c.value.contains('.') || c.value.len() < 5))
        || (c.kind == "IP"
            && (c.value.parse::<std::net::IpAddr>().is_err()
                || c.value.contains(':')
                    && c.value.chars().filter(|c| c.is_ascii_hexdigit()).count() < 4))
}

pub(crate) fn verified_mask_candidate(context: &str, value: &str, kind: &str) -> bool {
    let candidate = Candidate {
        path: None,
        value: value.into(),
        kind: kind.into(),
        confidence: None,
    };
    grounded(context, &candidate) && !weak(&candidate)
}
#[derive(Clone, Deserialize)]
pub(super) struct Fragment {
    pub(super) source: String,
    pub(super) context: String,
}
pub(super) fn split_fragment(text: &str) -> Option<(&str, &str)> {
    let middle = text.len() / 2;
    for pattern in [r"\n[ \t]*\n", r"\n", r"\s+"] {
        let re = regex::Regex::new(pattern).expect("static split pattern");
        if let Some(boundary) = re
            .find_iter(text)
            .map(|m| m.end())
            .filter(|p| *p > 0 && *p < text.len())
            .min_by_key(|p| p.abs_diff(middle))
        {
            return Some(text.split_at(boundary));
        }
    }
    text.char_indices()
        .map(|(p, _)| p)
        .filter(|p| *p > 0)
        .min_by_key(|p| p.abs_diff(middle))
        .map(|p| text.split_at(p))
}
fn structural_hint(text: &str, offset: usize, limit: usize) -> String {
    if limit == 0 {
        return String::new();
    }
    let first_section = regex::Regex::new(r"(?m)^##+\s")
        .expect("static heading pattern")
        .find(text)
        .map(|m| m.start());
    let root = &text[..first_section.unwrap_or_else(|| {
        text.find("\n\n")
            .or_else(|| text.find('\n'))
            .unwrap_or(text.len())
    })];
    let mut headings: Vec<&str> = Vec::new();
    let mut table: Vec<&str> = Vec::new();
    let mut previous = "";
    for line in text[..offset].lines() {
        let level = line.chars().take_while(|c| *c == '#').count();
        if level > 0 && line.as_bytes().get(level) == Some(&b' ') {
            headings.retain(|h| h.chars().take_while(|c| *c == '#').count() < level);
            headings.push(line);
        }
        if line.contains('|')
            && line
                .trim_matches(|c: char| c.is_whitespace() || matches!(c, '|' | ':' | '-'))
                .is_empty()
            && previous.contains('|')
        {
            table = vec![previous, line];
        } else if !line.contains('|') && !line.trim().is_empty() {
            table.clear();
        }
        previous = line;
    }
    let structure = headings
        .into_iter()
        .chain(table)
        .collect::<Vec<_>>()
        .join("\n");
    // Remote APIs do not expose a tokenizer. UTF-8 bytes are an explicit conservative
    // planning measure; reported provider usage is retained separately.
    fn prefix(text: &str, limit: usize) -> &str {
        let mut end = limit.min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        &text[..end]
    }
    fn suffix(text: &str, limit: usize) -> &str {
        let mut start = text.len().saturating_sub(limit);
        while !text.is_char_boundary(start) {
            start += 1;
        }
        &text[start..]
    }
    let mut hint = [
        prefix(root, limit / 2),
        prefix(&structure, limit - limit / 2),
    ]
    .into_iter()
    .filter(|s| !s.is_empty())
    .collect::<Vec<_>>()
    .join("\n");
    let before = text[..offset].trim_end();
    let previous = before.rsplit("\n\n").next().unwrap_or_default();
    let remaining = limit.saturating_sub(hint.len() + 1);
    if remaining > 0 && !previous.is_empty() {
        hint.push('\n');
        hint.push_str(suffix(previous, remaining));
    }
    prefix(&hint, limit).trim().into()
}
pub(super) fn portable_plan(
    text: &str,
    context: &str,
    settings: &AnalysisSettings,
) -> anyhow::Result<Vec<Fragment>> {
    let prompt = if settings.provider == "api" {
        api_prompt(
            &source_prompt(settings, text),
            &extraction_schema(
                settings.chunking.max_candidates,
                settings.chunking.discovery_mode == "values",
            ),
        )
    } else {
        source_prompt(settings, text).into_owned()
    };
    let mut pending = std::collections::VecDeque::new();
    let mut start = 0;
    for m in regex::Regex::new(r"\n[ \t]*\n")?.find_iter(text) {
        pending.push_back((start, m.end()));
        start = m.end();
    }
    if start < text.len() {
        pending.push_back((start, text.len()));
    }
    let mut output = Vec::new();
    let mut current: Option<(usize, usize)> = None;
    while let Some((start, end)) = pending.pop_front() {
        let begin = current.map_or(start, |c| c.0);
        let hint = [
            context.to_string(),
            structural_hint(text, begin, settings.chunking.context_hint_tokens),
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
        let input = json!({"source":&text[begin..end],"context":hint});
        let size = prompt.len() + serde_json::to_vec(&input)?.len();
        let fits = size + settings.inference.max_output_tokens + settings.inference.reserve_tokens
            <= settings.inference.context_tokens
            && (settings.chunking.target_input_tokens == 0
                || size <= settings.chunking.target_input_tokens);
        if fits {
            current = Some((begin, end));
            if settings.chunking.strategy == "paragraph" {
                output.push(Fragment {
                    source: text[begin..end].into(),
                    context: hint,
                });
                current = None;
            }
        } else if let Some((a, b)) = current.take() {
            output.push(Fragment {
                source: text[a..b].into(),
                context: [
                    context.to_string(),
                    structural_hint(text, a, settings.chunking.context_hint_tokens),
                ]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n"),
            });
            pending.push_front((start, end));
        } else {
            let (left, _) = split_fragment(&text[start..end]).ok_or_else(|| {
                anyhow::anyhow!(if settings.chunking.target_input_tokens > 0 {
                    "model_input_budget_too_small"
                } else {
                    "model_context_budget_exceeded"
                })
            })?;
            let mid = start + left.len();
            pending.push_front((mid, end));
            pending.push_front((start, mid));
        }
        anyhow::ensure!(
            output.len() <= settings.chunking.max_fragments,
            "document_fragment_limit"
        );
    }
    if let Some((a, b)) = current {
        output.push(Fragment {
            source: text[a..b].into(),
            context: [
                context.to_string(),
                structural_hint(text, a, settings.chunking.context_hint_tokens),
            ]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        });
    }
    anyhow::ensure!(
        output.len() <= settings.chunking.max_fragments,
        "document_fragment_limit"
    );
    Ok(output)
}
// The benchmark selects the log policy by file type before splitting a document.
pub(super) fn document_settings(settings: &AnalysisSettings, name: &str) -> AnalysisSettings {
    let mut result = settings.clone();
    if let Some(g) = &mut result.inference.local_generation
        && (g.log_target.is_some()
            || g.log_temperature.is_some()
            || g.log_repeat_penalty.is_some()
            || g.log_hints.is_some())
    {
        g.is_log = Some(name.to_ascii_lowercase().ends_with(".log"));
    }
    result
}
pub(super) fn document_key(
    kind: &str,
    name: &str,
    text: &str,
    analysis: &AnalysisSettings,
    categorization: &CategorizationSettings,
    engine: &kaponir_core::Engine,
) -> String {
    let projected = path_review::project(text, engine);
    let evidence = path_review::filename_evidence(&projected, engine.lexicon());
    // Changes to eligible occurrences permit resubmission without aliasing different documents.
    let fingerprint = scenario_fingerprint(
        &document_settings(analysis, name),
        categorization,
        &evidence,
        if evidence.as_ref() == text { "" } else { text },
    );
    if kind == "session" {
        format!(
            "learning:job:session:v126:{:?}:{}:{fingerprint}",
            analysis.session_context,
            digest(name)
        )
    } else {
        format!("learning:job:{kind}:{fingerprint}")
    }
}

pub(super) async fn plan_chunks(
    st: &Shared,
    settings: &mut AnalysisSettings,
    text: &str,
    context: &str,
) -> anyhow::Result<Vec<Fragment>> {
    if settings.provider == "local"
        && crate::worker::forward(st, "/status", None)
            .await
            .is_ok_and(|status| status["token_planning"] == true)
    {
        let reply=local_request(st,json!({"model":settings.model,"operation":"plan","prompt":source_prompt(settings, text),
            "schema":extraction_schema(settings.chunking.max_candidates,settings.chunking.discovery_mode=="values"),"input":{"source":text,"context":context},
            "parallelism":settings.parallelism,"inference":settings.inference,"chunking":settings.chunking,"telemetry":true}), settings.timeout_seconds).await?;
        if let Some(code) = reply["error"].as_str() {
            anyhow::bail!(code.to_string());
        }
        if let Some(thinking) = reply["enable_thinking"].as_bool()
            && let Some(g) = &mut settings.inference.local_generation
            && g.thinking_source_cutoff.is_some()
        {
            g.enable_thinking = Some(thinking);
        }
        if let Some(fragments) = reply.get("fragments") {
            let fragments: Vec<Fragment> = serde_json::from_value(fragments.clone())?;
            anyhow::ensure!(
                fragments.len() <= settings.chunking.max_fragments
                    && fragments
                        .iter()
                        .map(|f| f.source.as_str())
                        .collect::<String>()
                        == text,
                "invalid_model_plan"
            );
            return Ok(fragments);
        }
    }
    portable_plan(text, context, settings)
}

pub(super) fn document_context(source: &str, excerpt: &str) -> String {
    let mut lines: Vec<&str> = source
        .lines()
        .filter(|line| {
            line.starts_with('#')
                || line.contains("Цена за единицу")
                || line.contains("Показатель |")
                || line.contains("закрыт")
                || line.contains("confidential")
                || line.contains("не относятся")
        })
        .take(16)
        .collect();
    // Context is bounded and never becomes an extraction source.
    if excerpt.contains('|') {
        lines.extend(
            source
                .lines()
                .filter(|line| line.contains("Наименование") && line.contains('|'))
                .take(1),
        );
    }
    lines.join("\n").chars().take(650).collect()
}

pub(super) fn document_finding(
    suggestion: &kaponir_core::discover::Suggestion,
    example: &kaponir_core::discover::Example,
) -> Entry {
    let occurrence = format!(
        "document/{}/{}/{}",
        example.document_id, example.start, example.end
    );
    let mut entry = new_entry(
        &occurrence,
        &example.document,
        (&example.context, None),
        &suggestion.value,
        &suggestion.kind,
        None,
        "",
    );
    entry.quote = example.context.clone();
    entry.context_span = example.context_span;
    entry.reason = suggestion.reason.clone();
    entry.categorization_state = "not_run".into();
    entry
}

fn document_findings(report: &kaponir_core::discover::Report) -> impl Iterator<Item = Entry> + '_ {
    report.suggestions.iter().flat_map(|suggestion| {
        suggestion
            .examples
            .iter()
            .map(move |example| document_finding(suggestion, example))
    })
}
pub(crate) fn reject_document_findings(
    v: &SqliteVault,
    report: &kaponir_core::discover::Report,
) -> anyhow::Result<()> {
    for item in document_findings(report) {
        if let Some(mut existing) = record::<Entry>(v, &item.id)?
            && existing.state == EntryState::Pending
        {
            existing.state = EntryState::Rejected;
            existing.updated = now_ms();
            store_entry(v, &existing)?;
        }
    }
    Ok(())
}
pub(crate) fn document_keys(report: &kaponir_core::discover::Report) -> Vec<String> {
    document_findings(report)
        .map(|entry| format!("learning:{}", entry.id))
        .collect()
}
pub(crate) fn retain_findings(
    v: &SqliteVault,
    report: &kaponir_core::discover::Report,
    enqueue_review: bool,
) -> anyhow::Result<Vec<String>> {
    document_findings(report)
        .map(|entry| {
            let key = format!("learning:{}", entry.id);
            if v.app_record(&entry.id)?.is_none() {
                store_entry(v, &entry)?;
                if enqueue_review && entry.kind != "SECRET" {
                    v.queue_finding_review(&key)?;
                }
            }
            Ok(key)
        })
        .collect()
}
