//! Run a queued job and persist the resulting findings and progress.
use super::*;

// Publish only safe metadata while the model works. The encrypted input does not
// need to be rewritten for each completed fragment or categorization batch.
pub(super) fn report_progress(
    st: &Shared,
    job: &mut Job,
    progress: LearningProgress,
) -> anyhow::Result<()> {
    job.progress = Some(progress);
    job.updated = now_ms();
    st.with_vault(|_, v| {
        anyhow::ensure!(
            *st.learning.revision_signal.borrow() == job.revision,
            "configuration_changed"
        );
        let question = if job.question.is_some() {
            record::<Value>(v, &format!("meta:{}", job.id))?
                .and_then(|m| m.get("question").cloned())
        } else {
            None
        };
        store_job_meta(v, job, question)
    })
}

pub(super) async fn process(st: &Shared, job: &mut Job, s: &Settings) -> anyhow::Result<usize> {
    if matches!(job.kind.as_str(), "turn" | "session") && !job.source.is_empty() {
        return session::process(st, job, s).await;
    }
    let discovery = if job.source.is_empty() {
        Ok(0)
    } else {
        discover_in_job(st, job, s).await
    };
    if s.analysis.review_after_answer()
        && let Some(question) = &job.question
    {
        let keys = st.with_vault(|_, v| {
            let mut keys: BTreeSet<_> = question
                .review_ids()
                .iter()
                .map(|id| format!("detector:{id}"))
                .collect();
            keys.extend(
                job_entries(v, &job.id)?
                    .into_iter()
                    .filter(|id| !id.starts_with("learning:entry:gliner:"))
                    .map(|id| format!("learning:{id}")),
            );
            Ok(keys.into_iter().collect())
        })?;
        report_progress(st, job, LearningProgress::Reviewing)?;
        let reviewed = crate::review::review_question(st, &job.id, s, keys).await;
        discovery?;
        reviewed?;
    } else {
        discovery?;
    }
    st.with_vault(|_, v| job_entry_count(v, &job.id))
}

#[derive(Deserialize)]
pub(super) struct HelperSpan {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) value: String,
    pub(super) kind: String,
    pub(super) score: f64,
}

// A projected or filtered excerpt can have different offsets from the original job.
pub(super) fn source_offset(
    original: &str,
    filtered: &str,
    start: usize,
    end: usize,
) -> Option<usize> {
    if original == filtered {
        return Some(start);
    }
    let lo = filtered.ceil_char_boundary(start.saturating_sub(24));
    let hi = filtered.floor_char_boundary((end + 24).min(filtered.len()));
    let mut matches = original.match_indices(&filtered[lo..hi]);
    let (base, _) = matches.next()?;
    matches.next().is_none().then_some(base + start - lo)
}

pub(super) fn helper_entry(
    job: &Job,
    text: &str,
    offset: usize,
    span: HelperSpan,
) -> Option<Entry> {
    if !matches!(span.kind.as_str(), "HOST" | "USER")
        || !(0.9..=1.0).contains(&span.score)
        || span.value.is_empty()
        || span.value.contains("[KNOWN]")
        || text.get(offset + span.start..offset + span.end) != Some(span.value.as_str())
    {
        return None;
    }
    let at = source_offset(&job.source, text, offset + span.start, offset + span.end)?;
    if job.source.get(at..at + span.value.len()) != Some(span.value.as_str()) {
        return None;
    }
    let mut e = new_entry(
        &job.id,
        &job.name,
        (&job.source, Some(at)),
        &span.value,
        &span.kind,
        Some(span.score),
        "GLiNER Guard",
    );
    e.id = format!(
        "learning:entry:gliner:{}",
        digest(&format!("{}:{at}:{}", job.id, span.value.len()))
    );
    e.rule_id = format!("learn-{}", &digest(&e.id)[..24]);
    e.event_id = job.question.as_ref().and_then(|q| q.origin_at(at));
    if let Some(id) = e.event_id {
        e.source = format!("{} · {id}", job.name);
    }
    e.reason = "gliner_manual_review".into();
    Some(e)
}

