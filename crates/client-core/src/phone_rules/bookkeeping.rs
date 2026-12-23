//! Bookkeeping shared by the send and message passes: per-day counts, one-time send marks, and
//! match publication with its daily cap and deterministic identifiers.

use super::evaluate::{MATCHES_PER_DAY, RuleRef};
use super::payload::PhoneRuleMatchRecord;
use super::produce::enqueue_match;
use crate::{CommandId, Ctx, DeviceId, Error, MessageId, get_meta};
use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

const DAY_MS: i64 = 24 * 60 * 60_000;
const MARK_RETENTION_MS: i64 = 7 * DAY_MS;
/// Fixed namespace for match identifiers. Changing it would republish every match under new ids.
const MATCH_NAMESPACE: Uuid = Uuid::from_u128(0x4020_429b_9462_4bb8_9f98_68eb_5c58_b287);

/// The UTC day number of an epoch-millisecond instant.
pub(crate) fn utc_day(now_ms: i64) -> i64 {
    now_ms.div_euclid(DAY_MS)
}

/// The per-day counters a pass can move. Column names are fixed here, never from input.
#[derive(Clone, Copy)]
pub(crate) enum Counter {
    Organized,
    Held,
    Refused,
    Matches,
}

impl Counter {
    fn column(self) -> &'static str {
        match self {
            Counter::Organized => "organized",
            Counter::Held => "held",
            Counter::Refused => "refused",
            Counter::Matches => "matches_published",
        }
    }
}

pub(crate) fn bump(
    conn: &Connection,
    rule: &RuleRef,
    day: i64,
    counter: Counter,
) -> Result<(), Error> {
    let column = counter.column();
    conn.execute(
        &format!(
            "INSERT INTO phone_rule_counts(plugin_id,writer_device_id,utc_day,{column}) VALUES(?1,?2,?3,1) \
             ON CONFLICT(plugin_id,writer_device_id,utc_day) DO UPDATE SET {column}={column}+1"
        ),
        params![rule.plugin_id, rule.writer_device_id.to_string(), day],
    )?;
    Ok(())
}

fn matches_today(conn: &Connection, rule: &RuleRef, day: i64) -> Result<u32, Error> {
    let count: Option<i64> = conn
        .query_row(
            "SELECT matches_published FROM phone_rule_counts WHERE plugin_id=?1 AND writer_device_id=?2 AND utc_day=?3",
            params![rule.plugin_id, rule.writer_device_id.to_string(), day],
            |row| row.get(0),
        )
        .optional()?;
    Ok(u32::try_from(count.unwrap_or(0)).unwrap_or(u32::MAX))
}

/// Forgets send marks older than the retention window. Called once per settlement, not per command.
pub(crate) fn prune_marks(conn: &Connection, now_ms: i64) -> Result<(), Error> {
    conn.execute(
        "DELETE FROM phone_rule_send_marks WHERE at_ms<?",
        [now_ms.saturating_sub(MARK_RETENTION_MS)],
    )?;
    Ok(())
}

/// Records that `command_id` got `outcome` (`held` or `refused`). True only the first time that
/// outcome is recorded for the command, so a repeated call for it counts once while its mark is kept.
pub(crate) fn mark_once(
    conn: &Connection,
    command_id: CommandId,
    outcome: &str,
    now_ms: i64,
) -> Result<bool, Error> {
    let changed = conn.execute(
        "INSERT INTO phone_rule_send_marks(command_id,outcome,at_ms) VALUES(?1,?2,?3) \
         ON CONFLICT(command_id) DO UPDATE SET outcome=excluded.outcome,at_ms=excluded.at_ms \
         WHERE phone_rule_send_marks.outcome<>excluded.outcome",
        params![command_id.to_string(), outcome, now_ms],
    )?;
    Ok(changed > 0)
}

/// What a match record is about. The kind is part of the match identifier, so a message and a
/// command that share one UUID never collide.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Subject {
    Message(MessageId),
    Command(CommandId),
}

/// One match to publish: the rule that matched, its outcomes, and what it matched.
pub(crate) struct MatchSpec<'a> {
    pub(crate) rule: &'a RuleRef,
    pub(crate) trigger: &'static str,
    pub(crate) outcomes: Vec<String>,
    pub(crate) subject: Subject,
}

