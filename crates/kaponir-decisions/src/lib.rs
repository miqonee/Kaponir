//! Pure decision policy. Storage, rule matching, HTTP and scheduling live in adapters.
mod jobs;

pub use jobs::JobState;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JournalAction {
    Mask,
    Keep,
    Dismiss,
}

impl JournalAction {
    pub fn status(self) -> &'static str {
        match self {
            Self::Mask => "masked",
            Self::Keep => "kept",
            Self::Dismiss => "dismissed",
        }
    }

    pub fn is_domain(self, kind: &str) -> bool {
        self == Self::Mask && kind.eq_ignore_ascii_case("DOM")
    }
}

#[derive(Debug, thiserror::Error, Clone, Copy, PartialEq, Eq)]
pub enum DecisionError {
    #[error("review_stale")]
    Stale,
    #[error("rule_was_edited")]
    Edited,
    #[error("type_format_conflict")]
    InvalidKind,
    #[error("invalid_action")]
    InvalidAction,
    #[error("entry_not_active")]
    Inactive,
    #[error("invalid_classification_response")]
    InvalidResponse,
    #[error("entry_not_pending")]
    NotPending,
    #[error("entry_not_found")]
    NotFound,
    #[error("review_repeat_inspect")]
    RepeatInspect,
    #[error("rule_action_conflict")]
    ActionConflict,
    #[error("rule_misses_occurrence")]
    MissedOccurrence,
    #[error("rule_list_changed")]
    RevisionConflict,
    #[error("queue_choice_required")]
    QueueChoice,
    #[error("learning_queue_full")]
    QueueFull,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryState {
    Pending,
    Active,
    Rejected,
    RolledBack,
    Conflict,
    Applying,
    RollingBack,
}
use EntryState::*;

pub const ENTRY_STATES: &[EntryState] = &[
    Pending,
    Active,
    Rejected,
    RolledBack,
    Conflict,
    Applying,
    RollingBack,
];

impl std::fmt::Display for EntryState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Pending => "pending",
            Active => "active",
            Rejected => "rejected",
            RolledBack => "rolled_back",
            Conflict => "conflict",
            Applying => "applying",
            RollingBack => "rolling_back",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryAction {
    Approve,
    Reject,
    Keep,
    Rollback,
}
impl EntryAction {
    pub fn parse(action: &str) -> Option<Self> {
        match action {
            "approve" => Some(Self::Approve),
            "reject" => Some(Self::Reject),
            "keep" => Some(Self::Keep),
            "rollback" => Some(Self::Rollback),
            _ => None,
        }
    }
}

/// The caller supplies the rule descriptor only for an effective match.
pub enum Evidence<T> {
    None,
    Matched { rule: T, mask: bool },
    Unmatched,
    Published,
    Structural,
}

#[derive(Debug, PartialEq)]
pub enum Plan<T> {
    Unchanged,
    Covered(T),
    Apply,
    Reject { keep: bool },
    Rollback,
}

impl EntryState {
    pub fn detached(self, reason: &str) -> bool {
        matches!(self, Pending | Conflict) && reason == "rule_was_edited"
    }

    pub fn plan<T>(
        self,
        reason: &str,
        action: EntryAction,
        evidence: Evidence<T>,
        owned: bool,
    ) -> Result<Plan<T>, DecisionError> {
        use DecisionError::*;
        use EntryAction::*;
        if action == Rollback {
            return match self {
                RolledBack => Ok(Plan::Unchanged),
                Active if owned => Ok(Plan::Rollback),
                Active => Err(Edited),
                _ if self.detached(reason) => Err(Edited),
                _ => Err(Inactive),
            };
        }
        if self == Rejected && (action == Reject || action == Keep && reason == "human_keep") {
            return Ok(Plan::Unchanged);
        }
        let pending = self == Pending || self == Conflict && reason == "existing_rule";
        if !pending && action == Reject {
            return Err(NotPending);
        }
        match evidence {
            Evidence::Structural | Evidence::Published => return Err(Stale),
            Evidence::Matched { .. } if action == Reject => return Err(NotPending),
            Evidence::Matched { rule, mask } => {
                return if mask == (action == Approve) {
                    Ok(Plan::Covered(rule))
                } else {
                    Err(ActionConflict)
                };
            }
            Evidence::Unmatched if action != Reject => return Err(MissedOccurrence),
            _ => {}
        }
        if !pending {
            return Err(NotPending);
        }
        Ok(if action == Approve {
            Plan::Apply
        } else {
            Plan::Reject {
                keep: action == Keep,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use EntryAction::*;

    #[test]
    fn coverage_does_not_grant_ownership() {
        for mask in [true, false] {
            let evidence = || Evidence::Matched { rule: 17, mask };
            let (same, other) = if mask {
                (Approve, Keep)
            } else {
                (Keep, Approve)
            };
            assert_eq!(
                Pending.plan("", same, evidence(), false),
                Ok(Plan::Covered(17))
            );
            assert_eq!(
                Pending.plan("", other, evidence(), false),
                Err(DecisionError::ActionConflict)
            );
            assert_eq!(
                Active.plan("", Rollback, evidence(), false),
                Err(DecisionError::Edited)
            );
        }
    }

    #[test]
    fn journal_contract_is_stable() {
        use JournalAction::*;
        for (name, action, status) in [
            ("mask", Mask, "masked"),
            ("keep", Keep, "kept"),
            ("dismiss", Dismiss, "dismissed"),
        ] {
            assert_eq!(
                serde_json::from_value::<JournalAction>(serde_json::json!(name)).unwrap(),
                action
            );
            assert_eq!(action.status(), status);
            assert_eq!(action.is_domain("dom"), action == Mask);
        }
    }
}
