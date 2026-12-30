//! Queue membership and the persisted job vocabulary.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Collecting,
    Queued,
    Running,
    Failed,
    Succeeded,
    Cancelled,
    Evicted,
    Expired,
}

impl std::fmt::Display for JobState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Collecting => "collecting",
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Failed => "failed",
            Self::Succeeded => "succeeded",
            Self::Cancelled => "cancelled",
            Self::Evicted => "evicted",
            Self::Expired => "expired",
        })
    }
}

impl JobState {
    pub fn occupies_slot(self) -> bool {
        matches!(self, Self::Queued | Self::Running | Self::Collecting)
    }

    pub fn can_resubmit(self) -> bool {
        matches!(
            self,
            Self::Failed | Self::Expired | Self::Evicted | Self::Cancelled
        )
    }

    pub fn can_evict(self) -> bool {
        matches!(self, Self::Queued | Self::Collecting | Self::Failed)
    }

    pub fn can_retry(self, has_input: bool) -> bool {
        self != Self::Running && has_input
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use JobState::*;

    #[test]
    fn storage_keys_and_queue_membership() {
        for (state, name, slot, resubmit, evict) in [
            (Collecting, "collecting", true, false, true),
            (Queued, "queued", true, false, true),
            (Running, "running", true, false, false),
            (Failed, "failed", false, true, true),
            (Succeeded, "succeeded", false, false, false),
            (Cancelled, "cancelled", false, true, false),
            (Expired, "expired", false, true, false),
            (Evicted, "evicted", false, true, false),
        ] {
            let wire = serde_json::json!(name);
            assert_eq!(serde_json::json!(state), wire);
            assert_eq!(serde_json::from_value::<JobState>(wire).unwrap(), state);
            assert_eq!(state.to_string(), name);
            assert_eq!(state.occupies_slot(), slot);
            assert_eq!(state.can_resubmit(), resubmit);
            assert_eq!(state.can_evict(), evict);
            assert_eq!(state.can_retry(true), state != Running);
            assert!(!state.can_retry(false));
        }
    }
}