/// Publishes one match record unless the entry reached its daily cap or the record exists already.
/// True when a record was published.
pub(crate) fn publish_match(
    conn: &Connection,
    ctx: &Ctx,
    spec: MatchSpec<'_>,
    now_ms: i64,
) -> Result<bool, Error> {
    let day = utc_day(now_ms);
    if matches_today(conn, spec.rule, day)? >= MATCHES_PER_DAY {
        return Ok(false);
    }
    let match_id = match_id(
        ctx.device_id,
        spec.rule,
        spec.trigger,
        spec.subject,
        &spec.outcomes,
    );
    if match_exists(conn, match_id)? {
        return Ok(false);
    }
    let record = PhoneRuleMatchRecord {
        gateway_device_id: ctx.device_id,
        match_id,
        plugin_id: spec.rule.plugin_id.clone(),
        writer_device_id: spec.rule.writer_device_id,
        rule_id: spec.rule.rule_id.clone(),
        trigger: spec.trigger.to_owned(),
        outcomes: spec.outcomes,
        message_id: match spec.subject {
            Subject::Message(message) => Some(message),
            Subject::Command(_) => None,
        },
        command_id: match spec.subject {
            Subject::Command(command) => Some(command),
            Subject::Message(_) => None,
        },
        at_ms: now_ms,
    };
    enqueue_match(conn, ctx, &record)?;
    bump(conn, spec.rule, day, Counter::Matches)?;
    Ok(true)
}

fn match_exists(conn: &Connection, id: Uuid) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM phone_rule_matches WHERE match_id=?)",
        [id.to_string()],
        |row| row.get(0),
    )?)
}

/// A UUID v5 over (gateway, entry, rule, subject kind, subject) and, for `sendDispatch` matches,
/// the outcomes. A send rule's outcomes are its verdict (`held` or `refused`) and the verdict is
/// stable per (rule, subject): `held` replays as `held`, and a flip to `refused` is a genuinely new
/// publication rather than a duplicate of the prior held record. Folding the verdict into the id
/// therefore lets the refusal publish as a separate, newer record while still deduplicating
/// same-verdict replays.
///
/// Message rule outcomes vary with the prior state of the target (e.g. `archived` on the first pass
/// and `recorded` after the rule has already moved it), so they are deliberately not part of the id:
/// a replay must not publish a second record for the same subject. Once eviction has removed a row,
/// nothing in this module prevents a repeat.
fn match_id(
    gateway: DeviceId,
    rule: &RuleRef,
    trigger: &str,
    subject: Subject,
    outcomes: &[String],
) -> Uuid {
    let (kind, id) = match subject {
        Subject::Message(id) => ("message", id.to_string()),
        Subject::Command(id) => ("command", id.to_string()),
    };
    let name = if trigger == "sendDispatch" {
        format!(
            "{gateway}|{}|{}|{}|{kind}|{id}|{}",
            rule.plugin_id,
            rule.writer_device_id,
            rule.rule_id,
            outcomes.join(",")
        )
    } else {
        format!(
            "{gateway}|{}|{}|{}|{kind}|{id}",
            rule.plugin_id, rule.writer_device_id, rule.rule_id
        )
    };
    Uuid::new_v5(&MATCH_NAMESPACE, name.as_bytes())
}

pub(crate) fn stored_cursor(conn: &Connection, key: &str) -> Result<Option<i64>, Error> {
    Ok(get_meta(conn, key)?.and_then(|value| value.parse::<i64>().ok()))
}

/// Writes a cursor only when it moved, so a pass with nothing to do writes nothing.
pub(crate) fn store_cursor(conn: &Connection, key: &str, value: i64) -> Result<(), Error> {
    if stored_cursor(conn, key)? != Some(value) {
        crate::set_meta(conn, key, &value.to_string())?;
    }
    Ok(())
}

