//! Rule catalog, previews, edits and audit endpoints.
use super::*;

pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route(
            "/api/v1/ui/rules/audit",
            get(audit_rules).put(update_audit_rule),
        )
        .route(
            "/api/v1/ui/rules/audit/memory",
            put(update_memory_audit).delete(forget_memory_audit),
        )
        .route("/api/v1/ui/rule-packs", get(pack_catalog).put(toggle_pack))
        .route("/api/v1/ui/rules/preview", post(preview_rule))
        .route("/api/v1/rules", get(rules).post(add_rule))
        .route("/api/v1/ui/rules", get(rules).post(add_rule))
        .route(
            "/api/v1/ui/rules/{scope}/{index}",
            delete(remove_rule).patch(update_rule_pattern),
        )
        .route("/api/v1/ui/rules/{scope}/domains", put(set_domains))
        .route("/api/v1/ui/rules/{scope}/emails", post(email_rules))
        .route("/api/v1/rules/{scope}/emails", post(email_rules))
        .route(
            "/api/v1/rules/{scope}/{index}",
            delete(remove_rule).patch(update_rule_pattern),
        )
        .route("/api/v1/rules/{scope}/public-packs", put(set_public_packs))
        .route("/api/v1/rules/{scope}/domains", put(set_domains))
}

// ---------- rules ----------

fn weak_value_reason(kind: &str, value: &str) -> Option<&'static str> {
    if kaponir_core::discover::weak_business_value(kind, value) {
        Some("weak_value")
    } else if kind == "IP"
        && (value.parse::<std::net::IpAddr>().is_err() || value.replace(':', "").len() < 2)
    {
        Some("invalid_ip")
    } else {
        None
    }
}

fn memory_audit_reason(kind: &str, value: &str) -> Option<&'static str> {
    if kaponir_core::kinds::type_conflict(kind, value) {
        Some("type_format_conflict")
    } else if kind == "DOM" && value.chars().count() <= 3 {
        Some("short_domain")
    } else {
        weak_value_reason(kind, value)
    }
}

fn memory_audit_items(st: &Shared) -> anyhow::Result<(Vec<serde_json::Value>, String)> {
    let (values, ignored) = st.with_vault(|_, v| {
        let ignored: Vec<(String, String)> = v
            .private_setting(crate::state::MEMORY_AUDIT_SETTING)?
            .map(|b| serde_json::from_slice(&b))
            .transpose()?
            .unwrap_or_default();
        Ok((v.session_values(10_000)?, ignored))
    })?;
    let mut candidates = std::collections::BTreeMap::new();
    for value in values {
        if let Some(reason) = memory_audit_reason(&value.kind, &value.text) {
            candidates.insert(
                (value.kind, value.text.to_lowercase()),
                (value.text, reason, false),
            );
        }
    }
    for (kind, value) in ignored {
        let reason = memory_audit_reason(&kind, &value).unwrap_or("disabled");
        candidates.insert((kind, value.to_lowercase()), (value, reason, true));
    }
    let mut items: Vec<serde_json::Value> = candidates.into_iter().map(|((kind,_),(value,reason,disabled))| {
        let id = crate::state::memory_id(&kind, &value);
        json!({"scope":"memory","index":id,"rule":{"kind":kind,"value":value,"disabled":disabled,"note":"Память сессии · источник не сохранён"},"reason":"session_memory","detail_reason":reason})
    }).collect();
    let revision = blake3::hash(&serde_json::to_vec(&items)?)
        .to_hex()
        .to_string();
    for item in &mut items {
        item["revision"] = json!(revision);
    }
    Ok((items, revision))
}
#[derive(Deserialize)]
struct MemoryAuditSelection {
    ids: Vec<String>,
    revision: String,
}

