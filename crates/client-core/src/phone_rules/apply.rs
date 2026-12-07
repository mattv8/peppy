//! Apply rules for phone-rule records, run inside the journal apply transaction and by the local
//! produce path. Rule sets, states and matches are state, not requests, so they apply the same
//! whether or not their journal row is historical.

use super::payload::{
    PhoneRuleMatchRecord, PhoneRuleSetRecord, PhoneRuleStateRecord, PhoneRulesCapability,
};
use crate::{Error, PrivatePayload, to_i64};
use peppy_domain::DeviceId;
use peppy_phone_rules::{MAX_RULE_SET_BYTES, RuleSet, validate_rule_set};
use rusqlite::{Connection, params};

/// Matches kept per (gateway, plugin, writer). Eviction keeps the newest by `(at_ms, match_id)`, a
/// total order, so equal-time records retain the same set in any arrival order.
pub(crate) const MATCHES_KEPT_PER_ENTRY: i64 = 500;

/// Result of applying one phone-rule record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Stored, or superseded by a newer stored record, which is not an error.
    Applied,
    /// An insert-once duplicate or an older revision, consumed without effect.
    Ignored,
    /// Malformed or written by a device other than the one it claims: quarantined.
    Invalid,
}

/// Applies one authenticated phone-rule record from `producer`. `sequence` is the producer's
/// sequence and orders last-writer-wins; `key_epoch` orders the gateway capability.
pub(crate) fn record(
    conn: &Connection,
    payload: &PrivatePayload,
    producer: DeviceId,
    sequence: i64,
    key_epoch: u32,
) -> Result<Outcome, Error> {
    let who = producer.to_string();
    match payload {
        PrivatePayload::PhoneRulesCapability(p) => capability(conn, p, &who, sequence, key_epoch),
        PrivatePayload::PhoneRuleSet(p) => rule_set(conn, p, &who, sequence),
        PrivatePayload::PhoneRuleState(p) => state(conn, p, &who, sequence),
        PrivatePayload::PhoneRuleMatch(p) => matched(conn, p, &who),
        _ => Ok(Outcome::Invalid),
    }
}

fn capability(
    conn: &Connection,
    payload: &PhoneRulesCapability,
    device: &str,
    sequence: i64,
    key_epoch: u32,
) -> Result<Outcome, Error> {
    if payload.validate().is_err() {
        return Ok(Outcome::Invalid);
    }
    conn.execute(
        "INSERT INTO phone_rules_capabilities(device_id,version,key_epoch,producer_sequence) VALUES(?,?,?,?) \
         ON CONFLICT(device_id) DO UPDATE SET version=excluded.version,key_epoch=excluded.key_epoch,\
         producer_sequence=excluded.producer_sequence \
         WHERE excluded.key_epoch > phone_rules_capabilities.key_epoch \
         OR (excluded.key_epoch = phone_rules_capabilities.key_epoch AND excluded.producer_sequence > phone_rules_capabilities.producer_sequence)",
        params![device, payload.version, key_epoch, sequence],
    )?;
    Ok(Outcome::Applied)
}

/// The JSON stored for a rule set. A document over the rule set bound is stored as `null`, so an
/// oversized newer set replaces an older one and is inert, instead of leaving the older one live.
fn stored_json(rule_set: &serde_json::Value) -> Result<String, Error> {
    let json = serde_json::to_string(rule_set).map_err(|_| Error::Database)?;
    Ok(if json.len() <= MAX_RULE_SET_BYTES {
        json
    } else {
        "null".to_owned()
    })
}

/// Whether stored rule set JSON is usable: it parses as the fixed vocabulary and validates. Size is
/// already bounded by `stored_json`, which stores anything larger as `null`.
fn is_usable(json: &str) -> bool {
    serde_json::from_str::<RuleSet>(json).is_ok_and(|set| validate_rule_set(&set).is_ok())
}

fn rule_set(
    conn: &Connection,
    payload: &PhoneRuleSetRecord,
    producer: &str,
    sequence: i64,
) -> Result<Outcome, Error> {
    if payload.validate().is_err() || payload.writer_device_id.to_string() != producer {
        return Ok(Outcome::Invalid);
    }
    let rule_set_json = stored_json(&payload.rule_set)?;
    let valid = !payload.withdrawn && is_usable(&rule_set_json);
    let changed = conn.execute(
        "INSERT INTO phone_rule_sets(gateway_device_id,plugin_id,writer_device_id,plugin_name,logical_revision,producer_sequence,withdrawn,valid,rule_set_json) \
         VALUES(?,?,?,?,?,?,?,?,?) \
         ON CONFLICT(gateway_device_id,plugin_id,writer_device_id) DO UPDATE SET plugin_name=excluded.plugin_name,\
         logical_revision=excluded.logical_revision,producer_sequence=excluded.producer_sequence,\
         withdrawn=excluded.withdrawn,valid=excluded.valid,rule_set_json=excluded.rule_set_json \
         WHERE excluded.logical_revision > phone_rule_sets.logical_revision \
         OR (excluded.logical_revision = phone_rule_sets.logical_revision AND excluded.producer_sequence > phone_rule_sets.producer_sequence)",
        params![
            payload.gateway_device_id.to_string(),
            payload.plugin_id,
            producer,
            payload.plugin_name,
            to_i64(payload.logical_revision)?,
            sequence,
            payload.withdrawn,
            valid,
            rule_set_json,
        ],
    )?;
    Ok(if changed > 0 {
        Outcome::Applied
    } else {
        Outcome::Ignored
    })
}