async fn discover_in_job(st: &Shared, job: &mut Job, s: &Settings) -> anyhow::Result<usize> {
    let mut categorization = s.categorization.clone();
    categorization.scenario = job
        .scenario
        .unwrap_or(categorization.scenario)
        .for_provider(&categorization.provider);
    let scored_review =
        s.analysis.auto_review && categorization.scenario == s.categorization.scenario;
    if scored_review {
        job.scenario = None;
    } else if categorization.provider == "api" {
        job.scenario = Some(categorization.scenario);
    }
    validate_categorization(&categorization)?;

    let (analysis_key, cat_key) = st.with_vault(|_, v| {
        anyhow::ensure!(
            *st.learning.revision_signal.borrow() == s.revision,
            "configuration_changed"
        );
        Ok((key(v, "analysis")?, key(v, s.key_role("categorization"))?))
    })?;
    let mut entries = Vec::new();
    let mut seen = BTreeSet::new();
    let engine = st.engine();
    let source = path_review::project(&job.source, &engine).into_owned();
    let context = path_review::project(&job.context, &engine);
    let filtered = filter_known(st, &source)?;
    if filtered.trim().is_empty() {
        st.with_vault(|_, v| counter(v, |c| c.skipped_known += 1))?;
        return st.with_vault(|_, v| job_entry_count(v, &job.id));
    }
    let mut analysis = document_settings(&s.analysis, &job.name);
    let source_complete = job.source_complete;
    let folded_source = (source_complete
        && job.question.is_some()
        && job.source.len() <= crate::review::remember::MAX_PROVENANCE_SOURCE)
        .then(|| job.source.to_lowercase());
    let line_quotes = diagnostics::LineQuotes::new(&job.source);
    let original_digest = digest(&job.source);
    let paths = path_review::Paths::new(&filtered, engine.codec(), engine.lexicon());
    let field = kaponir_core::mail::Field::new(&filtered, engine.codec());
    let document_fingerprint = discovery_fingerprint(
        &analysis,
        &categorization,
        &paths.evidence,
        &context,
        source_complete,
        &original_digest,
    );
    let document_cache_key = format!("learning:text:{document_fingerprint}");
    if st.with_vault(|_, v| Ok(v.app_record(&document_cache_key)?.is_some()))? {
        return st.with_vault(|_, v| job_entry_count(v, &job.id));
    }
    let fragments = plan_chunks(st, &mut analysis, &filtered, &context).await?;
    let mut pending: std::collections::VecDeque<_> = fragments
        .into_iter()
        .scan(0, |at, f| {
            let start = *at;
            *at += f.source.len();
            Some((start, f))
        })
        .collect();
    let mut errors = Vec::new();
    let helper_enabled = analysis.provider == "local" && analysis.gliner_helper;
    let mut occupied = BTreeSet::new();
    let mut helper_failed = false;
    if helper_enabled {
        let masked = engine.mask_without_s1(
            &kaponir_core::Input::text(&filtered),
            &kaponir_core::MaskOptions {
                journal: false,
                explain: true,
                ..Default::default()
            },
            &mut kaponir_core::MemoryVault::new(),
        );
        match masked {
            Ok(native) => occupied.extend(
                native
                    .explain
                    .into_iter()
                    .filter(|e| e.applied || e.verdict != kaponir_core::Verdict::Keep)
                    .map(|e| (e.start, e.end)),
            ),
            Err(_) => {
                helper_failed = true;
                job.inference
                    .push(json!({"stage":"gliner","error":"native_alignment_unavailable"}));
            }
        }
    }
    let mut helper_entries = Vec::new();
    let mut complete = Vec::new();
    let mut calls = 0;
    let mut finished = 0;
    let mut planned = pending.len();
    while let Some((offset, fragment)) = pending.pop_front() {
        if calls >= s.analysis.chunking.max_fragments {
            errors.push("document_fragment_limit".to_string());
            break;
        }
        let chunk = fragment.source.as_str();
        // A skip includes local post-model validation, not only model output.
        // The same chunk at another location or under another source may have
        // different quoting or exact occurrences and must be validated again.
        let fragment_fingerprint = digest(&format!(
            "diagnostics-v3:fragment:{document_fingerprint}:{offset}:{}",
            scenario_fingerprint(&analysis, &categorization, chunk, &fragment.context)
        ));
        let known_chunk = st.with_vault(|_, v| {
            Ok(
                v.app_record(&format!("learning:text:{fragment_fingerprint}"))?
                    .is_some(),
            )
        })?;
        if known_chunk {
            finished += 1;
            continue;
        }
        report_progress(
            st,
            job,
            LearningProgress::Detecting {
                completed: finished,
                total: planned,
                found: entries.len(),
            },
        )?;
        calls += 1;
        let result = extract(
            st,
            &analysis,
            analysis_key.clone(),
            chunk,
            &fragment.context,
            &mut job.inference,
            None,
        )
        .await;
        let mut split = false;
        let candidates = match result {
            Ok(mut candidates) => {
                for c in &mut candidates {
                    if let std::borrow::Cow::Owned(projected) =
                        path_review::project(&c.value, &engine)
                    {
                        c.value = projected;
                    }
                }
                split = candidates
                    .iter()
                    .filter(|c| grounded(chunk, c))
                    .map(|c| c.value.as_str())
                    .collect::<BTreeSet<_>>()
                    .len()
                    >= s.analysis.chunking.max_candidates;
                candidates
            }
            Err(e) => {
                let code = safe_error(&e);
                if matches!(
                    code.as_str(),
                    "model_response_truncated" | "model_context_budget_exceeded"
                ) {
                    split = true;
                } else {
                    errors.push(code);
                }
                Vec::new()
            }
        };
        let mut selected = paths.select(candidates, engine.codec(), offset..offset + chunk.len());
        if !selected.choices.is_empty() {
            // At most one additional call per fragment, even if it contains many paths.
            planned += 1;
            finished += 1;
            report_progress(
                st,
                job,
                LearningProgress::Detecting {
                    completed: finished,
                    total: planned,
                    found: entries.len(),
                },
            )?;
            let refined = extract(
                st,
                &analysis,
                analysis_key.clone(),
                chunk,
                &fragment.context,
                &mut job.inference,
                Some(&selected.choices),
            )
            .await;
            match refined
                .and_then(|reply| selected.add_refined(reply, analysis.chunking.max_candidates))
            {
                Ok(saturated) => split |= saturated,
                Err(e) => {
                    let code = safe_error(&e);
                    if matches!(
                        code.as_str(),
                        "model_response_truncated" | "model_context_budget_exceeded"
                    ) {
                        split = true;
                    } else {
                        errors.push(code);
                    }
                }
            }
        }
        for (mut c, mut at) in selected.candidates {
            use kaponir_core::mail::Target;
            let classify = |p| field.target(p, p + c.value.len(), &c.kind);
            let mut promoted = false;
            let mut address = None;
            let mut independent = None;
            let mut mixed = false;
            for pos in chunk
                .match_indices(&c.value)
                .map(|(p, _)| p + offset)
                .filter(|p| at.is_none_or(|a| a == *p))
            {
                if paths.evidence.get(pos..pos + c.value.len()) != Some(&c.value) {
                    continue;
                }
                match classify(pos) {
                    Target::Original => {
                        independent.get_or_insert(pos);
                    }
                    Target::Tokenized => mixed = true,
                    Target::Email(range)
                        if range.start == pos
                            && range.end == pos + c.value.len()
                            && c.kind == "EMAIL" =>
                    {
                        independent.get_or_insert(pos);
                    }
                    Target::Email(range) => {
                        mixed = true;
                        address.get_or_insert(range);
                    }
                }
            }
            if mixed {
                if let Some(pos) = independent {
                    at = Some(pos);
                } else if let Some(range) = address {
                    at = Some(range.start);
                    c.value = filtered[range].to_owned();
                    c.kind = "EMAIL".into();
                    c.confidence = None;
                    promoted = true;
                } else {
                    continue;
                }
            }
            if c.kind == "DOM" && !c.value.contains('.') {
                let (text, start) = match at {
                    Some(start) => (filtered.as_str(), Some(start)),
                    None => {
                        let mut hits = paths.evidence.match_indices(&c.value);
                        let first = hits.next().map(|(start, _)| start);
                        (filtered.as_str(), first.filter(|_| hits.next().is_none()))
                    }
                };
                let span = start.map(|start| [start, start + c.value.len()]);
                if let Some(host) = kaponir_core::rules::domain_target(&c.value, text, span) {
                    c.value = host.to_owned();
                }
            }
            if !grounded(&source, &c)
                || weak(&c)
                || (source_complete
                    && diagnostics::only_diagnostic(&job.source, &c.value, &line_quotes))
                || !seen.insert(c.value.to_lowercase())
            {
                continue;
            }
            if helper_enabled {
                let exact = at.or_else(|| {
                    let mut matches = chunk.match_indices(&c.value);
                    let (pos, _) = matches.next()?;
                    matches.next().is_none().then_some(offset + pos)
                });
                if let Some(pos) = exact {
                    occupied.insert((pos, pos + c.value.len()));
                }
            }
            let mut entry = new_entry(
                &job.id,
                &job.name,
                at.map_or((chunk, None), |p| (filtered.as_str(), Some(p))),
                &c.value,
                &c.kind,
                c.confidence,
                &s.analysis.model,
            );
            if promoted {
                entry.validation_reason = "email_component".into();
            }
            entry.path_suffix = at.is_some_and(|p| paths.in_suffix(p));
            if let Some(q) = &job.question {
                let pos = at.or_else(|| chunk.find(&entry.value).map(|p| offset + p));
                let exact = pos
                    .and_then(|p| source_offset(&job.source, &filtered, p, p + entry.value.len()));
                entry.event_id = exact
                    .and_then(|original| q.origin_at(original))
                    .or_else(|| {
                        let mut hits = job.source.match_indices(&entry.value);
                        let (original, _) = hits.next()?;
                        if hits.next().is_some() {
                            None
                        } else {
                            q.origin_at(original)
                        }
                    });
                if let Some(id) = entry.event_id {
                    entry.source = format!("{} · {id}", job.name);
                    // Learning entries coalesce spellings across the *whole* job.
                    // Never elevate a single anchor if another role or later piece
                    // can represent the same entry.
                    if let Some(at) = exact
                        && let Some((lo, hi)) = q.user_origin(at, at + entry.value.len(), id)
                        && hi - lo <= crate::review::remember::MAX_TEXT
                        && folded_source
                            .as_ref()
                            .is_some_and(|all| unique_review_value(all, &entry.value))
                    {
                        entry.review_user_text = Some((lo, hi, at - lo));
                    }
                }
            }
            if kaponir_core::kinds::financial_value(&entry.value)
                && kaponir_core::kinds::type_conflict(&entry.kind, &entry.value)
            {
                entry.kind = "AMOUNT".into();
                entry.validation_reason = "numeric_type_corrected".into();
            } else if kaponir_core::kinds::type_conflict(&entry.kind, &entry.value) {
                entry.validation_reason = "type_format_conflict".into();
                entry.reason = "type_format_conflict".into();
            }
            let heading = document_context(&source, &entry.quote);
            if !heading.is_empty() {
                let prefix = heading.len() + 1;
                entry.context_span = entry.context_span.map(|[a, b]| [a + prefix, b + prefix]);
                entry.quote = format!("{heading}\n{}", entry.quote);
            }
            entries.push(entry);
            if entries.len() >= 256 {
                errors.push("candidate_limit".into());
                pending.clear();
                split = false;
                break;
            }
        }
        if helper_enabled && !split && !helper_failed && helper_entries.len() < 256 {
            let reply =
                crate::worker::forward(st, "/gliner/extract", Some(json!({"text":chunk}))).await;
            let error = match reply.as_ref().err().map(|e| e.message()) {
                Some("helper_busy") => "helper_busy",
                Some("helper_not_ready") => "helper_not_ready",
                _ => "helper_unavailable",
            };
            let spans = reply
                .ok()
                .and_then(|r| serde_json::from_value::<Vec<HelperSpan>>(r.0["spans"].clone()).ok());
            if let Some(spans) = spans {
                for span in spans.into_iter().take(256 - helper_entries.len()) {
                    if chunk.get(span.start..span.end) != Some(span.value.as_str()) {
                        continue;
                    }
                    let pos = (offset + span.start, offset + span.end);
                    if paths.evidence.get(pos.0..pos.1) == Some(span.value.as_str())
                        && !occupied.contains(&pos)
                        && !(source_complete
                            && diagnostics::only_diagnostic(&job.source, &span.value, &line_quotes))
                        && let Some(entry) = helper_entry(job, &filtered, offset, span)
                    {
                        helper_entries.push((pos, entry));
                    }
                }
            } else {
                helper_failed = true;
                job.inference.push(json!({"stage":"gliner","error":error}));
            }
        }
        if split {
            if let Some((left, right)) = split_fragment(chunk) {
                planned += 2;
                pending.push_front((
                    offset + left.len(),
                    Fragment {
                        source: right.into(),
                        context: fragment.context.clone(),
                    },
                ));
                pending.push_front((
                    offset,
                    Fragment {
                        source: left.into(),
                        context: fragment.context.clone(),
                    },
                ));
            } else {
                errors.push("model_fragment_cannot_split".into());
            }
        } else {
            complete.push(fragment_fingerprint);
        }
        finished += 1;
    }
    if !scored_review {
        categorize_entries(st, job, s, &categorization, cat_key, &source, &mut entries).await?;
    }
    for (pos, entry) in helper_entries {
        if entries.len() < 256 && occupied.insert(pos) {
            entries.push(entry);
        }
    }
    save_entries(
        st,
        job,
        s.revision,
        &engine,
        &line_quotes,
        entries,
        !errors.is_empty(),
    )
    .await?;
    if let Some(code) = errors.first() {
        anyhow::bail!(code.clone());
    }
    st.with_vault(|_, v| {
        if helper_failed {
            return Ok(());
        }
        complete.push(document_fingerprint);
        for fingerprint in complete {
            put(
                v,
                &format!("learning:text:{fingerprint}"),
                "learning-text",
                &json!({"created":now_ms()}),
            )?;
        }
        Ok(())
    })?;
    st.with_vault(|_, v| job_entry_count(v, &job.id))
}

