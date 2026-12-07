//! Wire payloads for phone rules. Enumerated values that a later release may extend travel as
//! plain strings, and rule sets travel as untyped JSON, so an older client never quarantines a
//! record only because it has not learned a newer value.
//!
//! Unknown outer fields are ignored on purpose, so a later release can add fields to a known kind
//! without making this client quarantine it. Known fields are checked strictly: a match names
//! exactly one subject, and every identifier is non-nil.

use crate::Error;
use peppy_domain::{CommandId, DeviceId, MessageId};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const MAX_PLUGIN_ID_BYTES: usize = 100;
const MAX_PLUGIN_NAME_CHARS: usize = 48;
/// A state record lists at most this many entries, in evaluation order.
const MAX_STATE_ENTRIES: usize = 64;
const MAX_OUTCOMES: usize = 8;
const MAX_RULE_ID_BYTES: usize = 32;
const MAX_TRIGGER_BYTES: usize = 32;
const MAX_STATUS_BYTES: usize = 32;

fn valid(ok: bool) -> Result<(), Error> {
    if ok {
        Ok(())
    } else {
        Err(Error::InvalidRequest("phone rule payload"))
    }
}

/// The plugin manifest's id rule: 3 to 100 bytes, at least two dot-separated labels, each made
/// of `a-z`, `0-9` and `-`.
pub(crate) fn plugin_id_ok(id: &str) -> bool {
    let labels: Vec<&str> = id.split('.').collect();
    (3..=MAX_PLUGIN_ID_BYTES).contains(&id.len())
        && labels.len() >= 2
        && labels.iter().all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        })
}

/// Bidirectional format controls and isolates reorder how a name is displayed, so a plugin name
/// cannot look like other text. Right-to-left letters are not among them.
fn bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

fn plugin_name_ok(name: &str) -> bool {
    (1..=MAX_PLUGIN_NAME_CHARS).contains(&name.chars().count())
        && !name.chars().any(|c| c.is_control() || bidi_control(c))
}

fn revision_ok(revision: u64) -> bool {
    revision != 0 && revision < i64::MAX as u64
}

fn token_ok(value: &str, max_bytes: usize, extra: fn(u8) -> bool) -> bool {
    (1..=max_bytes).contains(&value.len()) && value.bytes().all(extra)
}

fn status_ok(value: &str) -> bool {
    token_ok(value, MAX_STATUS_BYTES, |b| {
        b.is_ascii_lowercase() || b == b'_'
    })
}

fn trigger_ok(value: &str) -> bool {
    token_ok(value, MAX_TRIGGER_BYTES, |b| b.is_ascii_alphabetic())
}

fn non_nil(id: Uuid) -> bool {
    !id.is_nil()
}

