//! Active phone rules on this gateway, and the send verdict every send admission consults.
//! The verdict is read-only; settlement and the message pass decide what to do with it.

use crate::{CommandId, DeviceId, Error, MessagePayload, Transport, decode, get_meta, parse};
use peppy_phone_rules::{
    Action, MessageFacts, PhoneFacts, RuleSet, RuleTransport, Trigger, local_time, rule_matches,
};
use rusqlite::{Connection, OptionalExtension, params};

/// Entries evaluated on one gateway. Further switched-on, valid entries report `over_limit`.
pub(crate) const MAX_ACTIVE_ENTRIES: usize = 16;
/// Candidate messages the message pass handles per call.
pub(crate) const MESSAGE_BATCH: usize = 20;
/// Rows the message pass reads per call, candidate or not.
pub(crate) const MESSAGE_SCAN_ROWS: usize = 200;
/// A message older than this, relative to the pass, never fires a rule.
pub(crate) const MESSAGE_FRESHNESS_MS: i64 = 24 * 60 * 60_000;
/// Match records per (entry, UTC day).
pub(crate) const MATCHES_PER_DAY: u32 = 200;
pub(crate) const MASTER_KEY: &str = "phone_rules_master";
pub(crate) const UTC_OFFSET_KEY: &str = "phone_rules_utc_offset";

/// One entry the gateway evaluates: a valid, switched-on rule set addressed to this gateway.
pub(crate) struct ActiveEntry {
    pub(crate) plugin_id: String,
    pub(crate) writer: DeviceId,
    pub(crate) revision: u64,
    pub(crate) sequence: i64,
    pub(crate) rules: RuleSet,
    pub(crate) notified: bool,
}

/// The rule that decided a send verdict.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RuleRef {
    pub(crate) plugin_id: String,
    pub(crate) writer_device_id: DeviceId,
    pub(crate) rule_id: String,
    pub(crate) records_match: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SendVerdict {
    Proceed,
    Hold(RuleRef),
    Refuse(RuleRef),
}

pub(crate) fn master_enabled(conn: &Connection) -> Result<bool, Error> {
    Ok(get_meta(conn, MASTER_KEY)?.as_deref() != Some("0"))
}

pub(crate) fn utc_offset(conn: &Connection) -> Result<Option<i32>, Error> {
    Ok(get_meta(conn, UTC_OFFSET_KEY)?.and_then(|value| value.parse::<i32>().ok()))
}

pub(crate) fn parse_device(text: &str) -> Result<DeviceId, Error> {
    text.parse::<DeviceId>().map_err(|_| Error::Database)
}

/// The rows that are evaluated on this gateway, in (plugin id, writer device id) order, at most
/// `MAX_ACTIVE_ENTRIES`. Shared by the full read and the metadata-only read, so both see one set.
const ACTIVE_ROWS: &str = "FROM phone_rule_sets s LEFT JOIN phone_rule_local l \
    ON l.plugin_id=s.plugin_id AND l.writer_device_id=s.writer_device_id \
    WHERE s.gateway_device_id=?1 AND s.withdrawn=0 AND s.valid=1 AND COALESCE(l.enabled,1)=1 \
    ORDER BY s.plugin_id,s.writer_device_id LIMIT ?2";

/// The entries this gateway evaluates, in (plugin id, writer device id) order. Empty without a
/// query when the master switch is off. One indexed query; at most `MAX_ACTIVE_ENTRIES` rows.
pub(crate) fn active_entries(
    conn: &Connection,
    gateway: DeviceId,
) -> Result<Vec<ActiveEntry>, Error> {
    if !master_enabled(conn)? {
        return Ok(Vec::new());
    }
    let mut statement = conn.prepare(&format!(
        "SELECT s.plugin_id,s.writer_device_id,s.rule_set_json,COALESCE(l.send_power_notified,0),s.logical_revision,s.producer_sequence {ACTIVE_ROWS}"
    ))?;
    let rows = statement
        .query_map(
            params![gateway.to_string(), MAX_ACTIVE_ENTRIES as i64],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, bool>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                ))
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    rows.into_iter()
        .map(|(plugin_id, writer, json, notified, revision, sequence)| {
            Ok(ActiveEntry {
                plugin_id,
                writer: parse_device(&writer)?,
                revision: u64::try_from(revision).map_err(|_| Error::Database)?,
                sequence,
                rules: serde_json::from_str(&json).map_err(|_| Error::Database)?,
                notified,
            })
        })
        .collect()
}