async fn categorize_entries(
    st: &Shared,
    job: &mut Job,
    s: &Settings,
    categorization: &CategorizationSettings,
    cat_key: Option<String>,
    source: &str,
    entries: &mut [Entry],
) -> anyhow::Result<()> {
    let total = entries.len();
    let inference = &s.categorization.inference;
    let mut position = 0;
    while position < total {
        let start = position;
        let budget = inference
            .context_tokens
            .saturating_sub(inference.reserve_tokens + inference.max_output_tokens);
        let mut used = 1024;
        while position < total && position - start < inference.batch_size {
            let cost = entries[position].quote.len() + entries[position].value.len() + 160;
            if matches!(categorization.provider.as_str(), "api" | "s1")
                && position > start
                && used + cost > budget
            {
                break;
            }
            used += cost;
            position += 1;
        }
        let batch = &mut entries[start..position];
        if categorization.provider != "none" {
            let model = if categorization.provider == "local" {
                categorization.model.clone()
            } else {
                categorization
                    .http
                    .model
                    .clone()
                    .unwrap_or_else(|| "s1".into())
            };
            report_progress(
                st,
                job,
                LearningProgress::Categorizing {
                    completed: start,
                    total,
                    model,
                },
            )?;
        }
        for entry in batch.iter_mut() {
            entry.categorization_state = if s.categorization.provider == "none" {
                "disabled"
            } else {
                "running"
            }
            .into();
            entry.classifier = if s.categorization.provider == "none" {
                String::new()
            } else if s.categorization.provider == "local" {
                s.categorization.model.clone()
            } else {
                s.categorization
                    .http
                    .model
                    .clone()
                    .unwrap_or_else(|| "s1".into())
            };
        }
        if categorization.scenario != Scenario::Standard {
            let ids: Vec<_> = (0..batch.len()).map(|i| format!("t{i}")).collect();
            let targets: Vec<_> = batch
                .iter()
                .zip(&ids)
                .map(|(e, id)| scenario::Target {
                    id,
                    value: &e.value,
                    quote: &e.quote,
                    verified_at: e.context_span.map(|[at, _]| at),
                })
                .collect();
            match scenario::check(
                st,
                categorization,
                cat_key.clone(),
                &targets,
                Some(source),
                None,
            )
            .await
            {
                Ok(rows) => {
                    for (e, row) in batch.iter_mut().zip(rows) {
                        if let Some(kind) = &row.kind {
                            e.kind = kind.clone();
                            e.classification_proposed_kind = kind.clone();
                        }
                        if let Some(scope) = row.scope {
                            e.scope = scope;
                        }
                        e.categorization_state = if row.kind.is_some() && row.verdict != "review" {
                            "succeeded"
                        } else {
                            "verdict_only"
                        }
                        .into();
                        e.reason = match row.verdict.as_str() {
                            "keep" => "classifier_keep",
                            "mask" => "scenario_mask",
                            _ => "scenario_review",
                        }
                        .into();
                        e.scenario_result = Some(row);
                    }
                }
                Err(error) => {
                    for entry in batch {
                        entry.categorization_state = "failed".into();
                        entry.reason = safe_error(&error);
                    }
                }
            }
            continue;
        }
        match classify(st, &s.categorization, cat_key.clone(), batch).await {
            Ok(decisions) => {
                for (e, c) in batch.iter_mut().zip(decisions) {
                    e.categorization_state = "succeeded".into();
                    e.classification_confidence = Some(f64::from(c.confidence));
                    e.classification_action = c.explicit_action.then_some(c.action);
                    e.confidence = confidence(e.extraction_confidence, e.classification_confidence);
                    e.classifier = if s.categorization.provider == "local" {
                        s.categorization.model.clone()
                    } else {
                        s.categorization
                            .http
                            .model
                            .clone()
                            .unwrap_or_else(|| "s1".into())
                    };
                    e.classification_proposed_kind = c.kind.clone();
                    e.kind = c.kind;
                    e.scope = c.scope;
                    if e.validation_reason == "type_format_conflict" {
                        e.reason.clear();
                        e.validation_reason = "type_rechecked".into();
                    }
                    if kaponir_core::kinds::type_conflict(&e.kind, &e.value) {
                        e.categorization_state = "failed".into();
                        e.reason = "type_format_conflict".into();
                        e.confidence = None;
                        if kaponir_core::kinds::financial_value(&e.value) {
                            e.kind = "AMOUNT".into();
                        }
                    }
                    if c.action == RuleAction::Keep {
                        e.reason = "classifier_keep".into();
                        e.state = EntryState::Pending;
                    }
                }
            }
            Err(e) => {
                for entry in batch {
                    entry.categorization_state = if s.categorization.provider == "none" {
                        "disabled"
                    } else {
                        "failed"
                    }
                    .into();
                    entry.reason = safe_error(&e);
                }
            }
        }
    }
    Ok(())
}

