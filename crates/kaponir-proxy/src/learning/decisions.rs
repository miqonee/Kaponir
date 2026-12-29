//! Apply and revoke learning rules and recover decisions interrupted by a restart.
use super::*;
use crate::rule_policy::coverage::{ActiveRules, Coverage, Occurrence, SourceKind};

impl Entry {
    fn coverage<'a>(&self, rules: &'a ActiveRules) -> Coverage<'a> {
        rules.assess(
            Occurrence {
                value: &self.value,
                kind: &self.kind,
                text: &self.quote,
                span: self.context_span,
                protected: self.kind == "SECRET",
                source: SourceKind::Learning,
            },
            self.state == "pending",
            self.review_evidence.is_some(),
        )
    }
}

pub(super) fn routes() -> Router<Shared> {
    Router::new().route("/api/v1/ui/learning/{id}/{action}", post(action))
}

pub(super) fn learning_rule(e: &Entry) -> Rule {
    let category = kaponir_core::discover::profile_categories()
        .get(e.kind.as_str())
        .copied();
    Rule {
        match_type: if e.kind == "EMAIL"
            && !e.value.starts_with('@')
            && kaponir_core::mail::selector(&e.value).is_some()
        {
            kaponir_core::rules::MatchType::Email
        } else {
            Default::default()
        },
        id: e.rule_id.clone(),
        action: RuleAction::Mask,
        kind: e.kind.clone(),
        value: Some(e.value.clone()),
        category,
        note: format!("kaponir learning: {}", e.id),
        ..Default::default()
    }
}

// Recovery and rollback must agree about ownership, including manual edits to
// the action or pattern. Older email decisions were stored as literal rules.
fn matches_learning_rule(e: &Entry, rule: &Rule) -> anyhow::Result<bool> {
    let mut expected = learning_rule(e);
    if e.kind == "EMAIL" && rule.match_type == kaponir_core::rules::MatchType::Literal {
        expected.match_type = rule.match_type;
    }
    expected.disabled = rule.disabled;
    Ok(serde_json::to_vec(rule)? == serde_json::to_vec(&expected)?)
}

// Callers hold State::rule_changes. A duplicate never acquires ownership of an existing domain.
fn change_domain(
    st: &State,
    scope: Scope,
    domain: &str,
    id: &str,
    add: bool,
) -> anyhow::Result<bool> {
    let ctl = st
        .control
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("read_only"))?;
    let Some((revision, corp)) = crate::rule_policy::domains::plan(ctl, scope, domain, id, add)?
    else {
        return Ok(false);
    };
    st.replace_engine(ctl.set_managed_domains(scope, &corp, &revision)?);
    Ok(true)
}