#[derive(Deserialize)]
struct MemoryAuditReq {
    #[serde(flatten)]
    selection: MemoryAuditSelection,
    disabled: bool,
}
fn selected_memory_items(
    st: &Shared,
    req: &MemoryAuditSelection,
) -> Result<Vec<serde_json::Value>, ApiError> {
    let (items, revision) = memory_audit_items(st).map_err(internal)?;
    if req.ids.is_empty() || req.ids.len() > 10_000 {
        return Err(bad("select at least one memory value"));
    }
    let ids: std::collections::HashSet<_> =
        items.iter().filter_map(|i| i["index"].as_str()).collect();
    if req.revision != revision || req.ids.iter().any(|id| !ids.contains(id.as_str())) {
        return Err(error(
            StatusCode::CONFLICT,
            "memory changed; refresh the audit",
        ));
    }
    let selected: std::collections::HashSet<_> = req.ids.iter().map(String::as_str).collect();
    Ok(items
        .into_iter()
        .filter(|i| i["index"].as_str().is_some_and(|id| selected.contains(id)))
        .collect())
}

async fn forget_memory_audit(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<MemoryAuditSelection>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    control(&st)?;
    let _rules = st.rule_changes.lock().await;
    selected_memory_items(&st, &req)?;
    st.forget_session_memory(&req.ids.into_iter().collect())
        .map_err(internal)?;
    Ok(Json(json!({"ok":true})).into_response())
}

async fn update_memory_audit(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<MemoryAuditReq>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    control(&st)?;
    let _rules = st.rule_changes.lock().await;
    let items = selected_memory_items(&st, &req.selection)?;
    st.with_vault(|_, v| {
        let mut ignored: Vec<(String, String)> = v
            .private_setting(crate::state::MEMORY_AUDIT_SETTING)?
            .map(|b| serde_json::from_slice(&b))
            .transpose()?
            .unwrap_or_default();
        for item in &items {
            let kind = item["rule"]["kind"].as_str().unwrap_or_default();
            let value = item["rule"]["value"].as_str().unwrap_or_default();
            ignored.retain(|(k, x)| k != kind || x.to_lowercase() != value.to_lowercase());
            if req.disabled {
                ignored.push((kind.to_string(), value.to_string()));
            }
        }
        v.set_private_setting(
            crate::state::MEMORY_AUDIT_SETTING,
            &serde_json::to_vec(&ignored)?,
        )?;
        Ok(())
    })
    .map_err(internal)?;
    st.refresh_suppressed();
    drop(_rules);
    audit_rules(State(st), headers).await
}

async fn audit_rules(State(st): State<Shared>, headers: HeaderMap) -> ApiResult {
    authorized(&st, &headers, true)?;
    let mut items = Vec::new();
    for set in control(&st)?.rules().map_err(internal)? {
        let revision = set.revision().map_err(internal)?;
        for (index, rule) in set.file.rules.iter().enumerate() {
            let value = rule.value.as_deref().unwrap_or_default();
            let reason = if kaponir_core::kinds::type_conflict(&rule.kind, value) {
                "type_format_conflict"
            } else if matches!(rule.kind.as_str(), "FNAME" | "LNAME")
                && [
                    "thu", "nov", "mon", "tue", "wed", "fri", "sat", "sun", "jan", "feb", "mar",
                    "apr", "sep", "oct", "dec",
                ]
                .contains(&value.to_lowercase().as_str())
            {
                "ambiguous_calendar_name"
            } else if rule.kind == "PROJ" && rule.note.contains("paths") {
                "unconfirmed_path_project"
            } else if let Some(reason) = rule
                .value
                .as_deref()
                .and_then(|v| weak_value_reason(&rule.kind, v))
            {
                reason
            } else if rule.note.contains("auto") || rule.note.contains("discover") {
                "generated_rule"
            } else if rule.disabled {
                "disabled"
            } else {
                ""
            };
            if !reason.is_empty() {
                items.push(json!({"scope":set.scope,"index":index,"revision":revision,"rule":rule,
                    "reason":if rule.disabled { "disabled" } else { reason }, "detail_reason":reason}));
            }
        }
    }
    items.extend(memory_audit_items(&st).map_err(internal)?.0);
    Ok(Json(json!({"items":items})).into_response())
}
#[derive(Deserialize)]
struct AuditRuleReq {
    scope: Scope,
    index: Option<usize>,
    #[serde(default)]
    indices: Vec<usize>,
    revision: String,
    disabled: bool,
}
async fn update_audit_rule(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<AuditRuleReq>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    let indices = if req.indices.is_empty() {
        vec![req.index.ok_or_else(|| bad("select at least one rule"))?]
    } else {
        req.indices
    };
    if indices.len() > 10_000 {
        return Err(bad("too many selected rules"));
    }
    st.set_rules_disabled(req.scope, &indices, &req.revision, req.disabled)
        .await
        .map_err(rule_edit_error)?;
    audit_rules(State(st), headers).await
}