async fn save_entries(
    st: &Shared,
    job: &mut Job,
    revision: u64,
    engine: &kaponir_core::Engine,
    line_quotes: &diagnostics::LineQuotes,
    entries: Vec<Entry>,
    partial: bool,
) -> anyhow::Result<()> {
    let source_complete = job.source_complete;
    // A settings change during inference must never apply results under a different policy.
    anyhow::ensure!(st.learning.snapshot().analysis.enabled, "analysis_paused");
    anyhow::ensure!(
        st.learning.snapshot().revision == revision,
        "configuration_changed"
    );
    report_progress(
        st,
        job,
        LearningProgress::Saving {
            found: entries.len(),
        },
    )?;
    // A queued job may run before the first HTTP request after a restart.
    st.ensure_current_rules().await?;
    st.ensure_current_observations().await?;
    for mut e in entries {
        let _guard = st.rule_changes.lock().await;
        anyhow::ensure!(
            *st.learning.revision_signal.borrow() == revision,
            "configuration_changed"
        );
        anyhow::ensure!(
            engine.lexicon().filename_exception_extensions
                == st.engine().lexicon().filename_exception_extensions,
            "configuration_changed"
        );
        let existing = st.with_vault(|_, v| record::<Entry>(v, &e.id))?;
        let is_new = existing.is_none();
        if let Some(mut existing) = existing {
            if existing.state == EntryState::Applying {
                reconcile_entry(st, &mut existing)?;
            }
            if existing.state != EntryState::Pending || existing.reason != "interrupted_application"
            {
                continue;
            }
        }
        // Only discard evidenced Git object IDs from heuristic findings. This
        // does not install a KEEP rule or affect the masking engine.
        if matches!(e.kind.as_str(), "PROJ" | "CUSTOM" | "MODULE" | "ID")
            && e.proposed_kind != "SECRET"
            && e.classification_proposed_kind != "SECRET"
            && e.validation_reason.is_empty()
            && source_complete
            && is_git_object_reference(&job.source, &e.value)
            && line_quotes.clear_for_legacy_git(&job.source, &e.value)
        {
            continue;
        }
        if matches!(e.kind.as_str(), "PROJ" | "CUSTOM" | "MODULE")
            && e.proposed_kind != "SECRET"
            && e.classification_proposed_kind != "SECRET"
            && e.validation_reason.is_empty()
            && e.context_span.is_some_and(|[a, b]| {
                e.quote.get(a..b) == Some(e.value.as_str()) && git_record_at(&e.quote, &e.value, a)
            })
            && source_complete
            && is_git_identifier(&job.source, &e.value)
            && line_quotes.clear_for_legacy_git(&job.source, &e.value)
        {
            e.kind = "ID".into();
            e.validation_reason = "git_id_corrected".into();
        }
        let (blocked, manual) =
            st.with_vault(|_, v| Ok((rejected_value(v, &e.value)?, manual_only(v, &e.value)?)))?;
        if blocked {
            e.state = EntryState::Rejected;
            e.reason = "previously_rejected".into();
        }
        let target = if e.kind == "DOM" {
            kaponir_core::rules::domain_target(&e.value, &e.quote, e.context_span)
        } else {
            Some(e.value.as_str())
        };
        let c = Candidate {
            path: None,
            value: target.unwrap_or_default().to_owned(),
            kind: e.kind.clone(),
            confidence: e.confidence,
        };
        let policy = st.learning.snapshot().analysis;
        anyhow::ensure!(policy.enabled, "analysis_paused");
        if e.state == EntryState::Pending
            && (!source_complete
                && (diagnostics::only_diagnostic(&job.source, &e.value, line_quotes)
                    || is_git_object_reference(&job.source, &e.value)
                    || is_git_identifier(&job.source, &e.value))
                || partial && e.reason.is_empty())
        {
            e.reason = "analysis_partial".into();
        }
        let eligible = !blocked
            && !manual
            && e.validation_reason != "email_component"
            && target.is_some()
            && e.reason.is_empty()
            && !matches!(
                e.validation_reason.as_str(),
                "numeric_type_corrected"
                    | "type_format_conflict"
                    | "type_rechecked"
                    | "git_id_corrected"
            )
            && !weak(&c)
            && e.confidence.is_some_and(|p| p > policy.threshold)
            && policy.auto_apply;
        st.with_vault(|_, v| {
            if let Some((lo, hi, at)) = e.review_user_text
                && let Some(text) = job.source.get(lo..hi)
            {
                bind_review_ingress(st, v, &mut e, text, at);
            }
            if policy.auto_review
                && !e.id.starts_with("learning:entry:gliner:")
                && !(policy.review_after_answer() && job.question.is_some())
                && is_new
                && !eligible
                && e.state == EntryState::Pending
                && e.kind != "SECRET"
            {
                v.transaction(|| {
                    store_entry(v, &e)?;
                    v.queue_finding_review(&format!("learning:{}", e.id))?;
                    Ok(())
                })
            } else {
                store_entry(v, &e)
            }
        })?;
        if eligible || e.state == EntryState::Applying {
            apply_entry(st, &mut e, true)?;
        }
    }
    Ok(())
}