pub(super) fn apply_entry(st: &State, e: &mut Entry, automatic: bool) -> anyhow::Result<()> {
    let ctl = st
        .control
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("read_only"))?;
    let sets = ctl.rules()?;
    let mut own = false;
    let mut id_taken = false;
    for set in &sets {
        for rule in set.file.rules.iter().filter(|r| r.id == e.rule_id) {
            id_taken = true;
            if set.scope == e.scope && !rule.disabled && matches_learning_rule(e, rule)? {
                own = true;
            }
        }
    }
    if !own {
        let rules = ActiveRules::with_codec(sets, st.engine().codec())?;
        match e.coverage(&rules) {
            Coverage::Structural(_) => anyhow::bail!("review_stale"),
            Coverage::Matched(rule) => {
                // The other rule owns the decision. Never grant permission to undo it.
                if rule.action == RuleAction::Mask {
                    e.state = "pending".into();
                    e.reason.clear();
                } else {
                    e.state = "conflict".into();
                    e.reason = "existing_rule".into();
                }
                st.with_vault(|_, v| store_entry(v, e))?;
                return Ok(());
            }
            Coverage::Unmatched(_) => {
                if !automatic {
                    anyhow::bail!("rule_misses_occurrence");
                }
                e.reason = "rule_misses_occurrence".into();
                st.with_vault(|_, v| store_entry(v, e))?;
                return Ok(());
            }
            Coverage::None | Coverage::Published(_) => {}
        }
    }
    if !own && e.kind == "DOM" {
        let domain = kaponir_core::rules::domain_target(&e.value, &e.quote, e.context_span)
            .ok_or_else(|| anyhow::anyhow!("use_domain_rules"))?;
        e.domain = Some(domain.to_ascii_lowercase());
    }
    if !own && id_taken {
        e.rule_id = format!("learn-{}", crate::rule_policy::random_id()?);
    }
    let newly_applied = !own || e.state == "applying";
    e.automatic = automatic;
    e.state = "applying".into();
    e.updated = now_ms();
    st.with_vault(|_, v| store_entry(v, e))?;
    if let Some(domain) = &e.domain {
        if !change_domain(st, e.scope, domain, &e.rule_id, true)? {
            e.state = "pending".into();
            e.domain = None;
            st.with_vault(|_, v| store_entry(v, e))?;
            return Ok(());
        }
    } else if !own {
        st.add_rule_locked(e.scope, learning_rule(e))?;
    } else {
        // Recovery may have found a rule committed before an interruption.
        st.reload_rules(ctl.as_ref())?;
    }
    e.state = "active".into();
    e.reason.clear();
    e.updated = now_ms();
    st.with_vault(|_, v| {
        v.transaction(|| {
            store_entry(v, e)?;
            if newly_applied {
                count_applied_rule(v)?;
            }
            Ok(())
        })
    })
}
pub(super) fn disable_owned(st: &State, e: &Entry) -> anyhow::Result<()> {
    let ctl = st
        .control
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("read_only"))?;
    if let Some(domain) = &e.domain {
        change_domain(st, e.scope, domain, &e.rule_id, false)?;
        return Ok(());
    }
    for set in ctl.rules()? {
        if let Some(index) = set
            .file
            .rules
            .iter()
            .position(|r| r.id == e.rule_id && !r.disabled)
        {
            let rule = &set.file.rules[index];
            anyhow::ensure!(
                set.scope == e.scope && matches_learning_rule(e, rule)?,
                "rule_was_edited"
            );
            return st.set_rule_disabled_locked(set.scope, index, &set.revision()?, true);
        }
    }
    st.reload_rules(ctl.as_ref())
}
/// Run before serving requests and during maintenance under rule_changes.
/// A failure on one saved entry must not block recovery of the rest.
pub(crate) fn recover_interrupted(st: &State) -> anyhow::Result<()> {
    if st.control.is_none() {
        return Ok(());
    }
    let entries = st.with_vault(|_, v| {
        let mut entries = list::<Entry>(v, "learning-entry-rolling_back", MAX_JOBS)?;
        entries.extend(list::<Entry>(v, "learning-entry-applying", MAX_JOBS)?);
        Ok(entries)
    })?;
    let mut result = Ok(());
    for mut entry in entries {
        if let Err(err) = reconcile_entry(st, &mut entry) {
            result = Err(err);
        }
    }
    result
}