async fn rules(State(st): State<Shared>, headers: HeaderMap) -> ApiResult {
    authorized(&st, &headers, true)?;
    tokio::task::spawn_blocking(move || rules_sync(st))
        .await
        .map_err(|e| internal(e.into()))?
}

fn rules_sync(st: Shared) -> ApiResult {
    let _rules = st.rule_changes.blocking_lock();
    let sets = control(&st)?.rules().map_err(internal)?;
    let mut result = Vec::with_capacity(sets.len());
    for set in sets {
        let revision = set.revision().map_err(internal)?;
        let mut ordinary = Vec::new();
        let mut domain = Vec::new();
        let mut domain_hosts = Vec::new();
        for (index, rule) in set.file.rules.iter().enumerate() {
            if !rule.is_domain_rule() {
                ordinary.push(index);
            } else if rule.plain_domain().is_none() {
                domain.push(index);
                if let Some(host) = rule.domain_host() {
                    domain_hosts.push(host.to_ascii_lowercase());
                }
            }
        }
        result.push(json!({"scope":set.scope, "location":set.location, "file":set.file.into_storage(),
            "rule_indices":ordinary, "domain_indices":domain, "domain_hosts":domain_hosts,
            "public_pack_catalog":kaponir_core::rules::PublicPack::ALL.map(|id| json!({"id":id,"entries":id.entries()})),
            "revision":revision}));
    }
    Ok(Json(result).into_response())
}

async fn pack_catalog(State(st): State<Shared>, headers: HeaderMap) -> ApiResult {
    authorized(&st, &headers, true)?;
    let _guard = st.rule_changes.lock().await;
    let ctl = st.control.as_deref();
    let sets = ctl
        .map(|c| c.rules())
        .transpose()
        .map_err(internal)?
        .unwrap_or_default();
    let mut public: Vec<_> = kaponir_core::rules::PublicPack::ALL
        .into_iter()
        .filter_map(|pack| {
            let enabled = pack.enabled(sets.iter().map(|s| (s.scope, &s.file)));
            (ctl.is_some() && (!pack.legacy_effect() || enabled)).then(|| {
                json!({
                    "id": pack, "entries": pack.entries(), "enabled": enabled,
                    "legacy": pack.legacy_effect(),
                })
            })
        })
        .collect();
    let catalog = ctl
        .map(|c| c.data_packs())
        .transpose()
        .map_err(internal)?
        .flatten();
    let editable = catalog.is_some();
    if editable {
        use kaponir_core::rules::FilenameExceptions;
        let settings = FilenameExceptions::from_sets(sets.iter().map(|s| (s.scope, &s.file)));
        public.push(json!({
            "id": FilenameExceptions::KEY, "enabled": settings.enabled, "legacy": false,
            "entries": FilenameExceptions::EXTENSIONS,
            "selected": settings.extensions,
        }));
    }
    let data = catalog.unwrap_or_else(|| {
        st.engine()
            .packs()
            .iter()
            .map(|p| {
                let i = p.info();
                crate::DataPackSetting {
                    key: i.id.clone(),
                    id: i.id.clone(),
                    version: i.version.clone(),
                    description: i.description.clone(),
                    enabled: true,
                }
            })
            .collect()
    });
    Ok(Json(json!({"public":public, "data":data, "editable":editable})).into_response())
}