fn unique<T: Eq + std::hash::Hash>(items: impl Iterator<Item = T>) -> bool {
    let mut seen = std::collections::HashSet::new();
    items.into_iter().all(|item| seen.insert(item))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhoneRulesCapability {
    pub version: u32,
}
impl PhoneRulesCapability {
    pub fn validate(&self) -> Result<(), Error> {
        valid(self.version >= 1)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhoneRuleSetRecord {
    pub gateway_device_id: DeviceId,
    pub plugin_id: String,
    pub plugin_name: String,
    pub writer_device_id: DeviceId,
    pub logical_revision: u64,
    pub withdrawn: bool,
    /// Untyped on the wire so a later vocabulary never makes this client quarantine the record.
    pub rule_set: serde_json::Value,
}
impl PhoneRuleSetRecord {
    /// Structural bounds only. Whether the rule set parses and validates, and whether it fits the rule
    /// set size bound, is a stored flag, not a reason to quarantine the record. An oversized newer
    /// set therefore still wins its key and is stored inert.
    pub fn validate(&self) -> Result<(), Error> {
        valid(
            non_nil(self.gateway_device_id.0)
                && non_nil(self.writer_device_id.0)
                && plugin_id_ok(&self.plugin_id)
                && plugin_name_ok(&self.plugin_name)
                && revision_ok(self.logical_revision)
                && (!self.withdrawn || self.rule_set.is_null()),
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhoneRuleStateRecord {
    pub gateway_device_id: DeviceId,
    pub master_enabled: bool,
    pub entries: Vec<PhoneRuleStateEntry>,
    pub observed_at_ms: i64,
}
impl PhoneRuleStateRecord {
    pub fn validate(&self) -> Result<(), Error> {
        valid(
            non_nil(self.gateway_device_id.0)
                && self.entries.len() <= MAX_STATE_ENTRIES
                && unique(
                    self.entries
                        .iter()
                        .map(|e| (e.plugin_id.as_str(), e.writer_device_id.to_string())),
                )
                && self.entries.iter().all(PhoneRuleStateEntry::is_valid)
                && self.observed_at_ms > 0,
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhoneRuleStateEntry {
    pub plugin_id: String,
    pub writer_device_id: DeviceId,
    pub logical_revision: u64,
    pub status: String,
}
impl PhoneRuleStateEntry {
    fn is_valid(&self) -> bool {
        plugin_id_ok(&self.plugin_id)
            && non_nil(self.writer_device_id.0)
            && revision_ok(self.logical_revision)
            && status_ok(&self.status)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhoneRuleMatchRecord {
    pub gateway_device_id: DeviceId,
    pub match_id: Uuid,
    pub plugin_id: String,
    pub writer_device_id: DeviceId,
    pub rule_id: String,
    pub trigger: String,
    pub outcomes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<MessageId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_id: Option<CommandId>,
    pub at_ms: i64,
}
impl PhoneRuleMatchRecord {
    pub fn validate(&self) -> Result<(), Error> {
        valid(
            non_nil(self.gateway_device_id.0)
                && non_nil(self.match_id)
                && plugin_id_ok(&self.plugin_id)
                && non_nil(self.writer_device_id.0)
                && token_ok(&self.rule_id, MAX_RULE_ID_BYTES, |_| true)
                && trigger_ok(&self.trigger)
                && (1..=MAX_OUTCOMES).contains(&self.outcomes.len())
                && self.outcomes.iter().all(|o| status_ok(o))
                && unique(self.outcomes.iter())
                && subject_ok(self.message_id, self.command_id)
                && self.at_ms > 0,
        )
    }
}

/// A match names exactly one subject, and that identifier is non-nil.
fn subject_ok(message: Option<MessageId>, command: Option<CommandId>) -> bool {
    match (message, command) {
        (Some(message), None) => non_nil(message.0),
        (None, Some(command)) => non_nil(command.0),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_ids_follow_the_manifest_rule() {
        assert!(plugin_id_ok("dev.peppy.rules"));
        assert!(plugin_id_ok("a.b"));
        for bad in ["ab", "nodots", "a..b", "A.b", "a.b_c", ".a.b", "a.b."] {
            assert!(!plugin_id_ok(bad), "{bad}");
        }
        assert!(plugin_id_ok(&format!("a.{}", "b".repeat(98))));
        assert!(!plugin_id_ok(&format!("a.{}", "b".repeat(99))));
    }

    #[test]
    fn bidirectional_format_controls_are_not_plugin_name_characters() {
        for control in [
            '\u{061C}', '\u{200E}', '\u{200F}', '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}',
            '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
        ] {
            assert!(!plugin_name_ok(&format!("Rules {control}x")), "{control:?}");
        }
    }

    #[test]
    fn right_to_left_letters_remain_valid_plugin_names() {
        assert!(plugin_name_ok("قواعد الهاتف"));
        assert!(plugin_name_ok("כללי הטלפון"));
    }

    #[test]
    fn plugin_names_are_bounded_and_printable() {
        assert!(plugin_name_ok(&"é".repeat(48)));
        assert!(!plugin_name_ok(&"é".repeat(49)));
        assert!(!plugin_name_ok(""));
        assert!(!plugin_name_ok("a\nb"));
    }

    #[test]
    fn capability_needs_a_positive_version() {
        assert!(PhoneRulesCapability { version: 1 }.validate().is_ok());
        assert!(PhoneRulesCapability { version: 0 }.validate().is_err());
    }

    #[test]
    fn every_phone_rule_kind_round_trips_and_is_known() {
        use crate::{PrivatePayload, is_known_private_payload_kind};
        let id = Uuid::from_u128(1).to_string();
        let fixtures = [
            ("phone_rules_capability", serde_json::json!({"version": 1})),
            (
                "phone_rule_set",
                serde_json::json!({"gateway_device_id": id, "plugin_id": "a.b", "plugin_name": "n", "writer_device_id": id, "logical_revision": 1, "withdrawn": false, "rule_set": {"rules": []}}),
            ),
            (
                "phone_rule_state",
                serde_json::json!({"gateway_device_id": id, "master_enabled": true, "entries": [{"plugin_id": "a.b", "writer_device_id": id, "logical_revision": 1, "status": "active"}], "observed_at_ms": 1}),
            ),
            (
                "phone_rule_match",
                serde_json::json!({"gateway_device_id": id, "match_id": id, "plugin_id": "a.b", "writer_device_id": id, "rule_id": "r", "trigger": "messageReceived", "outcomes": ["archived"], "at_ms": 1}),
            ),
        ];
        for (kind, mut value) in fixtures {
            value["kind"] = kind.into();
            let decoded: PrivatePayload = serde_json::from_value(value.clone()).unwrap();
            assert_eq!(serde_json::to_value(decoded).unwrap(), value);
            assert!(is_known_private_payload_kind(kind), "{kind}");
        }
    }

    #[test]
    fn match_outcomes_are_unique_and_bounded() {
        let mut record = PhoneRuleMatchRecord {
            gateway_device_id: DeviceId(Uuid::from_u128(1)),
            match_id: Uuid::from_u128(2),
            plugin_id: "a.b".into(),
            writer_device_id: DeviceId(Uuid::from_u128(3)),
            rule_id: "r".into(),
            trigger: "messageReceived".into(),
            outcomes: vec!["archived".into()],
            message_id: Some(MessageId(Uuid::from_u128(4))),
            command_id: None,
            at_ms: 1,
        };
        assert!(record.validate().is_ok());
        record.outcomes.push("archived".into());
        assert!(record.validate().is_err());
        record.outcomes = vec!["Held".into()];
        assert!(record.validate().is_err());
        record.outcomes = vec!["held".into()];
        record.trigger = "message1".into();
        assert!(record.validate().is_err());
    }

    #[test]
    fn a_match_names_exactly_one_non_nil_subject() {
        let mut record = PhoneRuleMatchRecord {
            gateway_device_id: DeviceId(Uuid::from_u128(1)),
            match_id: Uuid::from_u128(2),
            plugin_id: "a.b".into(),
            writer_device_id: DeviceId(Uuid::from_u128(3)),
            rule_id: "r".into(),
            trigger: "messageReceived".into(),
            outcomes: vec!["archived".into()],
            message_id: Some(MessageId(Uuid::from_u128(4))),
            command_id: None,
            at_ms: 1,
        };
        assert!(record.validate().is_ok());
        record.message_id = None;
        assert!(record.validate().is_err(), "no subject");
        record.message_id = Some(MessageId(Uuid::from_u128(4)));
        record.command_id = Some(CommandId(Uuid::from_u128(5)));
        assert!(record.validate().is_err(), "two subjects");
        record.message_id = None;
        record.command_id = Some(CommandId(Uuid::nil()));
        assert!(record.validate().is_err(), "nil subject");
    }
}