/// The identity of one evaluated row: which entry it is, and which document it is. Read without
/// the rule JSON, so a recheck can compare it with a plan at no parsing cost.
pub(crate) struct ActiveIdentity {
    pub(crate) plugin_id: String,
    pub(crate) writer: String,
    pub(crate) revision: i64,
    pub(crate) sequence: i64,
}

/// The same rows `active_entries` evaluates, metadata only, read in one query.
pub(crate) fn active_identities(
    conn: &Connection,
    gateway: DeviceId,
) -> Result<Vec<ActiveIdentity>, Error> {
    if !master_enabled(conn)? {
        return Ok(Vec::new());
    }
    let mut statement = conn.prepare(&format!(
        "SELECT s.plugin_id,s.writer_device_id,s.logical_revision,s.producer_sequence {ACTIVE_ROWS}"
    ))?;
    let rows = statement.query_map(
        params![gateway.to_string(), MAX_ACTIVE_ENTRIES as i64],
        |row| {
            Ok(ActiveIdentity {
                plugin_id: row.get(0)?,
                writer: row.get(1)?,
                revision: row.get(2)?,
                sequence: row.get(3)?,
            })
        },
    )?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

fn rule_transport(transport: Transport) -> RuleTransport {
    match transport {
        Transport::Sms => RuleTransport::Sms,
        Transport::Mms => RuleTransport::Mms,
        Transport::Rcs => RuleTransport::Rcs,
    }
}

/// The send-gating rules this gateway evaluates, loaded once per listing or settlement pass.
pub(crate) struct SendRules {
    entries: Vec<ActiveEntry>,
    phone: PhoneFacts,
}

impl SendRules {
    pub(crate) fn load(conn: &Connection, gateway: DeviceId, now_ms: i64) -> Result<Self, Error> {
        let entries: Vec<ActiveEntry> = active_entries(conn, gateway)?
            .into_iter()
            .filter(|entry| entry.rules.gates_sends())
            .collect();
        let phone = if entries.is_empty() {
            PhoneFacts::default()
        } else {
            PhoneFacts {
                local_time: utc_offset(conn)?.map(|offset| local_time(now_ms, offset)),
            }
        };
        Ok(Self { entries, phone })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// True when a rule holds or refuses this command. Reads nothing when no rule gates sends.
    pub(crate) fn fenced(&self, conn: &Connection, command_id: CommandId) -> Result<bool, Error> {
        Ok(!self.is_empty() && self.verdict(conn, command_id)? != SendVerdict::Proceed)
    }

    /// As `fenced`, for a command whose payload a listing has already decoded. Only the in-flight
    /// check is read from the database.
    pub(crate) fn fenced_message(
        &self,
        conn: &Connection,
        command_id: CommandId,
        message: &MessagePayload,
    ) -> Result<bool, Error> {
        if self.is_empty() || command_in_flight(conn, command_id)? {
            return Ok(false);
        }
        Ok(self.verdict_for(message) != SendVerdict::Proceed)
    }

    /// The verdict for one command. Proceed when no rule gates sends, when the command is unknown,
    /// or when it is already attempted or admitted on the RCS media path: by then it is too late.
    pub(crate) fn verdict(
        &self,
        conn: &Connection,
        command_id: CommandId,
    ) -> Result<SendVerdict, Error> {
        if self.is_empty() || command_in_flight(conn, command_id)? {
            return Ok(SendVerdict::Proceed);
        }
        let Some(payload) = command_payload(conn, command_id)? else {
            return Ok(SendVerdict::Proceed);
        };
        let message: MessagePayload = decode(payload.as_bytes())?;
        Ok(self.verdict_for(&message))
    }

    fn verdict_for(&self, message: &MessagePayload) -> SendVerdict {
        let addresses: Vec<&str> = message.recipients.iter().map(String::as_str).collect();
        let facts = MessageFacts {
            trigger: Trigger::SendDispatch,
            addresses: &addresses,
            body: &message.body,
            transport: rule_transport(message.transport),
        };
        if let Some(rule) = self.first_match(Action::RefuseSend, &facts) {
            return SendVerdict::Refuse(rule);
        }
        match self.first_match(Action::HoldSend, &facts) {
            Some(rule) => SendVerdict::Hold(rule),
            None => SendVerdict::Proceed,
        }
    }

    fn first_match(&self, action: Action, facts: &MessageFacts<'_>) -> Option<RuleRef> {
        self.entries.iter().find_map(|entry| {
            entry
                .rules
                .rules
                .iter()
                .find(|rule| {
                    rule.actions.contains(&action) && rule_matches(rule, facts, &self.phone)
                })
                .map(|rule| RuleRef {
                    plugin_id: entry.plugin_id.clone(),
                    writer_device_id: entry.writer,
                    rule_id: rule.id.clone(),
                    records_match: rule.actions.contains(&Action::RecordMatch),
                })
        })
    }
}

/// True when the command has an attempt row, or an RCS media row that was admitted or attempted.
/// Mirrors the media half of the cancellation fence's "too late" test.
fn command_in_flight(conn: &Connection, command_id: CommandId) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM attempts WHERE command_id=?1) OR EXISTS(\
         SELECT 1 FROM rcs_media_send_ledger WHERE command_id=?1 AND \
         (permit_at_ms IS NOT NULL OR state IN ('admitted','committed','submitted','outcome_unknown','accepted')))",
        [command_id.to_string()],
        |row| row.get(0),
    )?)
}