#[derive(Deserialize)]
struct PackSwitch {
    key: String,
    enabled: bool,
}

async fn toggle_pack(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<PackSwitch>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    let ctl = control(&st)?;
    let _guard = st.rule_changes.lock().await;
    let engine = ctl
        .toggle_pack(&req.key, req.enabled)
        .map_err(|e| rule_edit_error(RuleEditError::from_edit(e)))?;
    st.replace_engine(engine);
    Ok(Json(json!({"ok":true})).into_response())
}

#[derive(Deserialize)]
struct RulePreview {
    text: String,
    rule: Rule,
    scope: Scope,
}

async fn preview_rule(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<RulePreview>,
) -> ApiResult {
    use kaponir_core::{
        AnalyzeCtx, Recognizer,
        rules::{RuleFile, ScopedRules},
    };
    authorized(&st, &headers, true)?;
    if req.text.len() > 32768 {
        return Err(bad("sample text exceeds 32 KiB"));
    }
    let matcher = kaponir_recognizers::RulesRecognizer::new(&[ScopedRules {
        scope: req.scope,
        file: RuleFile {
            rules: vec![req.rule],
            ..Default::default()
        },
    }])
    .map_err(bad)?;
    let mut hits = Vec::new();
    matcher.analyze(
        &Input::text(&req.text),
        &AnalyzeCtx {
            codec: st.engine().codec(),
            ..AnalyzeCtx::new(st.engine().lexicon())
        },
        &mut hits,
    );
    let mut spans = hits
        .iter()
        .map(|hit| [hit.start, hit.end])
        .collect::<Vec<_>>();
    spans.sort_unstable();
    spans.dedup();
    Ok(Json(json!({"spans":spans})).into_response())
}

#[derive(Deserialize)]
struct AddRuleReq {
    scope: Scope,
    rule: Rule,
}

async fn add_rule(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<AddRuleReq>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    let mut rule = req.rule;
    let patterns = [&rule.value, &rule.template, &rule.regex]
        .iter()
        .filter(|p| p.as_ref().is_some_and(|s| !s.trim().is_empty()))
        .count();
    if patterns != 1 {
        return Err(bad("exactly one of value, template, regex is required"));
    }
    if rule.enforced && req.scope != Scope::Global {
        return Err(bad("enforced applies only to global rules"));
    }
    rule.kind = if rule.action == RuleAction::Keep {
        "KEEP".into()
    } else {
        rule.kind.trim().to_ascii_uppercase()
    };
    if rule.kind.is_empty() || !rule.kind.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(bad("kind must be latin letters and digits, e.g. SVC"));
    }
    st.add_rule(req.scope, rule)
        .await
        .map_err(rule_edit_error)?;
    Ok(Json(json!({"ok": true})).into_response())
}

#[derive(Deserialize)]
struct RuleRevisionQuery {
    revision: Option<String>,
}

async fn remove_rule(
    State(st): State<Shared>,
    headers: HeaderMap,
    Path((scope, index)): Path<(Scope, usize)>,
    Query(query): Query<RuleRevisionQuery>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    let removed = st
        .remove_rule(scope, index, query.revision.as_deref())
        .await
        .map_err(rule_edit_error)?;
    Ok(Json(json!({"removed": removed})).into_response())
}

#[derive(Deserialize)]
struct UpdateRulePatternReq {
    revision: String,
    pattern: RulePattern,
    fields: Option<RuleEditFields>,
}