pub(super) fn reconcile_entry(st: &State, e: &mut Entry) -> anyhow::Result<()> {
    if !matches!(e.state.as_str(), "applying" | "rolling_back") {
        return Ok(());
    }
    let previous = e.state.clone();
    let updated = e.updated;
    let was_applying = e.state == "applying";
    if e.state == "rolling_back" {
        match disable_owned(st, e) {
            Ok(()) => e.state = "rolled_back".into(),
            Err(err) => {
                e.state = "conflict".into();
                e.reason = safe_error(&err);
            }
        }
    } else if e.state == "applying" {
        let ctl = st
            .control
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("read_only"))?;
        let rules = ctl.rules()?;
        if let Some(domain) = &e.domain {
            let set = rules.iter().find(|s| s.scope == e.scope);
            if set.is_some_and(|s| s.file.corp.domains.contains(domain)) {
                e.state = if set.and_then(|s| s.file.corp.domain_rule_ids.get(domain))
                    == Some(&e.rule_id)
                {
                    "active"
                } else {
                    "pending"
                }
                .into();
            } else {
                e.state = "pending".into();
                e.reason = "interrupted_application".into();
            }
        } else if let Some(rule) = rules
            .iter()
            .filter(|s| s.scope == e.scope)
            .flat_map(|s| s.file.rules.iter())
            .find(|r| r.id == e.rule_id)
        {
            if !matches_learning_rule(e, rule)? {
                e.state = "conflict".into();
                e.reason = "rule_was_edited".into();
            } else {
                e.state = if rule.disabled {
                    "rolled_back"
                } else {
                    "active"
                }
                .into();
            }
        } else {
            e.state = "pending".into();
            e.reason = "interrupted_application".into();
        }
        if e.state == "active" {
            st.reload_rules(ctl)?;
        }
    }
    e.updated = now_ms();
    st.with_vault(|_, v| {
        v.transaction(|| {
            let saved =
                record::<Entry>(v, &e.id)?.ok_or_else(|| anyhow::anyhow!("entry_not_found"))?;
            if saved.state != previous || saved.updated != updated || saved.rule_id != e.rule_id {
                *e = saved;
                return Ok(());
            }
            store_entry(v, e)?;
            if was_applying && e.state == "active" {
                counter(v, |c| c.applied += 1)?;
            }
            Ok(())
        })
    })
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(crate) struct Action {
    pub kind: Option<String>,
    pub scope: Option<Scope>,
}
async fn action(
    AxumState(st): AxumState<Shared>,
    h: HeaderMap,
    Path((id, action)): Path<(String, String)>,
    Json(req): Json<Action>,
) -> Result<Json<Value>, ApiError> {
    authorized(&st, &h, true)?;
    let _guard = st.rule_changes.lock().await;
    change_entry(&st, &id, &action, req, false)
}

// Rule and entry mutations share the caller's rule_changes guard.
/// Reject one explicitly selected pending occurrence inside the caller's transaction.
pub(crate) fn reject_pending(v: &SqliteVault, id: &str) -> anyhow::Result<()> {
    let mut entry = record::<Entry>(v, id)?.ok_or_else(|| anyhow::anyhow!("entry_not_found"))?;
    // A previous rule conflict can be pending in the current policy projection.
    anyhow::ensure!(
        entry.state == "pending" || entry.state == "conflict" && entry.reason == "existing_rule",
        "entry_not_pending"
    );
    entry.state = "rejected".into();
    entry.updated = now_ms();
    put(
        v,
        &block_id(&entry.value),
        "learning-block",
        &json!({"created":now_ms()}),
    )?;
    store_entry(v, &entry)
}