fn state(
    conn: &Connection,
    payload: &PhoneRuleStateRecord,
    producer: &str,
    sequence: i64,
) -> Result<Outcome, Error> {
    if payload.validate().is_err() || payload.gateway_device_id.to_string() != producer {
        return Ok(Outcome::Invalid);
    }
    let entries_json = serde_json::to_string(&payload.entries).map_err(|_| Error::Database)?;
    let changed = conn.execute(
        "INSERT INTO phone_rule_states(gateway_device_id,master_enabled,entries_json,observed_at_ms,producer_sequence) VALUES(?,?,?,?,?) \
         ON CONFLICT(gateway_device_id) DO UPDATE SET master_enabled=excluded.master_enabled,entries_json=excluded.entries_json,\
         observed_at_ms=excluded.observed_at_ms,producer_sequence=excluded.producer_sequence \
         WHERE excluded.producer_sequence > phone_rule_states.producer_sequence",
        params![
            producer,
            payload.master_enabled,
            entries_json,
            payload.observed_at_ms,
            sequence
        ],
    )?;
    Ok(if changed > 0 {
        Outcome::Applied
    } else {
        Outcome::Ignored
    })
}

fn matched(
    conn: &Connection,
    payload: &PhoneRuleMatchRecord,
    producer: &str,
) -> Result<Outcome, Error> {
    if payload.validate().is_err() || payload.gateway_device_id.to_string() != producer {
        return Ok(Outcome::Invalid);
    }
    let outcomes_json = serde_json::to_string(&payload.outcomes).map_err(|_| Error::Database)?;
    let inserted = conn.execute(
        "INSERT OR IGNORE INTO phone_rule_matches(match_id,gateway_device_id,plugin_id,writer_device_id,rule_id,trigger,outcomes_json,message_id,command_id,at_ms) \
         VALUES(?,?,?,?,?,?,?,?,?,?)",
        params![
            payload.match_id.to_string(),
            producer,
            payload.plugin_id,
            payload.writer_device_id.to_string(),
            payload.rule_id,
            payload.trigger,
            outcomes_json,
            payload.message_id.map(|id| id.to_string()),
            payload.command_id.map(|id| id.to_string()),
            payload.at_ms,
        ],
    )?;
    if inserted == 0 {
        return Ok(Outcome::Ignored);
    }
    evict_old_matches(conn, payload)?;
    Ok(Outcome::Applied)
}

