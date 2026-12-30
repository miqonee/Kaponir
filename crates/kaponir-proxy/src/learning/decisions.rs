//! Apply and revoke learning rules and recover decisions interrupted by a restart.
use super::{
    ownership::{Owner, Owners},
    transitions::Plan,
    *,
};
use crate::rule_policy::coverage::{ActiveRules, Coverage, Occurrence, RuleMatch, SourceKind};
use crate::server::decision_error;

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
            self.state == EntryState::Pending,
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
pub(super) fn matches_learning_rule(e: &Entry, rule: &Rule) -> anyhow::Result<bool> {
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
    let own = Owners::from_sets(&sets).owns(e)?;
    let id_taken = sets
        .iter()
        .any(|set| set.file.rules.iter().any(|r| r.id == e.rule_id));
    if !own {
        let rules = ActiveRules::with_codec(sets, st.engine().codec())?;
        match e.coverage(&rules) {
            Coverage::Structural(_) => anyhow::bail!(DecisionError::Stale),
            Coverage::Matched(rule) => {
                // The other rule owns the decision. Never grant permission to undo it.
                if rule.action == RuleAction::Mask {
                    e.state = EntryState::Pending;
                    e.reason.clear();
                } else {
                    e.state = EntryState::Conflict;
                    e.reason = "existing_rule".into();
                }
                st.with_vault(|_, v| store_entry(v, e))?;
                return Ok(());
            }
            Coverage::Unmatched(_) => {
                if !automatic {
                    anyhow::bail!(DecisionError::MissedOccurrence);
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
    if !own && (id_taken || e.detached()) {
        e.rule_id = format!("learn-{}", crate::rule_policy::random_id()?);
    }
    let newly_applied = !own || e.state == EntryState::Applying;
    e.automatic = automatic;
    e.state = EntryState::Applying;
    e.updated = now_ms();
    st.with_vault(|_, v| store_entry(v, e))?;
    if let Some(domain) = &e.domain
        && !own
    {
        if !change_domain(st, e.scope, domain, &e.rule_id, true)? {
            e.state = EntryState::Pending;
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
    e.state = EntryState::Active;
    e.reason.clear();
    e.updated = now_ms();
    st.with_vault(|_, v| {
        v.transaction(|| {
            store_entry(v, e)?;
            ownership::confirm(v, e)?;
            if newly_applied {
                count_applied_rule(v)?;
            }
            Ok(())
        })
    })
}
pub(super) fn disable_owned(st: &State, e: &Entry, recovering: bool) -> anyhow::Result<()> {
    let ctl = st
        .control
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("read_only"))?;
    let sets = ctl.rules()?;
    match Owners::from_sets(&sets).owner(e)? {
        Owner::Domain => {
            anyhow::ensure!(
                change_domain(st, e.scope, e.domain.as_deref().unwrap(), &e.rule_id, false)?,
                DecisionError::Edited
            );
            Ok(())
        }
        Owner::Enabled(index) => {
            let set = sets.iter().find(|set| set.scope == e.scope).unwrap();
            st.set_rule_disabled_locked(set.scope, index, &set.revision()?, true)
        }
        // Only a previously persisted intent can complete an interrupted write.
        Owner::Disabled if recovering => st.reload_rules(ctl.as_ref()),
        Owner::Missing if recovering && e.domain.is_some() => st.reload_rules(ctl.as_ref()),
        _ => anyhow::bail!(DecisionError::Edited),
    }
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
    if !matches!(e.state, EntryState::Applying | EntryState::RollingBack) {
        return Ok(());
    }
    let saved = st
        .with_vault(|_, v| record::<Entry>(v, &e.id))?
        .ok_or(DecisionError::NotFound)?;
    if !same_version(&saved, e) {
        *e = saved;
        return Ok(());
    }
    if e.state == EntryState::RollingBack {
        return finish_rollback(st, e, true);
    }
    let ctl = st
        .control
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("read_only"))?;
    match Owners::from_sets(&ctl.rules()?).owner(e)? {
        Owner::Enabled(_) | Owner::Domain => {
            st.reload_rules(ctl)?;
            e.state = EntryState::Active;
            e.reason.clear();
        }
        Owner::Disabled => e.state = EntryState::RolledBack,
        Owner::Edited if e.domain.is_none() => {
            e.state = EntryState::Conflict;
            e.reason = "rule_was_edited".into();
        }
        Owner::Edited | Owner::Missing => {
            e.state = EntryState::Pending;
            e.reason = "interrupted_application".into();
        }
    }
    e.updated = now_ms();
    st.with_vault(|_, v| {
        v.transaction(|| {
            let current = record::<Entry>(v, &e.id)?.ok_or(DecisionError::NotFound)?;
            if !same_version(&current, &saved) {
                *e = current;
                return Ok(());
            }
            store_entry(v, e)?;
            if e.state == EntryState::Active {
                ownership::confirm(v, e)?;
                counter(v, |c| c.applied += 1)?;
            }
            Ok(())
        })
    })
}

fn same_version(a: &Entry, b: &Entry) -> bool {
    a.state == b.state && a.updated == b.updated && a.rule_id == b.rule_id
}

fn block(v: &SqliteVault, e: &Entry) -> anyhow::Result<()> {
    put(
        v,
        &block_id(&e.value),
        "learning-block",
        &json!({"created":now_ms()}),
    )
}

fn finish_rollback(st: &State, e: &mut Entry, recovering: bool) -> anyhow::Result<()> {
    let result = disable_owned(st, e, recovering);
    st.with_vault(|_, v| {
        v.transaction(|| {
            let current = record::<Entry>(v, &e.id)?.ok_or(DecisionError::NotFound)?;
            anyhow::ensure!(same_version(&current, e), DecisionError::Stale);
            if let Err(err) = &result {
                if err.downcast_ref::<DecisionError>() == Some(&DecisionError::Edited) {
                    return ownership::detach(v, e);
                }
                e.state = EntryState::Conflict;
                e.reason = safe_error(err);
            } else {
                e.state = EntryState::RolledBack;
                e.reason.clear();
                block(v, e)?;
            }
            e.updated = now_ms();
            store_entry(v, e)
        })
    })?;
    result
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
    if action == "retry" {
        st.with_vault(|_, v| {
            v.transaction(|| {
                let mut job =
                    record::<Job>(v, &id)?.ok_or_else(|| anyhow::anyhow!("job_not_found"))?;
                anyhow::ensure!(
                    job.state.can_retry(job.has_claimed_input()),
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
    if action == "rollback-job" {
        return rollback_job(&st, &id);
    }
    let intent =
        EntryAction::parse(&action).ok_or_else(|| decision_error(DecisionError::InvalidAction))?;
    change_entry(&st, &id, intent, req, false).map(|result| Json(result.into_json()))
}

// A job can span scopes. Each row has its own durable intent and outcome.
fn rollback_job(st: &State, id: &str) -> Result<Json<Value>, ApiError> {
    let ids = st
        .with_vault(|_, v| {
            Ok(record::<Vec<String>>(v, &format!("learning:index:{id}"))?.unwrap_or_default())
        })
        .map_err(internal)?;
    let mut results = Vec::new();
    let mut updated = 0;
    let mut failed = 0;
    let mut state = None;
    for key in ids {
        let Some(entry) = st
            .with_vault(|_, v| record::<Entry>(v, &key))
            .map_err(internal)?
        else {
            continue;
        };
        if entry.job_id != id {
            continue;
        }
        if !matches!(
            entry.state,
            EntryState::Active | EntryState::RollingBack | EntryState::Applying
        ) && !entry.detached()
        {
            state = Some(entry.state);
            results.push(json!({"id":key,"state":entry.state,"updated":0}));
            continue;
        }
        match change_entry(st, &key, EntryAction::Rollback, Action::default(), false) {
            Ok(result) => {
                updated += result.updated();
                state = result.state();
                let mut row = result.into_json();
                row["id"] = json!(key);
                results.push(row);
            }
            Err(err) => {
                failed += 1;
                results.push(json!({"id":key,"updated":0,"error":err.message()}));
            }
        }
    }
    if results.len() != 1 {
        state = None;
    }
    Ok(Json(
        json!({"ok":failed==0,"updated":updated,"failed":failed,"state":state,"results":results}),
    ))
}

fn reject(v: &SqliteVault, entry: &mut Entry) -> anyhow::Result<()> {
    entry.state = EntryState::Rejected;
    entry.updated = now_ms();
    block(v, entry)?;
    store_entry(v, entry)
}

/// A grouped decision has already checked each occurrence against the same
/// policy snapshot. Recheck its stored state inside the caller's transaction.
pub(crate) fn reject_pending(v: &SqliteVault, id: &str) -> anyhow::Result<()> {
    let mut entry = record::<Entry>(v, id)?.ok_or(DecisionError::NotFound)?;
    anyhow::ensure!(
        matches!(
            entry.plan(EntryAction::Reject, Coverage::None, false),
            Ok(Plan::Reject { .. })
        ),
        DecisionError::NotPending
    );
    reject(v, &mut entry)
}

impl Action {
    fn configure(self, entry: &mut Entry) -> Result<(), ApiError> {
        if let Some(kind) = self.kind {
            if !crate::rule_policy::supported_kinds().any(|known| known == kind) {
                return Err(bad(anyhow::anyhow!("invalid_kind")));
            }
            entry.kind = kind;
        }
        if let Some(scope) = self.scope {
            entry.scope = scope;
        }
        Ok(())
    }
}

pub(crate) enum EntryOutcome {
    Stored { state: EntryState, changed: bool },
    Covered(Box<RuleMatch>),
}

impl EntryOutcome {
    pub(crate) fn updated(&self) -> usize {
        usize::from(matches!(self, Self::Stored { changed: true, .. }))
    }

    fn state(&self) -> Option<EntryState> {
        match self {
            Self::Stored { state, .. } => Some(*state),
            Self::Covered(_) => None,
        }
    }

    pub(crate) fn into_json(self) -> Value {
        match self {
            Self::Stored { state, changed } => {
                json!({"ok":true,"updated":usize::from(changed),"state":state})
            }
            Self::Covered(rule) => {
                json!({"ok":true,"updated":0,"state":"covered","already_covered":true,"rule":rule})
            }
        }
    }
}

/// Both endpoints enter with rule_changes held. Read the encrypted entry again
/// instead of trusting an earlier projection in the browser or a queued job.
pub(crate) fn change_entry(
    st: &State,
    id: &str,
    action: EntryAction,
    req: Action,
    automatic: bool,
) -> Result<EntryOutcome, ApiError> {
    let mut entry = st
        .with_vault(|_, v| record::<Entry>(v, id))
        .map_err(internal)?
        .ok_or_else(|| decision_error(DecisionError::NotFound))?;
    if action == EntryAction::Rollback {
        reconcile_entry(st, &mut entry).map_err(bad)?;
    }
    // A repeat may need inspection even when an existing rule matches the
    // value. Preserve the more specific diagnostic before resolving coverage.
    if matches!(action, EntryAction::Reject | EntryAction::Keep)
        && let Some(evidence) = &entry.review_evidence
        && evidence.requires_inspection(st, &entry).map_err(internal)?
    {
        return Err(decision_error(DecisionError::RepeatInspect));
    }
    let owned = if action == EntryAction::Rollback && entry.state == EntryState::Active {
        let ctl = st
            .control
            .as_deref()
            .ok_or_else(|| bad(anyhow::anyhow!("read_only")))?;
        Owners::from_sets(&ctl.rules().map_err(internal)?)
            .owns(&entry)
            .map_err(internal)?
    } else {
        false
    };
    let rules;
    let coverage = if action == EntryAction::Rollback {
        Coverage::None
    } else {
        rules = crate::rule_policy::active_rules(st).map_err(internal)?;
        entry.coverage(&rules)
    };
    let plan = entry
        .plan(action, coverage, owned)
        .map_err(decision_error)?;
    match plan {
        Plan::Unchanged => {
            return Ok(EntryOutcome::Stored {
                state: entry.state,
                changed: false,
            });
        }
        Plan::Covered(rule) => return Ok(EntryOutcome::Covered(Box::new(rule.clone()))),
        Plan::Apply => {
            req.configure(&mut entry)?;
            if kaponir_core::kinds::type_conflict(&entry.kind, &entry.value) {
                return Err(decision_error(DecisionError::InvalidKind));
            }
            apply_entry(st, &mut entry, automatic).map_err(bad)?;
        }
        Plan::Reject { keep } => {
            if keep {
                req.configure(&mut entry)?;
                entry.reason = "human_keep".into();
            }
            st.with_vault(|_, v| v.transaction(|| reject(v, &mut entry)))
                .map_err(internal)?;
        }
        Plan::Rollback => {
            entry.state = EntryState::RollingBack;
            entry.updated = now_ms();
            st.with_vault(|_, v| store_entry(v, &entry))
                .map_err(internal)?;
            finish_rollback(st, &mut entry, false).map_err(bad)?;
        }
    }
    Ok(EntryOutcome::Stored {
        state: entry.state,
        changed: true,
    })
}
