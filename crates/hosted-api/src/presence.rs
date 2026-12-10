//! Device connectivity projection shared by hosted API consumers.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PresenceState {
    Connected,
    Seen,
    Never,
    /// Forward-compatible decode value. Servers never emit this state.
    #[serde(other)]
    Unknown,
}

/// A server-computed, non-authoritative connectivity observation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DevicePresence {
    pub state: PresenceState,
    pub last_seen_age_seconds: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_future_state_decodes_conservatively() {
        let presence: DevicePresence = serde_json::from_value(serde_json::json!({
            "state": "future_state",
            "last_seen_age_seconds": null
        }))
        .unwrap();
        assert_eq!(presence.state, PresenceState::Unknown);
        assert_eq!(presence.last_seen_age_seconds, None);
    }
}