fn evict_old_matches(conn: &Connection, payload: &PhoneRuleMatchRecord) -> Result<(), Error> {
    conn.execute(
        "DELETE FROM phone_rule_matches WHERE gateway_device_id=?1 AND plugin_id=?2 AND writer_device_id=?3 \
         AND match_id NOT IN (SELECT match_id FROM phone_rule_matches \
         WHERE gateway_device_id=?1 AND plugin_id=?2 AND writer_device_id=?3 \
         ORDER BY at_ms DESC, match_id DESC LIMIT ?4)",
        params![
            payload.gateway_device_id.to_string(),
            payload.plugin_id,
            payload.writer_device_id.to_string(),
            MATCHES_KEPT_PER_ENTRY,
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::phone_rules::schema;
    use peppy_domain::MessageId;
    use uuid::Uuid;

    fn match_payload(plugin: &str, id: u128, at_ms: i64) -> PrivatePayload {
        let gateway = DeviceId(Uuid::from_u128(1));
        PrivatePayload::PhoneRuleMatch(PhoneRuleMatchRecord {
            gateway_device_id: gateway,
            match_id: Uuid::from_u128(id),
            plugin_id: plugin.into(),
            writer_device_id: DeviceId(Uuid::from_u128(2)),
            rule_id: "archive-known".into(),
            trigger: "messageReceived".into(),
            outcomes: vec!["archived".into()],
            message_id: Some(MessageId(Uuid::from_u128(id + 1_000_000))),
            command_id: None,
            at_ms,
        })
    }

    fn apply_match(conn: &Connection, plugin: &str, id: u128, at_ms: i64) -> Outcome {
        record(
            conn,
            &match_payload(plugin, id, at_ms),
            DeviceId(Uuid::from_u128(1)),
            at_ms,
            1,
        )
        .unwrap()
    }

    fn count(conn: &Connection, plugin: &str) -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM phone_rule_matches WHERE plugin_id=?",
            [plugin],
            |row| row.get(0),
        )
        .unwrap()
    }

    #[test]
    fn newest_matches_are_kept_per_entry_and_duplicates_are_ignored() {
        let conn = Connection::open_in_memory().unwrap();
        schema::initialize(&conn).unwrap();
        for index in 1..=501i64 {
            let id = index as u128 + 100;
            assert_eq!(
                apply_match(&conn, "a.b", id, 1_000 + index),
                Outcome::Applied
            );
        }
        assert_eq!(count(&conn, "a.b"), MATCHES_KEPT_PER_ENTRY);
        let oldest: i64 = conn
            .query_row(
                "SELECT MIN(at_ms) FROM phone_rule_matches WHERE plugin_id='a.b'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(oldest, 1_002);

        assert_eq!(apply_match(&conn, "a.b", 601, 9_999), Outcome::Ignored);
        assert_eq!(count(&conn, "a.b"), MATCHES_KEPT_PER_ENTRY);
        assert_eq!(apply_match(&conn, "c.d", 9_000, 1), Outcome::Applied);
        assert_eq!(count(&conn, "a.b"), MATCHES_KEPT_PER_ENTRY);
        assert_eq!(count(&conn, "c.d"), 1);
    }

    #[test]
    fn match_from_a_device_other_than_the_gateway_is_invalid() {
        let conn = Connection::open_in_memory().unwrap();
        schema::initialize(&conn).unwrap();
        let outcome = record(
            &conn,
            &match_payload("a.b", 7, 1),
            DeviceId(Uuid::from_u128(3)),
            1,
            1,
        )
        .unwrap();
        assert_eq!(outcome, Outcome::Invalid);
        assert_eq!(count(&conn, "a.b"), 0);
    }

    fn rule_set_payload(
        rule_set: serde_json::Value,
        revision: u64,
        withdrawn: bool,
    ) -> PrivatePayload {
        PrivatePayload::PhoneRuleSet(PhoneRuleSetRecord {
            gateway_device_id: DeviceId(Uuid::from_u128(1)),
            plugin_id: "a.b".into(),
            plugin_name: "Rules".into(),
            writer_device_id: DeviceId(Uuid::from_u128(2)),
            logical_revision: revision,
            withdrawn,
            rule_set,
        })
    }

    fn refusing_set() -> serde_json::Value {
        serde_json::json!({"rules": [{
            "id": "refuse-known",
            "trigger": "sendDispatch",
            "conditions": [{"type": "address", "anyOf": ["+15555550100"]}],
            "actions": ["refuseSend"]
        }]})
    }

    #[test]
    fn oversized_newer_rule_set_switches_the_older_one_off() {
        let conn = Connection::open_in_memory().unwrap();
        schema::initialize(&conn).unwrap();
        let producer = DeviceId(Uuid::from_u128(2));
        let older = rule_set_payload(refusing_set(), 1, false);
        assert_eq!(
            record(&conn, &older, producer, 1, 1).unwrap(),
            Outcome::Applied
        );
        let oversized = serde_json::Value::String("x".repeat(MAX_RULE_SET_BYTES + 1));
        let newer = rule_set_payload(oversized, 2, false);
        assert_eq!(
            record(&conn, &newer, producer, 2, 1).unwrap(),
            Outcome::Applied
        );

        let (valid, json): (bool, String) = conn
            .query_row(
                "SELECT valid,rule_set_json FROM phone_rule_sets WHERE plugin_id='a.b'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert!(!valid);
        assert_eq!(json, "null");
    }

    #[test]
    fn equal_time_eviction_keeps_the_same_matches_in_any_order() {
        let retained = |ids: Vec<u128>| {
            let conn = Connection::open_in_memory().unwrap();
            schema::initialize(&conn).unwrap();
            for id in ids {
                apply_match(&conn, "a.b", id, 1_000);
            }
            let mut statement = conn
                .prepare("SELECT match_id FROM phone_rule_matches ORDER BY match_id")
                .unwrap();
            statement
                .query_map([], |row| row.get::<_, String>(0))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };
        let ascending: Vec<u128> = (1..=501).map(|n| n + 100).collect();
        let descending: Vec<u128> = ascending.iter().rev().copied().collect();
        assert_eq!(retained(ascending), retained(descending));
    }

    #[test]
    fn a_replayed_evicted_match_does_not_displace_a_retained_one() {
        let conn = Connection::open_in_memory().unwrap();
        schema::initialize(&conn).unwrap();
        for id in 1..=501u128 {
            apply_match(&conn, "a.b", id + 100, 1_000);
        }
        let before = count(&conn, "a.b");
        let replayed = apply_match(&conn, "a.b", 101, 1_000);
        assert_eq!(count(&conn, "a.b"), before);
        assert!(matches!(replayed, Outcome::Applied | Outcome::Ignored));
        let kept: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM phone_rule_matches WHERE match_id=?",
                [Uuid::from_u128(101).to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(kept, 0);
    }
}
