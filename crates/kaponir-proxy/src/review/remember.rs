//! An explicit, reversible receipt for a review conflict. It is not a KEEP rule,
//! a learning exclusion, or evidence that a request was protected.
use super::{
    ResultJson, bad, coverage::ActiveRules, excerpt_signature, operator_action_item, random_id,
};
use crate::{
    RuleSet, Shared,
    server::{authorized, error, internal},
    traffic::{Usage, now_ms},
};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use kaponir_core::{
    Engine, Origin, Scope,
    rules::{Rule, RuleAction},
};
use kaponir_vault::SqliteVault;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{sync::Arc, sync::atomic::Ordering::Relaxed};

pub(crate) const RECORD: &str = "review-conflict-memory:v1";
const LIMIT: usize = 256;
const SOURCE_INDEX: &str = "review-conflict-source:v1";
const PER_SOURCE: usize = 8;
pub(crate) const MAX_PROVENANCE_SOURCE: usize = 4096;
pub(crate) const MAX_TEXT: usize = 512;

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Action {
    Mask,
    Keep,
}
impl Action {
    fn from_str(action: &str) -> Option<Self> {
        match action {
            "mask" => Some(Self::Mask),
            "keep" => Some(Self::Keep),
            _ => None,
        }
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Attempt {
    action: Action,
    kind: String,
    scope: Scope,
}
impl Attempt {
    fn new(action: &str, kind: &str, scope: Scope) -> Option<Self> {
        valid_kind(kind).then_some(Self {
            action: Action::from_str(action)?,
            kind: kind.into(),
            scope,
        })
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct RuleRef {
    id: String,
    kind: String,
    scope: Scope,
    action: Action,
}
fn valid_kind(kind: &str) -> bool {
    !kind.is_empty()
        && kind.len() <= 32
        && kind
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
}
impl RuleRef {
    fn matched(rule: &super::coverage::RuleMatch) -> Option<Self> {
        let id = rule.id.as_ref()?;
        (!id.is_empty() && id.len() <= 128 && valid_kind(&rule.kind)).then(|| Self {
            id: id.clone(),
            kind: rule.kind.clone(),
            scope: rule.scope,
            action: match rule.action {
                kaponir_core::rules::RuleAction::Mask => Action::Mask,
                kaponir_core::rules::RuleAction::Keep => Action::Keep,
            },
        })
    }

    fn read(rule: &Value) -> Option<Self> {
        let saved: Self = serde_json::from_value(rule.clone()).ok()?;
        (!saved.id.is_empty() && saved.id.len() <= 128 && valid_kind(&saved.kind)).then_some(saved)
    }
}

struct Excerpt<'a> {
    value: &'a str,
    text: &'a str,
    span: [usize; 2],
    kind: &'a str,
}
impl<'a> Excerpt<'a> {
    fn from_item(item: &'a Value) -> Option<Self> {
        let kind = item["kind"].as_str()?;
        let value = item["value"].as_str()?;
        let text = item["context"].as_str()?;
        let span: [usize; 2] = serde_json::from_value(item["context_span"].clone()).ok()?;
        Self::find(value, text, kind).filter(|candidate| candidate.span == span)
    }

    fn find(value: &'a str, text: &'a str, kind: &'a str) -> Option<Self> {
        if text.len() > MAX_TEXT || value.is_empty() || !valid_kind(kind) {
            return None;
        }
        let start = text.find(value)?;
        // Also reject overlapping duplicates.
        if text[start + value.chars().next()?.len_utf8()..].contains(value) {
            return None;
        }
        Some(Self {
            value,
            text,
            span: [start, start + value.len()],
            kind,
        })
    }

    fn id(&self, v: &SqliteVault, owner: &str) -> String {
        let [a, b] = self.span;
        v.review_conflict_fingerprint(&[
            "excerpt",
            owner,
            self.kind,
            self.value,
            self.text,
            &a.to_string(),
            &b.to_string(),
        ])
    }

    fn covering<'r>(
        &self,
        rules: &'r ActiveRules,
        protected: bool,
    ) -> Option<&'r super::coverage::RuleMatch> {
        rules.covering_finding(self.value, self.text, Some(self.span), protected, self.kind)
    }
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
struct Delivery {
    event: u64,
    started: u64,
}

#[derive(Serialize, Deserialize)]
struct Mark {
    version: String,
    created: u64,
    #[serde(default)]
    finding_key: String,
    policy: String,
    rule: String,
    action: Action,
    kind: String,
    scope: Scope,
    risk: String,
    attempt: Attempt,
    origin: String,
    source: String,
    finding_scope: Scope,
    protected: bool,
    #[serde(default)]
    ingress: Option<Ingress>,
    #[serde(default)]
    destination: Option<String>,
    // Only a route-verified transformation can create these values.
    confirmed: u64,
    last: Option<Delivery>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Ingress {
    excerpt: String,
    source: String,
    #[serde(default)]
    anchor: String,
}

fn source_key(v: &SqliteVault, owner: &str, text: &str) -> String {
    v.review_conflict_fingerprint(&["source", owner, text])
}

pub(crate) fn ingress(
    v: &SqliteVault,
    owner: &str,
    value: &str,
    text: &str,
    kind: &str,
    at: usize,
) -> Option<Ingress> {
    let piece = Excerpt::find(value, text, kind)?;
    (piece.span[0] == at).then(|| Ingress {
        excerpt: piece.id(v, owner),
        source: source_key(v, owner, text),
        // Keep the exact span comparable when the fresh assessment changes type.
        // A value alone, even in the same event, is not evidence of identity.
        anchor: v.review_conflict_fingerprint(&[
            "span",
            owner,
            text,
            value,
            &at.to_string(),
            &piece.span[1].to_string(),
        ]),
    })
}

fn item_ingress(item: &Value) -> Option<Ingress> {
    serde_json::from_value(item["review_ingress"].clone()).ok()
}

fn mark_id(v: &SqliteVault, owner: &str, item: &Value, piece: &Excerpt<'_>) -> String {
    item_ingress(item)
        .map(|i| i.excerpt)
        // A note about a document, detector aggregate or legacy item is
        // useful to the operator, but must never acquire delivery evidence
        // from a later independent user message with matching prose.
        .unwrap_or_else(|| v.review_conflict_fingerprint(&["queue-only", &piece.id(v, owner)]))
}

fn rule_key(v: &SqliteVault, rule: &RuleRef) -> String {
    v.review_conflict_fingerprint(&["rule", &json!(rule).to_string()])
}

fn risk(v: &SqliteVault, item: &Value) -> String {
    risk_fields(v, item, &item["recommendation"], &item["proposal"])
}

fn risk_fields(v: &SqliteVault, item: &Value, rec: &Value, proposal: &Value) -> String {
    v.review_conflict_fingerprint(&[
        "risk",
        &json!([
            item["proposed_kind"],
            item["classification_proposed_kind"],
            item["categorization_state"],
            item["validation_reason"],
            item["classification_action"],
            item["scenario_result"]["verdict"],
            rec["state"],
            rec["action"],
            rec["kind"],
            rec["scope"],
            rec["reason"],
            proposal["action"],
            proposal["kind"],
            proposal["scope"],
            proposal["source"],
            proposal["declined"],
        ])
        .to_string(),
    ])
}

fn key(id: &str) -> String {
    format!("{RECORD}:{id}")
}

fn get(v: &SqliteVault, id: &str) -> anyhow::Result<Option<Mark>> {
    v.app_record(&key(id))?
        .map(|b| Ok(serde_json::from_slice(&b)?))
        .transpose()
}

fn put(v: &SqliteVault, id: &str, mark: &Mark) -> anyhow::Result<()> {
    v.put_app_record(&key(id), RECORD, &serde_json::to_vec(mark)?)?;
    Ok(())
}

fn source_index(source: &str) -> String {
    format!("{SOURCE_INDEX}:{source}")
}

fn source_marks(v: &SqliteVault, source: &str) -> anyhow::Result<Vec<String>> {
    v.app_record(&source_index(source))?
        .map(|bytes| Ok(serde_json::from_slice(&bytes)?))
        .transpose()
        .map(|ids| ids.unwrap_or_default())
}

fn update_index(v: &SqliteVault, source: &str, id: &str, insert: bool) -> anyhow::Result<()> {
    let mut ids = source_marks(v, source)?;
    ids.retain(|known| known != id);
    if insert {
        anyhow::ensure!(ids.len() < PER_SOURCE, "review_memory_full");
        ids.push(id.to_owned());
    }
    if ids.is_empty() {
        v.delete_app_record(&source_index(source))?;
    } else {
        v.put_app_record(
            &source_index(source),
            SOURCE_INDEX,
            &serde_json::to_vec(&ids)?,
        )?;
    }
    Ok(())
}

/// Bind to the actual provider route (not just the local policy). The URL is
/// hashed inside the user's vault; it is never persisted in a memory receipt.
fn destination_key(
    v: &SqliteVault,
    protocol: &str,
    provider: Option<&str>,
    url: &str,
    model: &str,
) -> String {
    v.review_conflict_fingerprint(&["destination", protocol, provider.unwrap_or(""), url, model])
}

// The unchanged winner is necessary, but not sufficient: edits in any scope or
// in the active masking/learning policy conservatively invalidate remembered decisions.
fn policy(st: &Shared, sets: &[RuleSet]) -> String {
    let mut document = json!([
        st.owner(),
        st.cfg.scope,
        st.engine().policy(),
        st.learning.snapshot().revision,
        crate::stop_phrases::revision(st),
        sets.iter().map(|s| (s.scope, &s.file)).collect::<Vec<_>>(),
    ]);
    // JSON uses preserve_order in the proxy. Policy contains HashMaps;
    // their iteration order must not affect an otherwise identical restart.
    document.sort_all_objects();
    document.to_string()
}
fn policy_stamp(v: &SqliteVault, policy: &str) -> String {
    v.review_conflict_fingerprint(&["policy", policy])
}

fn ticket(
    v: &SqliteVault,
    item: &Value,
    attempt: &Attempt,
    winner: &RuleRef,
    policy: &str,
) -> String {
    v.review_conflict_fingerprint(&[
        "resolve",
        &excerpt_signature(item),
        &json!(attempt).to_string(),
        &json!(winner).to_string(),
        policy,
        &risk(v, item),
        &json!([
            item["origin"],
            item["source_type"],
            item["event_id"],
            item["review_ingress"],
            super::paths::scope(item),
            protectable(item),
        ])
        .to_string(),
    ])
}

fn protectable(item: &Value) -> bool {
    item["protected"] == true || item["kind"] == "SECRET"
}

fn scoped_exact(attempt: &Attempt, piece: &Excerpt<'_>, id: String) -> Option<Rule> {
    // A conventional DOM rule has suffix semantics, and a path directory
    // would affect siblings. Do not silently translate this action to them.
    (piece.kind == attempt.kind
        && piece.kind != "DOM"
        && !kaponir_core::kinds::type_conflict(piece.kind, piece.value))
    .then(|| Rule {
        id,
        kind: piece.kind.to_owned(),
        value: Some(piece.value.to_owned()),
        case_sensitive: true,
        action: RuleAction::Mask,
        category: kaponir_core::discover::profile_categories()
            .get(piece.kind)
            .copied(),
        note: "kaponir conflict review".into(),
        ..Default::default()
    })
}

fn with_candidate(mut sets: Vec<RuleSet>, scope: Scope, rule: Rule) -> Vec<RuleSet> {
    if let Some(set) = sets.iter_mut().find(|s| s.scope == scope) {
        set.file.rules.push(rule);
    } else {
        sets.push(RuleSet {
            scope,
            location: String::new(),
            file: kaponir_core::rules::RuleFile {
                rules: vec![rule],
                ..Default::default()
            },
        });
    }
    sets
}

/// An existing error is still a 400 and remains visible unless the operator
/// explicitly saved the same conflict and this particular ingress was proved masked.
pub(super) fn conflict(
    st: &Shared,
    item: &Value,
    action: &str,
    kind: &str,
    scope: Scope,
) -> anyhow::Result<(bool, Value)> {
    let mut details = super::action_conflict_details(&item["document_rule"], action);
    let Some((piece, attempt, winner)) = Excerpt::from_item(item)
        .zip(Attempt::new(action, kind, scope))
        .zip(RuleRef::read(&item["document_rule"]))
        .map(|((piece, attempt), winner)| (piece, attempt, winner))
    else {
        return Ok((false, details));
    };
    let Some(ctl) = st.control.as_deref() else {
        return Ok((false, details));
    };
    let sets = ctl.rules()?;
    let config = policy(st, &sets);
    let delivered = item["event_id"].as_u64().and_then(|id| {
        st.traffic
            .event_by_id(id)
            .filter(|e| e.sent && e.outcome == "ok")
            .map(|e| Delivery {
                event: id,
                started: e.started_at_ms,
            })
    });
    let (resolved, token) = st.with_vault(|_, v| {
        let stamp = policy_stamp(v, &config);
        let a = ticket(v, item, &attempt, &winner, &stamp);
        if !st.review_memory_enabled.load(Relaxed)
            || item["origin"] != "learning"
            || item["source_type"] != "session"
            || item_ingress(item).is_none()
            || item["validation_reason"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
            || item["categorization_state"] == "failed"
        {
            return Ok((false, a));
        }
        let Some(mark) = get(v, &mark_id(v, st.owner(), item, &piece))? else {
            return Ok((false, a));
        };
        let confirmed = delivered
            .zip(mark.last)
            .is_some_and(|(event, ack)| event == ack && ack.started > mark.created);
        Ok((
            confirmed
                && mark.policy == stamp
                && mark.rule == rule_key(v, &winner)
                && mark.action == Action::Mask
                && mark.kind == piece.kind
                && mark.risk == risk(v, item)
                && mark.attempt == attempt
                && mark.origin == "learning"
                && mark.source == "session"
                && mark.finding_scope == super::paths::scope(item)
                && mark.protected == protectable(item),
            a,
        ))
    })?;
    details["resolution"] = json!({
        "ticket":token, "attempt":attempt,
        "can_mask":winner.action == Action::Mask || scoped_exact(&attempt, &piece, String::new()).is_some(),
        "domain":piece.kind == "DOM",
        "kind":winner.kind
    });
    Ok((resolved, details))
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Choice {
    Mask,
    KeepCurrent,
}
#[derive(Deserialize)]
pub(super) struct Resolve {
    ticket: String,
    attempt: Attempt,
    choice: Choice,
    #[serde(default)]
    remember: bool,
}
pub(super) async fn resolve(
    State(st): State<Shared>,
    headers: HeaderMap,
    Path((origin, id)): Path<(String, String)>,
    Json(req): Json<Resolve>,
) -> ResultJson {
    authorized(&st, &headers, true)?;
    let ctl = st.control.as_deref().ok_or_else(|| bad("read_only"))?;
    let _guard = st.rule_changes.lock().await;
    let item = operator_action_item(&st, &origin, &id)
        .map_err(internal)?
        .ok_or_else(|| bad("entry_not_found"))?;
    let piece = Excerpt::from_item(&item).ok_or_else(|| bad("review_stale"))?;
    let mut winner = RuleRef::read(&item["document_rule"]).ok_or_else(|| bad("review_stale"))?;
    if winner.action == req.attempt.action || !valid_kind(&req.attempt.kind) {
        return Err(bad("review_stale"));
    }
    let sets = ctl.rules().map_err(internal)?;
    let active = ActiveRules::new(sets.clone()).map_err(internal)?;
    if piece
        .covering(&active, protectable(&item))
        .and_then(RuleRef::matched)
        != Some(winner.clone())
    {
        return Err(error(StatusCode::CONFLICT, "review_stale"));
    }
    let config = policy(&st, &sets);
    let (id, original_stamp) = st
        .with_vault(|_, v| {
            let revision = policy_stamp(v, &config);
            anyhow::ensure!(
                req.ticket == ticket(v, &item, &req.attempt, &winner, &revision),
                "review_stale"
            );
            let id = mark_id(v, st.owner(), &item, &piece);
            if req.remember && get(v, &id)?.is_none() {
                anyhow::ensure!(v.app_record_count(RECORD)? < LIMIT, "review_memory_full");
            }
            Ok((id, revision))
        })
        .map_err(|e| match e.to_string().as_str() {
            "review_stale" => error(StatusCode::CONFLICT, "review_stale"),
            "review_memory_full" => bad("review_memory_full"),
            _ => internal(e),
        })?;

    let ingress = item_ingress(&item);
    let ingress_event = item["event_id"].as_u64().and_then(|id| {
        st.traffic
            .event_by_id(id)
            .filter(|event| event.sent && event.outcome == "ok" && event.attempts.len() == 1)
    });

    let mut created_rule = false;
    if matches!(req.choice, Choice::Mask) && winner.action != Action::Mask {
        if req.attempt.action != Action::Mask {
            return Err(bad("review_stale"));
        }
        let rule_id = format!("review-mask-{}", random_id().map_err(internal)?);
        let rule = scoped_exact(&req.attempt, &piece, rule_id.clone())
            .ok_or_else(|| bad("review_mask_edit_rule"))?;
        let proposed = ActiveRules::new(with_candidate(sets, req.attempt.scope, rule.clone()))
            .map_err(internal)?;
        let planned = piece
            .covering(&proposed, protectable(&item))
            .and_then(RuleRef::matched);
        if planned.is_none_or(|r| {
            r.id != rule_id || r.scope != req.attempt.scope || r.action != Action::Mask
        }) {
            return Err(error(StatusCode::CONFLICT, "review_mask_edit_rule"));
        }

        // This creates an ordinary exact scoped rule. It never edits, removes or
        // disables the current KEEP. Ambiguous precedence was rejected before writing.
        st.add_rule_locked(req.attempt.scope, rule)
            .map_err(internal)?;
        winner = piece
            .covering(
                super::active_rules(&st).map_err(internal)?.as_ref(),
                protectable(&item),
            )
            .and_then(RuleRef::matched)
            .filter(|r| r.id == rule_id && r.scope == req.attempt.scope && r.action == Action::Mask)
            .ok_or_else(|| error(StatusCode::INTERNAL_SERVER_ERROR, "review_mask_unconfirmed"))?;
        created_rule = true;
    }

    // A mask may have been installed already. Never return a generic error that
    // invites retrying the rule installation when only the receipt failed.
    let remembered = req.remember
        && (|| -> anyhow::Result<()> {
            let mark_policy = if created_rule {
                Some(policy(&st, &ctl.rules()?))
            } else {
                None
            };
            st.with_vault(|_, v| {
                let policy = mark_policy
                    .as_ref()
                    .map_or(original_stamp, |s| policy_stamp(v, s));
                let rule = rule_key(v, &winner);
                let risk = risk(v, &item);
                let destination = ingress_event.as_ref().and_then(|e| {
                    Some(destination_key(
                        v,
                        &e.provider,
                        e.connection_id.as_deref(),
                        e.upstream_url.as_deref()?,
                        e.model.as_deref()?,
                    ))
                });
                if get(v, &id)?.is_some_and(|m| {
                    m.policy == policy
                        && m.rule == rule
                        && m.attempt == req.attempt
                        && m.risk == risk
                        && m.finding_scope == super::paths::scope(&item)
                        && m.protected == protectable(&item)
                        && m.ingress == ingress
                        && m.destination == destination
                }) {
                    return Ok(());
                }
                v.transaction(|| -> anyhow::Result<_> {
                    if let Some(ingress) = &ingress {
                        update_index(v, &ingress.source, &id, true)?;
                    }
                    put(
                        v,
                        &id,
                        &Mark {
                            version: random_id()?,
                            created: now_ms(),
                            finding_key: item["key"].as_str().unwrap_or_default().into(),
                            policy,
                            rule,
                            kind: winner.kind.clone(),
                            scope: winner.scope,
                            action: winner.action,
                            risk,
                            attempt: req.attempt,
                            origin: origin.clone(),
                            source: item["source_type"].as_str().unwrap_or("unverified").into(),
                            finding_scope: super::paths::scope(&item),
                            protected: protectable(&item),
                            ingress,
                            destination,
                            confirmed: 0,
                            last: None,
                        },
                    )
                })
            })
        })()
        .is_ok();
    if remembered {
        st.review_memory_enabled.store(true, Relaxed);
    }
    Ok(Json(json!({
        "ok":true, "action":winner.action, "scope":winner.scope, "kind":winner.kind,
        "created_rule":created_rule, "remembered":remembered, "remember_error":req.remember && !remembered,
    })))
}

pub(super) async fn list(State(st): State<Shared>, headers: HeaderMap) -> ResultJson {
    authorized(&st, &headers, true)?;
    let _guard = st.rule_changes.lock().await;
    let Some(ctl) = st.control.as_deref() else {
        return Ok(Json(json!({"items":[]})));
    };
    let config = policy(&st, &ctl.rules().map_err(internal)?);
    let rows = st
        .with_vault(|_, v| {
            let stamp = policy_stamp(v, &config);
            v.app_records(RECORD, LIMIT)?
                .into_iter()
                .map(|(key, bytes)| {
                    let mark: Mark = serde_json::from_slice(&bytes)?;
                    Ok(json!({
                        "id":key.strip_prefix(&format!("{RECORD}:")).unwrap_or_default(),
                        "version":mark.version, "kind":mark.kind, "scope":mark.scope,
                        "action":mark.action, "created":mark.created, "finding_key":mark.finding_key,
                        "protected_repeats":mark.confirmed, "current":mark.policy == stamp,
                    }))
                })
                .collect::<anyhow::Result<Vec<_>>>()
        })
        .map_err(internal)?;
    Ok(Json(json!({"items":rows})))
}

#[derive(Deserialize)]
pub(super) struct Forget {
    version: String,
}
pub(super) async fn forget(
    State(st): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<Forget>,
) -> ResultJson {
    authorized(&st, &headers, true)?;
    if st.control.is_none() {
        return Err(bad("read_only"));
    }
    if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad("entry_not_found"));
    }
    let _guard = st.rule_changes.lock().await;
    let deleted = st
        .with_vault(|_, v| {
            let Some(mark) = get(v, &id)? else {
                return Ok(false);
            };
            if mark.version != req.version {
                return Ok(false);
            }
            v.transaction(|| -> anyhow::Result<_> {
                if let Some(ingress) = &mark.ingress {
                    update_index(v, &ingress.source, &id, false)?;
                }
                v.delete_app_record(&key(&id))?;
                Ok(())
            })?;
            st.review_memory_enabled
                .store(v.app_record_count(RECORD)? > 0, Relaxed);
            Ok(true)
        })
        .map_err(internal)?;
    if !deleted {
        return Err(error(StatusCode::CONFLICT, "review_stale"));
    }
    Ok(Json(json!({"ok":true})))
}

/// Only a plain single user message with no other text-bearing fields is
/// supported for a receipt. Everything else continues through the normal
/// gateway and review flow without a claim about its protection.
pub(crate) fn plain_user(body: &Value) -> Option<&str> {
    let fields = body.as_object()?;
    if fields.iter().any(|(k, v)| match k.as_str() {
        "model" => !v.is_string(),
        "messages" => false,
        "stream" => v.as_bool() != Some(false),
        "max_tokens"
        | "max_completion_tokens"
        | "temperature"
        | "top_p"
        | "presence_penalty"
        | "frequency_penalty"
        | "seed"
        | "n" => !v.is_number(),
        _ => true,
    }) {
        return None;
    }
    single_user(body)
}

fn single_user(body: &Value) -> Option<&str> {
    let [message] = body["messages"].as_array()?.as_slice() else {
        return None;
    };
    if message["role"] != "user" || message.as_object()?.len() != 2 {
        return None;
    }
    body["messages"][0]["content"]
        .as_str()
        .filter(|s| s.len() <= MAX_TEXT)
}

/// Stored with the existing bounded traffic event. No texts, rules, URL or
/// destination appear here. A provisional row is not proof of sending anything.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Observation {
    pub(crate) id: String,
    version: String,
    pub(crate) kind: String,
    pub(crate) scope: Scope,
    pub(crate) confirmed: bool,
    #[serde(default)]
    anchor: String,
    #[serde(default)]
    risk: String,
    #[serde(default)]
    finding_scope: Option<Scope>,
    #[serde(default)]
    protected: bool,
}

/// Copied only from the particular completed event to its own present finding.
/// This encrypted metadata is independent of ongoing analyzer or policy actions.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct FindingEvidence {
    event_id: u64,
    observation_id: String,
    version: String,
    matching_mask: bool,
    risk: String,
    kind: String,
    scope: Option<Scope>,
    protected: bool,
}

pub(crate) fn finding_evidence(
    event_id: u64,
    observations: &[Observation],
    ingress: &Ingress,
) -> Option<FindingEvidence> {
    if ingress.anchor.is_empty() {
        return None;
    }
    let mut matching = observations
        .iter()
        .filter(|row| row.anchor == ingress.anchor);
    let row = matching.next()?;
    let one = matching.next().is_none();
    Some(FindingEvidence {
        event_id,
        observation_id: row.id.clone(),
        version: row.version.clone(),
        scope: row.finding_scope,
        protected: row.protected,
        risk: row.risk.clone(),
        kind: row.kind.clone(),
        matching_mask: one && row.confirmed && row.id == ingress.excerpt,
    })
}

/// Called from the learning write under rule_changes. A delayed analyzer
/// cannot adopt consent from an event that predates a forget or policy edit.
pub(crate) fn seal_finding(
    st: &Shared,
    v: &SqliteVault,
    event: u64,
    ingress: &Ingress,
) -> Option<FindingEvidence> {
    let mut evidence = st.traffic.finding_review_evidence(event, ingress)?;
    if evidence.matching_mask {
        evidence.matching_mask = (|| -> anyhow::Result<bool> {
            let Some(mark) = get(v, &evidence.observation_id)? else {
                return Ok(false);
            };
            let Some(ctl) = st.control.as_deref() else {
                return Ok(false);
            };
            Ok(mark.version == evidence.version
                && mark.policy == policy_stamp(v, &policy(st, &ctl.rules()?)))
        })()
        .unwrap_or(false);
    }
    Some(evidence)
}

fn reviewable(item: &Value) -> bool {
    item["state"] == "pending" || item["state"] == "conflict" && item["reason"] == "existing_rule"
}

pub(crate) fn observes_finding(item: &Value) -> bool {
    item["origin"] == "learning"
        && item["source_type"] == "session"
        && item["review_evidence"].is_object()
        && reviewable(item)
}

impl FindingEvidence {
    fn confirmed(&self, item: &Value, protected: bool, risk: &str) -> bool {
        self.matching_mask
            && item["kind"] == self.kind
            && self.scope == Some(super::paths::scope(item))
            && self.protected == protected
            && !matches!(
                item["reason"].as_str(),
                Some("analysis_partial" | "interrupted_application")
            )
            && item["categorization_state"] != "failed"
            && item["validation_reason"].as_str().is_none_or(str::is_empty)
            && self.risk == risk
    }

