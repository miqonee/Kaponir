//! Translate concrete matches to storage-independent policy inputs.
use super::{Entry, RuleAction};
use crate::rule_policy::coverage::{Coverage, RuleMatch};
use kaponir_decisions::{DecisionError, Evidence};
pub(crate) use kaponir_decisions::{ENTRY_STATES, EntryAction, EntryState, Plan};

impl Entry {
    pub(super) fn detached(&self) -> bool {
        self.state.detached(&self.reason)
    }

    pub(super) fn plan<'a>(
        &self,
        action: EntryAction,
        coverage: Coverage<'a>,
        owned: bool,
    ) -> Result<Plan<&'a RuleMatch>, DecisionError> {
        let evidence = match coverage {
            Coverage::None => Evidence::None,
            Coverage::Matched(rule) => Evidence::Matched {
                rule,
                mask: rule.action == RuleAction::Mask,
            },
            Coverage::Unmatched(_) => Evidence::Unmatched,
            Coverage::Structural(_) => Evidence::Structural,
            Coverage::Published(_) => Evidence::Published,
        };
        self.state.plan(&self.reason, action, evidence, owned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use EntryAction::*;
    use EntryState::*;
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
                        (Active, Rollback) => Err(DecisionError::Edited),
                        (RolledBack, Rollback) | (Rejected, Reject) => Ok(Plan::Unchanged),
                        (_, Rollback) => Err(DecisionError::Inactive),
                        _ => Err(DecisionError::NotPending),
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