async fn update_rule_pattern(
    State(st): State<Shared>,
    headers: HeaderMap,
    Path((scope, index)): Path<(Scope, usize)>,
    Json(mut req): Json<UpdateRulePatternReq>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    if let Some(fields) = &mut req.fields {
        if fields.enforced && scope != Scope::Global {
            return Err(bad("enforced applies only to global rules"));
        }
        fields.kind = if fields.action == RuleAction::Keep {
            fields.strategy = None;
            if fields.kind.trim().eq_ignore_ascii_case("DOM") {
                "DOM"
            } else {
                "KEEP"
            }
            .into()
        } else {
            fields.kind.trim().to_ascii_uppercase()
        };
        if fields.kind.is_empty()
            || !fields
                .kind
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            return Err(bad("kind must be latin letters and digits, e.g. SVC"));
        }
    }
    st.update_rule_pattern(scope, index, &req.revision, req.pattern, req.fields)
        .await
        .map_err(rule_edit_error)?;
    Ok(Json(json!({"ok": true})).into_response())
}

#[derive(Deserialize)]
struct PublicPacksReq {
    packs: Vec<kaponir_core::rules::PublicPack>,
    revision: String,
}
async fn set_public_packs(
    State(st): State<Shared>,
    headers: HeaderMap,
    Path(scope): Path<Scope>,
    Json(req): Json<PublicPacksReq>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    st.set_public_packs(scope, &req.packs, &req.revision)
        .await
        .map_err(rule_edit_error)?;
    Ok(Json(json!({"ok":true})).into_response())
}

#[derive(Deserialize)]
struct MailList {
    values: Vec<String>,
    revision: Option<String>,
    #[serde(default)]
    enforced: bool,
    preview: Option<String>,
}

async fn email_rules(
    State(st): State<Shared>,
    headers: HeaderMap,
    Path(scope): Path<Scope>,
    Json(req): Json<MailList>,
) -> ApiResult {
    use kaponir_core::rules::MatchType;
    authorized(&st, &headers, true)?;
    if req.values.is_empty() || req.values.len() > 1000 || (req.enforced && scope != Scope::Global)
    {
        return Err(bad("invalid_email_rule"));
    }
    let mut keys = std::collections::BTreeSet::new();
    for value in req.values {
        keys.insert(
            kaponir_core::mail::selector(value.trim()).ok_or_else(|| bad("invalid_email_rule"))?,
        );
    }
    let rules = keys
        .into_iter()
        .map(|value| Rule {
            match_type: MatchType::Email,
            kind: "EMAIL".into(),
            value: Some(value),
            enforced: req.enforced,
            ..Default::default()
        })
        .collect();
    if let Some(text) = req.preview {
        use kaponir_core::rules::{RuleFile, ScopedRules};
        if text.len() > 64 * 1024 {
            return Err(bad("invalid_email_rule"));
        }
        let rec = kaponir_recognizers::RulesRecognizer::new(&[ScopedRules {
            scope,
            file: RuleFile {
                rules,
                ..Default::default()
            },
        }])
        .map_err(|e| internal(e.into()))?;
        let engine = kaponir_core::Engine::builder([0; 32])
            .token_prefix(st.engine().codec().prefix().to_owned())
            .recognizer(Box::new(rec))
            .build()
            .map_err(|e| internal(e.into()))?;
        let masked = engine
            .mask(
                &kaponir_core::Input::text(&text),
                &MaskOptions::default(),
                &mut kaponir_core::MemoryVault::new(),
            )
            .map_err(|e| internal(e.into()))?;
        return Ok(
            Json(json!({"text":masked.text,"count":masked.replacements.len()})).into_response(),
        );
    }
    st.add_emails(scope, rules, req.revision.as_deref())
        .await
        .map_err(rule_edit_error)?;
    Ok(Json(json!({"ok":true})).into_response())
}

#[derive(Deserialize)]
struct DomainsReq {
    domains: Vec<String>,
}

async fn set_domains(
    State(st): State<Shared>,
    headers: HeaderMap,
    Path(scope): Path<Scope>,
    Query(query): Query<RuleRevisionQuery>,
    Json(req): Json<DomainsReq>,
) -> ApiResult {
    authorized(&st, &headers, true)?;
    st.set_corp_domains(scope, &req.domains, query.revision.as_deref())
        .await
        .map_err(rule_edit_error)?;
    Ok(Json(json!({"ok": true})).into_response())
}