    /// The legacy per-entry endpoint checks the same encrypted event and risk
    /// as the panel. Keep the persisted wire format for existing risk hashes.
    pub(crate) fn requires_inspection(
        &self,
        st: &crate::State,
        entry: &crate::learning::Entry,
    ) -> anyhow::Result<bool> {
        let record = serde_json::to_value(entry)?;
        let (session, event) = super::learning_source(&record);
        if !session || event != Some(self.event_id) || !reviewable(&record) {
            return Ok(false);
        }
        let protected = record["kind"] == "SECRET";
        let key = format!("learning:{}", record["id"].as_str().unwrap_or_default());
        let source = super::ProposalSource {
            fields: &record,
            learning: true,
            key: &json!(key),
            fingerprint: super::fingerprint_fields(&record, &record["quote"], &json!(protected)),
            prefix: super::paths::account_directory(&record),
        };
        st.with_vault(|_, v| {
            let load = |prefix: &str| -> anyhow::Result<Option<Value>> {
                v.app_record(&format!("{prefix}:{key}"))?
                    .map(|data| Ok(serde_json::from_slice(&data)?))
                    .transpose()
            };
            let (rec, proposal) = source.resolve(
                st.learning.snapshot().revision,
                load("review-rec")?,
                load("review-declined")?,
            );
            let risk = risk_fields(
                v,
                &record,
                &rec.unwrap_or_default(),
                &proposal.unwrap_or_default(),
            );
            Ok(!self.confirmed(&record, protected, &risk))
        })
    }
}

pub(super) fn project_finding(v: &SqliteVault, item: &mut Value) -> anyhow::Result<()> {
    let proof: FindingEvidence = serde_json::from_value(item["review_evidence"].clone())?;
    if item["event_id"] != proof.event_id {
        return Ok(());
    }
    let confirmed = proof.confirmed(item, protectable(item), &risk(v, item));
    if confirmed {
        item["state"] = json!("remembered_conflict");
        item["repeat_review"] = json!("same_mask");
    } else {
        // Legacy rule coverage is retrospective; this particular fresh event did
        // not prove the remembered decision or its risk changed after analysis.
        item["state"] = json!("pending");
        item["repeat_review"] = json!("requires_review");
    }
    Ok(())
}

pub(super) fn projected_receipt(item: &Value) -> Option<(u64, String)> {
    item["repeat_review"].as_str()?;
    let proof: FindingEvidence = serde_json::from_value(item["review_evidence"].clone()).ok()?;
    Some((proof.event_id, proof.observation_id))
}

pub(crate) struct Capture {
    engine: Arc<Engine>,
    user: String,
    source: String,
    plain: bool,
}

pub(crate) fn capture(st: &Shared, input: &Value, span: &crate::traffic::Span) -> Option<Capture> {
    if !st.review_memory_enabled.load(Relaxed) {
        return None;
    }
    let user = single_user(input)?;
    let (source, observations) = st
        .with_vault(|_, v| {
            let source = source_key(v, st.owner(), user);
            let mut rows = Vec::new();
            for id in source_marks(v, &source)?.into_iter().take(PER_SOURCE) {
                if let Some(mark) = get(v, &id)?
                    && mark.ingress.as_ref().is_some_and(|i| i.source == source)
                    && span.started_at_ms > mark.created
                {
                    rows.push(Observation {
                        id,
                        version: mark.version,
                        kind: mark.kind,
                        scope: mark.scope,
                        confirmed: false,
                        anchor: mark
                            .ingress
                            .as_ref()
                            .map(|i| i.anchor.clone())
                            .unwrap_or_default(),
                        risk: mark.risk,
                        finding_scope: Some(mark.finding_scope),
                        protected: mark.protected,
                    });
                }
            }
            Ok((source, rows))
        })
        .ok()?;
    if observations.is_empty() {
        return None;
    }
    *span
        .review_memory
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = observations;
    Some(Capture {
        engine: st.engine(),
        user: user.into(),
        source,
        plain: plain_user(input).is_some(),
    })
}

/// Called only when a provider acknowledged the exact serialized body. Check
/// the actual matched occurrence, rule, policy and provider; never infer
/// protection from the current rule over an older captured value.
pub(crate) fn confirmed(
    st: &Shared,
    capture: Capture,
    outbound: &Value,
    usage: &Usage,
    span: &crate::traffic::Span,
) {
    if !capture.plain
        || span
            .attempts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
            != 1
    {
        // All fallback attempts share the masked bytes, but sending to an
        // additional provider is not the destination the operator remembered.
        return;
    }
    let Some(text) = plain_user(outbound) else {
        return;
    };
    let [replacement] = usage.masked_items.as_slice() else {
        return;
    };
    if usage.contains_rsa
        || usage.replacements + usage.cached_replacements != 1
        || replacement.token.is_empty()
        || replacement.verdict != "mask"
    {
        return;
    }
    let Some(Origin::Rule { scope, id, .. }) = replacement.origin.as_ref() else {
        return;
    };
    let Some(piece) = Excerpt::find(&replacement.original, &capture.user, &replacement.kind) else {
        return;
    };
    let [a, b] = piece.span;
    let expected = format!(
        "{}{}{}",
        &piece.text[..a],
        replacement.token,
        &piece.text[b..]
    );
    let Some(model) = outbound["model"]
        .as_str()
        .filter(|m| !m.contains(piece.value))
    else {
        return;
    };
    if text != expected || text.contains(piece.value) {
        return;
    }
    let Ok(_rule_guard) = st.rule_changes.try_lock() else {
        return;
    };
    if !Arc::ptr_eq(&capture.engine, &st.engine()) {
        return;
    }
    let route = span
        .upstream_url
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let Some(route) = route else { return };
    let provider = span
        .connection_id
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let result = (|| -> anyhow::Result<Option<(String, String)>> {
        let Some(ctl) = st.control.as_deref() else {
            return Ok(None);
        };
        let config = policy(st, &ctl.rules()?);
        st.with_vault(|_, v| {
            let key = piece.id(v, st.owner());
            let Some(mark) = get(v, &key)? else {
                return Ok(None);
            };
            let winner = RuleRef {
                id: id.clone(),
                scope: *scope,
                kind: piece.kind.into(),
                action: Action::Mask,
            };
            Ok((mark.scope == *scope
                && mark.action == Action::Mask
                && mark.protected == replacement.protected
                && span.started_at_ms > mark.created
                && mark
                    .ingress
                    .as_ref()
                    .is_some_and(|i| i.source == capture.source)
                && mark.destination.as_deref()
                    == Some(
                        destination_key(v, "openai", provider.as_deref(), &route, model).as_str(),
                    )
                && mark.policy == policy_stamp(v, &config)
                && mark.rule == rule_key(v, &winner))
            .then_some((key, mark.version)))
        })
    })();
    if let Ok(Some((id, version))) = result {
        let mut rows = span
            .review_memory
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(row) = rows
            .iter_mut()
            .find(|row| row.id == id && row.version == version)
        {
            row.confirmed = true;
        }
    }
}

pub(crate) fn record_deliveries(
    v: &SqliteVault,
    event: &crate::traffic::Event,
) -> anyhow::Result<()> {
    for row in event.review_memory.iter().filter(|row| row.confirmed) {
        let Some(mut mark) = get(v, &row.id)? else {
            continue;
        };
        if row.version != mark.version {
            continue;
        }
        mark.confirmed = mark.confirmed.saturating_add(1);
        let delivery = Delivery {
            event: event.id,
            started: event.started_at_ms,
        };
        if mark
            .last
            .is_none_or(|d| (d.started, d.event) < (delivery.started, delivery.event))
        {
            mark.last = Some(delivery);
        }
        put(v, &row.id, &mark)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_proven_ingress_can_share_the_wire_fingerprint() {
        let v = SqliteVault::open_in_memory(&[53; 32]).unwrap();
        let text = "Internal item MockValue.";
        let piece = Excerpt::find("MockValue", text, "PROJ").unwrap();
        let proven = piece.id(&v, "local");
        let legacy = mark_id(&v, "local", &Value::Null, &piece);
        assert_ne!(proven, legacy);
        assert_ne!(
            proven,
            Excerpt::find("mockvalue", "Internal item mockvalue.", "PROJ")
                .unwrap()
                .id(&v, "local")
        );
        assert_ne!(proven, piece.id(&v, "other"));
        assert_eq!(
            mark_id(
                &v,
                "local",
                &json!({
                    "review_ingress":ingress(&v, "local", "MockValue", text, "PROJ", piece.span[0])
                }),
                &piece
            ),
            proven
        );
        assert!(Excerpt::find("aba", "ababa", "PROJ").is_none());
    }

    #[test]
    fn same_inn_digits_in_a_timestamp_are_not_the_same_anchored_repeat() {
        let v = SqliteVault::open_in_memory(&[53; 32]).unwrap();
        let value = "1672531205";
        let inn = r#"{"inn":1672531205}"#;
        let timestamp = r#"{"created":1672531205}"#;
        let both = r#"{"created":1672531205,"inn":1672531205}"#;
        let tag = |source: &str| {
            ingress(
                &v,
                "local",
                value,
                source,
                "INN",
                source.find(value).unwrap(),
            )
        };
        let identifier = tag(inn).unwrap();
        let epoch = tag(timestamp).unwrap();
        assert_ne!(identifier.anchor, epoch.anchor);
        assert_ne!(identifier.source, epoch.source);
        assert!(
            tag(both).is_none(),
            "identical unrelated text spans cannot be coalesced"
        );
    }

    #[test]
    fn ticket_pins_material_changes_but_not_confidence() {
        let v = SqliteVault::open_in_memory(&[53; 32]).unwrap();
        let winner = RuleRef {
            id: "fixture-rule".into(),
            kind: "PROJ".into(),
            scope: Scope::Team,
            action: Action::Mask,
        };
        let attempt = Attempt::new("keep", "PROJ", Scope::Team).unwrap();
        let base = json!({
            "key":"learning:example", "origin":"learning", "source_type":"session",
            "value":"MockValue", "context":"Internal MockValue", "context_span":[9,18],
            "scope":"team", "kind":"PROJ", "confidence":0.60
        });
        let sign = |i: &Value| ticket(&v, i, &attempt, &winner, "same-policy");
        let expected = sign(&base);
        let mut item = base.clone();
        item["confidence"] = json!(0.70);
        assert_eq!(sign(&item), expected);
        item["recommendation"] = json!({"action":"mask", "kind":"PROJ", "scope":"team", "state":"succeeded", "confidence":0.6});
        let advised = sign(&item);
        item["recommendation"]["confidence"] = json!(0.7);
        assert_eq!(sign(&item), advised);
        item["recommendation"]["scope"] = json!("global");
        assert_ne!(sign(&item), advised);
        item["recommendation"]["scope"] = json!("team");
        item["recommendation"]["state"] = json!("stale");
        assert_ne!(sign(&item), advised);
        for (field, value) in [
            ("scope", json!("personal")),
            ("kind", json!("CUSTOM")),
            ("protected", json!(true)),
            ("recommendation", json!({"action":"keep"})),
            ("review_ingress", json!("different")),
            ("event_id", json!(17)),
        ] {
            let mut changed = base.clone();
            changed[field] = value;
            assert_ne!(sign(&changed), expected, "{field}");
        }
    }

    #[tokio::test]
    async fn fresh_repeat_findings_use_actual_event_and_current_risk_in_the_normal_queue() {
        use crate::{ProxyConfig, State, traffic::Span};
        use kaponir_core::rules::RuleFile;

        fn rules() -> Vec<RuleSet> {
            vec![RuleSet {
                scope: Scope::Team,
                location: "fixture".into(),
                file: RuleFile {
                    rules: vec![Rule {
                        id: "same-mask".into(),
                        kind: "PROJ".into(),
                        value: Some("CedarQueueFixture".into()),
                        action: RuleAction::Mask,
                        case_sensitive: true,
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            }]
        }
        struct FixtureRules;
        impl crate::RuleReader for FixtureRules {
            fn rules(&self) -> anyhow::Result<Vec<RuleSet>> {
                Ok(rules())
            }
        }

        impl crate::DecisionStore for FixtureRules {
            fn prepare_decision<'a>(
                &'a self,
                scope: kaponir_core::Scope,
                revision: Option<&'a str>,
                change: crate::RuleChange<'a>,
            ) -> Result<crate::decisions::Prepared<'a>, crate::RuleEditError> {
                Ok(crate::decisions::Prepared::in_memory(
                    self, scope, revision, change,
                ))
            }
        }

        impl crate::RuleEditor for FixtureRules {
            fn add_rule(&self, _: Scope, _: Rule) -> anyhow::Result<()> {
                anyhow::bail!("read-only fixture")
            }
            fn remove_rule(&self, _: Scope, _: usize) -> anyhow::Result<Rule> {
                anyhow::bail!("read-only fixture")
            }
            fn set_corp_domains(&self, _: Scope, _: &[String]) -> anyhow::Result<()> {
                anyhow::bail!("read-only fixture")
            }
            fn build_engine(&self) -> anyhow::Result<Engine> {
                Ok(Engine::builder([53; 32]).build()?)
            }
        }

        impl crate::PackManager for FixtureRules {}

        impl crate::SettingsTransfer for FixtureRules {}

        impl crate::S1Settings for FixtureRules {}
        let v = SqliteVault::open_in_memory(&[53; 32]).unwrap();
        let st = Arc::new(
            State::new(
                Engine::builder([53; 32]).build().unwrap(),
                v,
                "local",
                ProxyConfig::default(),
            )
            .unwrap()
            .with_control(Box::new(FixtureRules)),
        );
        let text = "Internal project CedarQueueFixture.";
        let value = "CedarQueueFixture";
        let at = text.find(value).unwrap();
        // These are live records served by the normal router, which runs
        // retention cleanup on startup. A small ordinal is not an epoch clock.
        let fixture_time = now_ms();
        let base = json!({
            "id":"learning:entry:fixture", "job_id":"learning:job:question:fixture",
            "quote":text, "value":value, "context_span":[at,at+value.len()],
            "kind":"PROJ", "scope":"team", "state":"pending", "reason":"",
            "model":"fixture","classifier":"", "source":"fixture", "rule_id":"", "automatic":false,
            "created":fixture_time, "updated":fixture_time, "categorization_state":"disabled",
            "validation_reason":"", "proposed_kind":"PROJ","classification_proposed_kind":"",
            "confidence":0.60,
        });
        let (wire, stamp) = st
            .with_vault(|_, v| {
                Ok((
                    ingress(v, "local", value, text, "PROJ", at).unwrap(),
                    risk(v, &super::super::learning_item(base.clone())),
                ))
            })
            .unwrap();
        let old_mask = Observation {
            id: wire.excerpt.clone(),
            version: "fixture".into(),
            kind: "PROJ".into(),
            scope: Scope::Team,
            confirmed: true,
            anchor: wire.anchor.clone(),
            risk: stamp,
            finding_scope: Some(Scope::Team),
            protected: false,
        };
        let emit = |observation: Option<Observation>, status| {
            let span = Span::new(st.traffic.clone(), "openai");
            let id = span.id;
            *span.review_memory.lock().unwrap() = observation.into_iter().collect();
            span.status.store(status, Relaxed);
            span.sent.store(true, Relaxed);
            span.finish();
            drop(span);
            id
        };
        let prior = emit(None, 200);
        let safe = emit(Some(old_mask.clone()), 200);
        let unknown = emit(Some(old_mask.clone()), 503);
        let mut raw = old_mask.clone();
        raw.confirmed = false;
        let raw = emit(Some(raw), 200);
        let changed = emit(Some(old_mask), 200);
        assert!(prior < safe && safe < unknown && unknown < raw && raw < changed);
        st.with_vault(|_, v| {
            let other = ingress(
                v,
                "local",
                value,
                "An unrelated CedarQueueFixture input.",
                "PROJ",
                13,
            )
            .unwrap();
            assert!(st.traffic.finding_review_evidence(safe, &other).is_none());
            assert!(
                !seal_finding(&st, v, safe, &wire).unwrap().matching_mask,
                "completed egress cannot adopt consent revoked before the finding was written"
            );
            put(
                v,
                &wire.excerpt,
                &Mark {
                    version: "fixture".into(),
                    created: 0,
                    finding_key: "synthetic".into(),
                    policy: policy_stamp(v, &policy(&st, &rules())),
                    rule: rule_key(
                        v,
                        &RuleRef {
                            id: "same-mask".into(),
                            kind: "PROJ".into(),
                            scope: Scope::Team,
                            action: Action::Mask,
                        },
                    ),
                    action: Action::Mask,
                    kind: "PROJ".into(),
                    scope: Scope::Team,
                    risk: risk(v, &super::super::learning_item(base.clone())),
                    attempt: Attempt::new("keep", "PROJ", Scope::Team).unwrap(),
                    origin: "learning".into(),
                    source: "session".into(),
                    finding_scope: Scope::Team,
                    protected: false,
                    ingress: Some(wire.clone()),
                    destination: None,
                    confirmed: 0,
                    last: None,
                },
            )?;
            for (suffix, event, scope) in [
                ("prior", prior, "team"),
                ("safe", safe, "team"),
                ("raw", raw, "team"),
                ("unknown", unknown, "team"),
                ("changed", changed, "personal"),
            ] {
                let mut row = base.clone();
                let id = format!("learning:entry:{suffix}");
                row["id"] = json!(id);
                row["event_id"] = json!(event);
                row["updated"] = json!(fixture_time.saturating_add(event));
                row["scope"] = json!(scope);
                row["confidence"] = json!(0.7);
                row["review_evidence"] = json!(seal_finding(&st, v, event, &wire));
                v.put_app_record(&id, "learning-entry-pending", &serde_json::to_vec(&row)?)?;
            }
            Ok(())
        })
        .unwrap();

        let inspect = |state: &crate::State, suffix: &str| {
            let data = state
                .with_vault(|_, v| Ok(v.app_record(&format!("learning:entry:{suffix}"))?.unwrap()))
                .unwrap();
            let row: Value = serde_json::from_slice(&data).unwrap();
            let proof: FindingEvidence =
                serde_json::from_value(row["review_evidence"].clone()).unwrap();
            proof
                .requires_inspection(state, &serde_json::from_slice(&data).unwrap())
                .unwrap()
        };
        assert!(!inspect(&st, "safe"));
        for suffix in ["raw", "unknown", "changed"] {
            assert!(inspect(&st, suffix), "{suffix}");
        }
        let endpoint = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/api/v1/ui/review", endpoint.local_addr().unwrap());
        let stored = st.clone();
        let server =
            tokio::spawn(async move { axum::serve(endpoint, crate::router(st)).await.unwrap() });
        let client = reqwest::Client::new();
        let get = |status| {
            let req = client.get(format!("{url}?status={status}"));
            async move {
                req.send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap()
                    .json::<Value>()
                    .await
                    .unwrap()
            }
        };
        let history = get("history").await;
        let pending = get("pending").await;
        let row = |view_name: &str, view: &Value, id: u64| {
            let items = view["items"].as_array().expect("review items array");
            items.iter().find(|item| item["event_id"] == id).cloned().unwrap_or_else(|| {
                let returned: Vec<_> = items.iter().map(|item|
                    (item["event_id"].as_u64(), item["state"].as_str())).collect();
                panic!("event {id} absent from {view_name}; returned event/state pairs: {returned:?}");
            })
        };
        assert_eq!(
            row("history", &history, safe)["state"],
            "remembered_conflict"
        );
        assert_eq!(
            row("history", &history, prior)["state"],
            "covered",
            "old occurrence was not reclassified as remembered"
        );
        assert_eq!(
            row("pending", &pending, changed)["state"],
            "pending",
            "changed scope remains a real finding"
        );
        assert_eq!(
            row("pending", &pending, raw)["state"],
            "pending",
            "raw occurrence masked by legacy coverage only"
        );
        assert!(
            row("pending", &pending, raw)["occurrence_keys"]
                .as_array()
                .unwrap()
                .iter()
                .any(|key| key == "learning:learning:entry:unknown"),
            "{pending}"
        );
        assert!(
            history["conflict_activity"]
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r["event_id"] != safe)
        );
        assert!(
            pending["conflict_activity"]
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r["event_id"] != raw)
        );
        assert!(
            !history.to_string().contains("review_evidence")
                && !pending.to_string().contains("review_evidence")
        );
        // Later categorization/review of the exact masked occurrence can
        // materially disagree even though the model's action stays "mask".
        let safe_key = "learning:learning:entry:safe";
        stored
            .with_vault(|_, v| {
                let safe =
                    super::super::raw_finding(v, "learning", "learning:entry:safe")?.unwrap();
                let revision = stored.learning.snapshot().revision;
                v.put_app_record(
                    &format!("review-rec:{safe_key}"),
                    "review-recommendation",
                    &serde_json::to_vec(
                        &json!({"state":"succeeded","action":"mask","kind":"CUSTOM",
                    "scope":"team","reason":"new_risk","confidence":0.70,"job_id":"fresh-review",
                    "revision":revision,"fingerprint":super::super::fingerprint(&safe)}),
                    )?,
                )?;
                Ok(())
            })
            .unwrap();
        assert!(inspect(&stored, "safe"));
        let changed_risk = client
            .get(format!("{url}?status=pending&keys={safe_key}"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(row("changed risk", &changed_risk, safe)["state"], "pending");
        assert_eq!(
            row("changed risk", &changed_risk, safe)["recommendation"]["kind"],
            "CUSTOM"
        );
        assert!(
            get("history").await["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item["event_id"] != safe)
        );
        let raw_row = row("pending", &pending, raw);
        let endpoint = format!("{url}/learning/{}", raw_row["id"].as_str().unwrap());
        let action = json!({"occurrences":raw_row["occurrence_keys"], "expected_excerpt":raw_row["excerpt_id"]});
        let refused = client
            .post(format!("{endpoint}/reject"))
            .json(&action)
            .send()
            .await
            .unwrap();
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            refused.json::<Value>().await.unwrap()["error"]["message"],
            "review_repeat_inspect"
        );
        // The new recommendation legitimately makes 'safe' the group
        // representative. Prove 'raw' is still a member, then check its own
        // row rather than requiring it to be the unscoped representative.
        let regrouped = get("pending").await;
        assert!(
            row("regrouped pending", &regrouped, safe)["occurrence_keys"]
                .as_array()
                .unwrap()
                .contains(&raw_row["key"]),
            "raw occurrence disappeared when another member entered the group"
        );
        let exact_raw = client
            .get(format!(
                "{url}?status=pending&keys=learning:learning:entry:raw"
            ))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(
            row("pending after close attempt", &exact_raw, raw)["state"],
            "pending"
        );
        let legacy = url.strip_suffix("/review").unwrap().to_owned() + "/learning/";
        for action in ["reject", "keep"] {
            let refused = client
                .post(format!(
                    "{legacy}{}/{action}",
                    raw_row["id"].as_str().unwrap()
                ))
                .json(&json!({}))
                .send()
                .await
                .unwrap();
            assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
            assert_eq!(
                refused.json::<Value>().await.unwrap()["error"]["message"],
                "review_repeat_inspect"
            );
        }
        // Batch close must not install the same global block through a
        // normal (case-variant) sibling in the operator's exact selection.
        let sibling_key = "learning:entry:bulk-sibling";
        stored
            .with_vault(|_, v| {
                let mut sibling = base.clone();
                sibling["id"] = json!(sibling_key);
                sibling["value"] = json!(value.to_lowercase());
                sibling["quote"] = json!(text.replace(value, &value.to_lowercase()));
                v.put_app_record(
                    sibling_key,
                    "learning-entry-pending",
                    &serde_json::to_vec(&sibling)?,
                )?;
                Ok(())
            })
            .unwrap();
        let batch = client
            .post(format!("{url}/skip"))
            .json(&json!({"keys":[raw_row["key"], format!("learning:{sibling_key}")]}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(batch["skipped"], 0);
        assert_eq!(batch["failures"].as_array().unwrap().len(), 2);
        assert!(
            batch["failures"]
                .as_array()
                .unwrap()
                .iter()
                .all(|f| f["error"] == "review_repeat_inspect")
        );
        assert!(
            !stored
                .with_vault(|_, v| crate::learning::rejected_value(v, value))
                .unwrap()
        );
        let deferred = client
            .post(format!("{endpoint}/defer"))
            .json(&action)
            .send()
            .await
            .unwrap();
        assert!(deferred.status().is_success(), "{:?}", deferred.status());
        let single = client
            .get(format!(
                "{url}?status=pending&keys=learning:learning:entry:raw"
            ))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert!(row("pending after defer", &single, raw)["deferred_at"].is_u64());
        server.abort();
    }
}
