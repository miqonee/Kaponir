//! Learning decisions shared by the two HTTP routes and grouped rejections.
//! Stored names are part of both the encrypted record and its lookup index.
use super::{Deserialize, Entry, RuleAction, Serialize};
use crate::rule_policy::coverage::{Coverage, RuleMatch};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EntryState {
    Pending,
    Active,
    Rejected,
    RolledBack,
    Conflict,
    Applying,
    RollingBack,
}
use EntryState::*;

pub(crate) const ENTRY_STATES: &[EntryState] = &[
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
pub(crate) enum EntryAction {
    Approve,
    Reject,
    Keep,
    Rollback,
}
impl EntryAction {
    pub(crate) fn parse(action: &str) -> Option<Self> {
        match action {
            "approve" => Some(Self::Approve),
            "reject" => Some(Self::Reject),
            "keep" => Some(Self::Keep),
            "rollback" => Some(Self::Rollback),
            _ => None,
        }
    }
}

#[derive(Debug, PartialEq)]
pub(super) enum Plan<'a> {
    Unchanged,
    Covered(&'a RuleMatch),
    Apply,
    Reject { keep: bool },
    Rollback,
}

impl Entry {
    pub(super) fn detached(&self) -> bool {
        matches!(self.state, Pending | Conflict) && self.reason == "rule_was_edited"
    }

    pub(super) fn plan<'a>(
        &self,
        action: EntryAction,
        coverage: Coverage<'a>,
        owned: bool,
    ) -> Result<Plan<'a>, &'static str> {
        use EntryAction::*;
        if action == Rollback {
            return match self.state {
                RolledBack => Ok(Plan::Unchanged),
                Active if owned => Ok(Plan::Rollback),
                Active => Err("rule_was_edited"),
                _ if self.detached() => Err("rule_was_edited"),
                _ => Err("entry_not_active"),
            };
        }
        if self.state == Rejected
            && (action == Reject || action == Keep && self.reason == "human_keep")
        {
            return Ok(Plan::Unchanged);
        }
        let pending =
            self.state == Pending || self.state == Conflict && self.reason == "existing_rule";
        if !pending && action == Reject {
            return Err("entry_not_pending");
        }
        match coverage {
            Coverage::Structural(_) => return Err("review_stale"),
            Coverage::Matched(_) if action == Reject => return Err("entry_not_pending"),
            Coverage::Matched(rule) => {
                let expected = if action == Approve {
                    RuleAction::Mask
                } else {
                    RuleAction::Keep
                };
                return if rule.action == expected {
                    Ok(Plan::Covered(rule))
                } else {
                    Err("rule_action_conflict")
                };
            }
            Coverage::Unmatched(_) if action != Reject => return Err("rule_misses_occurrence"),
            Coverage::Published(_) => return Err("review_stale"),
            _ => {}
        }
        if !pending {
            return Err("entry_not_pending");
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
    fn stored_states_and_permissions_are_stable() {
        let mut e = super::super::new_entry(
            "job",
            "src",
            ("fixture", None),
            "fixture",
            "PROJ",
            None,
            "fixture",
        );
        for &state in ENTRY_STATES {
            e.state = state;
            let name = serde_json::json!(state);
            assert_eq!(name, state.to_string());
            assert_eq!(serde_json::from_value::<EntryState>(name).unwrap(), state);
            for action in [Approve, Reject, Keep, Rollback] {
                for owned in [false, true] {
                    let result = e.plan(action, Coverage::None, owned);
                    let expected = match (state, action) {
                        (Pending, Approve) => Ok(Plan::Apply),
                        (Pending, Reject | Keep) => Ok(Plan::Reject {
                            keep: action == Keep,
                        }),
                        (Active, Rollback) if owned => Ok(Plan::Rollback),
                        (Active, Rollback) => Err("rule_was_edited"),
                        (RolledBack, Rollback) | (Rejected, Reject) => Ok(Plan::Unchanged),
                        (_, Rollback) => Err("entry_not_active"),
                        _ => Err("entry_not_pending"),
                    };
                    assert_eq!(result, expected, "{state} {action:?} {owned}");
                }
            }
        }
        e.state = Rejected;
        e.reason = "human_keep".into();
        assert_eq!(e.plan(Keep, Coverage::None, false), Ok(Plan::Unchanged));
        e.state = Conflict;
        e.reason = "existing_rule".into();
        assert_eq!(e.plan(Approve, Coverage::None, false), Ok(Plan::Apply));
    }
}