fn command_payload(conn: &Connection, command_id: CommandId) -> Result<Option<String>, Error> {
    Ok(conn
        .query_row(
            "SELECT payload FROM command_ledger WHERE command_id=?",
            [command_id.to_string()],
            |row| row.get(0),
        )
        .optional()?)
}

/// Read-only verdict for one ledgered command on `gateway` at `now_ms`.
pub(crate) fn send_verdict(
    conn: &Connection,
    device_id: &DeviceId,
    command_id: CommandId,
    now_ms: i64,
) -> Result<SendVerdict, Error> {
    SendRules::load(conn, *device_id, now_ms)?.verdict(conn, command_id)
}

/// True when a rule holds or refuses this command, so no admission may start it.
pub(crate) fn send_fenced(
    conn: &Connection,
    device_id: &DeviceId,
    command_id: CommandId,
    now_ms: i64,
) -> Result<bool, Error> {
    Ok(send_verdict(conn, device_id, command_id, now_ms)? != SendVerdict::Proceed)
}

/// True when some never-attempted command of the active epoch is held or refused. Commands are
/// streamed, and the scan stops at the first one that is fenced.
pub(crate) fn any_fenced(
    conn: &Connection,
    gateway: DeviceId,
    epoch: Option<u32>,
    now_ms: i64,
) -> Result<bool, Error> {
    let Some(epoch) = epoch else {
        return Ok(false);
    };
    if !may_gate_sends(conn, gateway)? {
        return Ok(false);
    }
    let rules = SendRules::load(conn, gateway, now_ms)?;
    if rules.is_empty() {
        return Ok(false);
    }
    let mut statement = conn.prepare(
        "SELECT l.command_id FROM command_ledger l WHERE l.historical=0 AND l.retired=0 AND l.key_epoch=?1 \
         AND NOT EXISTS(SELECT 1 FROM attempts a WHERE a.command_id=l.command_id) ORDER BY l.local_order",
    )?;
    let mut rows = statement.query([epoch])?;
    while let Some(row) = rows.next()? {
        let command_id = parse(&row.get::<_, String>(0)?)?;
        if rules.verdict(conn, command_id)? != SendVerdict::Proceed {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A cheap pre-check that is approximate: a valid rule set that names a send action as a substring
/// can pass it while gating nothing, and then parses without a verdict. It never changes the result,
/// only the cost.
fn may_gate_sends(conn: &Connection, gateway: DeviceId) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM phone_rule_sets WHERE gateway_device_id=?1 AND withdrawn=0 AND valid=1 \
         AND (rule_set_json LIKE '%holdSend%' OR rule_set_json LIKE '%refuseSend%'))",
        [gateway.to_string()],
        |row| row.get(0),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::phone_rules::schema;
    use serde_json::json;

    const GATEWAY: &str = "11111111-1111-4111-8111-111111111111";

    fn memory() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE metadata(k TEXT PRIMARY KEY, v TEXT NOT NULL)")
            .unwrap();
        schema::initialize(&conn).unwrap();
        conn
    }

    fn writer(n: u32) -> String {
        format!("00000000-0000-4000-8000-{n:012}")
    }

    /// Inserts a valid, non-withdrawn rule set for entry `n` with one refusing rule.
    fn insert_entry(conn: &Connection, plugin: &str, n: u32, valid: bool) {
        let set = json!({"rules": [{
            "id": "refuse-known",
            "trigger": "sendDispatch",
            "conditions": [{"type": "address", "anyOf": ["+15555550100"]}],
            "actions": ["refuseSend"]
        }]});
        conn.execute(
            "INSERT INTO phone_rule_sets(gateway_device_id,plugin_id,writer_device_id,plugin_name,logical_revision,producer_sequence,withdrawn,valid,rule_set_json) VALUES(?,?,?,?,1,1,0,?,?)",
            params![GATEWAY, plugin, writer(n), "Rules", valid, set.to_string()],
        )
        .unwrap();
    }

    fn gateway() -> DeviceId {
        GATEWAY.parse().unwrap()
    }

    #[test]
    fn seventeenth_valid_entry_is_not_evaluated_and_invalid_entries_do_not_count() {
        let conn = memory();
        for n in 0..17 {
            insert_entry(&conn, &format!("dev.peppy.p{n:02}"), n, true);
        }
        insert_entry(&conn, "dev.peppy.a-invalid", 99, false);
        let active = active_entries(&conn, gateway()).unwrap();
        assert_eq!(active.len(), MAX_ACTIVE_ENTRIES);
        assert_eq!(active.last().unwrap().plugin_id, "dev.peppy.p15");
        assert!(
            active
                .iter()
                .all(|entry| entry.plugin_id != "dev.peppy.p16")
        );
    }

    #[test]
    fn switched_off_master_or_entry_loads_nothing() {
        let conn = memory();
        insert_entry(&conn, "dev.peppy.rules", 1, true);
        assert_eq!(active_entries(&conn, gateway()).unwrap().len(), 1);
        conn.execute(
            "INSERT INTO phone_rule_local(plugin_id,writer_device_id,enabled) VALUES(?,?,0)",
            params!["dev.peppy.rules", writer(1)],
        )
        .unwrap();
        assert!(active_entries(&conn, gateway()).unwrap().is_empty());
        conn.execute("DELETE FROM phone_rule_local", []).unwrap();
        conn.execute(
            "INSERT INTO metadata(k,v) VALUES('phone_rules_master','0')",
            [],
        )
        .unwrap();
        assert!(active_entries(&conn, gateway()).unwrap().is_empty());
    }
}