pub(crate) fn change_entry(
    st: &State,
    id: &str,
    action: &str,
    req: Action,
    automatic: bool,
) -> Result<Json<Value>, ApiError> {
    if action == "retry" {
        st.with_vault(|_, v| {
            v.transaction(|| {
                let mut job =
                    record::<Job>(v, id)?.ok_or_else(|| anyhow::anyhow!("job_not_found"))?;
                anyhow::ensure!(
                    job.state != "running" && job.has_claimed_input(),
                    "job_not_retryable"
                );
                job.requeue();
                job.error.clear();
                job.attempts = 0;
                let settings = st.learning.snapshot();
                job.revision = settings.revision;
                job.model = settings.analysis.model;
                store_job(v, &job)
            })
        })
        .map_err(bad)?;
        return Ok(Json(json!({"ok":true})));
    }
    let entries = if action == "rollback-job" {
        st.with_vault(|_, v| {
            Ok(record::<Vec<String>>(v, &format!("learning:index:{id}"))?
                .unwrap_or_default()
                .into_iter()
                .map(|key| record::<Entry>(v, &key))
                .collect::<anyhow::Result<Vec<_>>>()?
                .into_iter()
                .flatten()
                .filter(|e| e.job_id == id && matches!(e.state.as_str(), "active" | "applying"))
                .collect::<Vec<_>>())
        })
        .map_err(internal)?
    } else {
        vec![
            st.with_vault(|_, v| record::<Entry>(v, id))
                .map_err(internal)?
                .ok_or_else(|| bad(anyhow::anyhow!("entry_not_found")))?,
        ]
    };
    if action == "rollback" && entries.first().is_some_and(|e| e.state == "rolled_back") {
        return Ok(Json(json!({"ok":true,"updated":0,"state":"rolled_back"})));
    }
    let count = entries.len();
    let mut state = None;
    for mut entry in entries {
        if !automatic
            && matches!(action, "reject" | "keep")
            && let Some(evidence) = &entry.review_evidence
            && evidence.requires_inspection(st, &entry).map_err(internal)?
        {
            return Err(error(StatusCode::BAD_REQUEST, "review_repeat_inspect"));
        }
        match action {
            "approve" => {
                let rules = crate::rule_policy::active_rules(st).map_err(internal)?;
                let coverage = entry.coverage(&rules);
                if matches!(coverage, Coverage::Structural(_)) {
                    return Err(bad(anyhow::anyhow!("review_stale")));
                }
                if let Coverage::Matched(rule) = coverage {
                    if rule.action != RuleAction::Mask {
                        return Err(bad(anyhow::anyhow!("rule_action_conflict")));
                    }
                    return Ok(Json(
                        json!({"ok":true,"updated":0,"state":"covered","already_covered":true,"rule":rule}),
                    ));
                }
                if entry.state != "pending"
                    && !(entry.state == "conflict" && entry.reason == "existing_rule")
                {
                    return Err(bad(anyhow::anyhow!("entry_not_pending")));
                }
                if let Some(k) = &req.kind {
                    if !crate::rule_policy::supported_kinds().any(|known| known == k) {
                        return Err(bad(anyhow::anyhow!("invalid_kind")));
                    }
                    entry.kind = k.clone();
                }
                if let Some(scope) = req.scope {
                    entry.scope = scope;
                }
                apply_entry(st, &mut entry, automatic).map_err(bad)?;
            }
            "reject" | "keep" | "rollback" | "rollback-job" => {
                if action == "keep" {
                    if entry.state != "pending" {
                        return Err(bad(anyhow::anyhow!("entry_not_pending")));
                    }
                    if let Some(kind) = &req.kind {
                        if !crate::rule_policy::supported_kinds().any(|known| known == kind) {
                            return Err(bad(anyhow::anyhow!("invalid_kind")));
                        }
                        entry.kind.clone_from(kind);
                    }
                    if let Some(scope) = req.scope {
                        entry.scope = scope;
                    }
                    entry.reason = "human_keep".into();
                }
                let active = matches!(entry.state.as_str(), "active" | "applying" | "rolling_back");
                if !matches!(action, "reject" | "keep") && !active {
                    return Err(bad(anyhow::anyhow!("entry_not_active")));
                }
                entry.state = if active { "rolling_back" } else { "rejected" }.into();
                entry.updated = now_ms();
                st.with_vault(|_, v| {
                    v.transaction(|| {
                        put(
                            v,
                            &block_id(&entry.value),
                            "learning-block",
                            &json!({"created":now_ms()}),
                        )?;
                        store_entry(v, &entry)
                    })
                })
                .map_err(internal)?;
                if active {
                    if let Err(error) = disable_owned(st, &entry) {
                        entry.state = "conflict".into();
                        entry.reason = safe_error(&error);
                        st.with_vault(|_, v| store_entry(v, &entry))
                            .map_err(internal)?;
                        return Err(bad(error));
                    }
                    entry.state = "rolled_back".into();
                    st.with_vault(|_, v| store_entry(v, &entry))
                        .map_err(internal)?;
                }
            }
            _ => return Err(bad(anyhow::anyhow!("invalid_action"))),
        }
        if count == 1 {
            state = Some(entry.state);
        }
    }
    Ok(Json(json!({"ok":true,"updated":count,"state":state})))
}