/// Moves a cursor forward only, so a pass that planned from an older cursor cannot move it back.
pub(crate) fn advance_cursor(conn: &Connection, key: &str, value: i64) -> Result<(), Error> {
    if stored_cursor(conn, key)?.is_none_or(|stored| value > stored) {
        crate::set_meta(conn, key, &value.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::phone_rules::schema;
    use crate::{EpochKeys, MessageId, VaultId};
    use std::collections::BTreeMap;

    const NOW: i64 = 1_800_000_000_000;

    #[test]
    fn publication_stops_at_the_daily_cap_for_one_entry_and_day() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE metadata(k TEXT PRIMARY KEY, v TEXT NOT NULL)")
            .unwrap();
        schema::initialize(&conn).unwrap();
        let rule = RuleRef {
            plugin_id: "dev.peppy.rules".into(),
            writer_device_id: DeviceId::new(),
            rule_id: "archive-known".into(),
            records_match: true,
        };
        conn.execute(
            "INSERT INTO phone_rule_counts(plugin_id,writer_device_id,utc_day,matches_published) VALUES(?,?,?,?)",
            params![
                rule.plugin_id,
                rule.writer_device_id.to_string(),
                utc_day(NOW),
                MATCHES_PER_DAY
            ],
        )
        .unwrap();
        let keys: BTreeMap<u32, EpochKeys> = BTreeMap::new();
        let ctx = Ctx {
            vault_id: VaultId::new(),
            device_id: DeviceId::new(),
            keys: &keys,
            active_epoch: None,
        };
        let spec = || MatchSpec {
            rule: &rule,
            trigger: "messageReceived",
            outcomes: vec!["recorded".into()],
            subject: Subject::Message(MessageId::new()),
        };

        assert!(!publish_match(&conn, &ctx, spec(), NOW).unwrap());
        assert!(matches!(
            publish_match(&conn, &ctx, spec(), NOW + DAY_MS),
            Err(Error::KeysUnavailable)
        ));
    }

    #[test]
    fn match_identifiers_are_stable_per_subject_and_differ_across_rules() {
        let gateway = DeviceId::new();
        let writer = DeviceId::new();
        let rule = |id: &str| RuleRef {
            plugin_id: "dev.peppy.rules".into(),
            writer_device_id: writer,
            rule_id: id.into(),
            records_match: true,
        };
        let first = Subject::Message(MessageId::new());
        let second = Subject::Message(MessageId::new());
        let recorded = vec!["recorded".to_owned()];
        let archived = vec!["archived".to_owned()];
        // Message-rule outcomes vary with the prior state of the target, so they are not part of
        // the id: an archived-then-recorded replay finds the same id as the original publication.
        assert_eq!(
            match_id(gateway, &rule("a"), "messageReceived", first, &archived),
            match_id(gateway, &rule("a"), "messageReceived", first, &recorded)
        );
        assert_ne!(
            match_id(gateway, &rule("a"), "messageReceived", first, &recorded),
            match_id(gateway, &rule("b"), "messageReceived", first, &recorded)
        );
        assert_ne!(
            match_id(gateway, &rule("a"), "messageReceived", first, &recorded),
            match_id(gateway, &rule("a"), "messageReceived", second, &recorded)
        );
    }

    #[test]
    fn a_send_verdict_distinguishes_a_held_match_from_a_refused_one() {
        let gateway = DeviceId::new();
        let rule = RuleRef {
            plugin_id: "dev.peppy.rules".into(),
            writer_device_id: DeviceId::new(),
            rule_id: "hold-or-refuse".into(),
            records_match: true,
        };
        let command = Subject::Command(CommandId::new());
        let held = vec!["held".to_owned()];
        let refused = vec!["refused".to_owned()];
        // A send rule's verdict is stable per (rule, subject): held replays as held, and a flip
        // to refused publishes as a separate, newer record.
        assert_eq!(
            match_id(gateway, &rule, "sendDispatch", command, &held),
            match_id(gateway, &rule, "sendDispatch", command, &held)
        );
        assert_ne!(
            match_id(gateway, &rule, "sendDispatch", command, &held),
            match_id(gateway, &rule, "sendDispatch", command, &refused)
        );
    }

    #[test]
    fn match_identifiers_are_uuid_v5_and_namespaced_by_subject_kind() {
        let gateway = DeviceId::new();
        let rule = RuleRef {
            plugin_id: "dev.peppy.rules".into(),
            writer_device_id: DeviceId::new(),
            rule_id: "a".into(),
            records_match: true,
        };
        let shared = Uuid::from_u128(9);
        let outcomes = vec!["refused".to_owned()];
        let as_message = match_id(
            gateway,
            &rule,
            "messageReceived",
            Subject::Message(MessageId(shared)),
            &outcomes,
        );
        let as_command = match_id(
            gateway,
            &rule,
            "sendDispatch",
            Subject::Command(CommandId(shared)),
            &outcomes,
        );
        assert_ne!(as_message, as_command);
        assert_eq!(as_message.get_version_num(), 5);
        assert_eq!(as_command.get_version_num(), 5);
        // The message id never folds in outcomes; the send id always does.
        let expected_message = Uuid::new_v5(
            &MATCH_NAMESPACE,
            format!(
                "{gateway}|{}|{}|a|message|{shared}",
                rule.plugin_id, rule.writer_device_id
            )
            .as_bytes(),
        );
        let expected_command = Uuid::new_v5(
            &MATCH_NAMESPACE,
            format!(
                "{gateway}|{}|{}|a|command|{shared}|refused",
                rule.plugin_id, rule.writer_device_id
            )
            .as_bytes(),
        );
        assert_eq!(as_message, expected_message);
        assert_eq!(as_command, expected_command);
    }

    #[test]
    fn extreme_clocks_do_not_panic_when_a_send_is_marked() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE metadata(k TEXT PRIMARY KEY, v TEXT NOT NULL)")
            .unwrap();
        schema::initialize(&conn).unwrap();
        assert!(mark_once(&conn, CommandId::new(), "held", i64::MIN).unwrap());
    }

    #[test]
    fn the_message_cursor_never_moves_backwards() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE metadata(k TEXT PRIMARY KEY, v TEXT NOT NULL)")
            .unwrap();
        advance_cursor(&conn, "phone_rules_message_cursor", 10).unwrap();
        advance_cursor(&conn, "phone_rules_message_cursor", 4).unwrap();
        assert_eq!(
            stored_cursor(&conn, "phone_rules_message_cursor").unwrap(),
            Some(10)
        );
    }
}
