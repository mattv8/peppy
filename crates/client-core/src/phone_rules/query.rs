//! Read APIs for phone rules. A desktop sees the gateways it can write to, its own rule sets with
//! the gateway's reported status, and the matches the gateway reported for them.

use super::payload::{PhoneRuleMatchRecord, PhoneRuleStateEntry};
use crate::{Client, DeviceId, Error};
use peppy_domain::{CommandId, MessageId};
use peppy_phone_rules::{RuleSet, validate_rule_set};
use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

/// This device's stored rule set for one gateway and plugin.
pub(crate) struct StoredRule {
    pub(crate) plugin_name: String,
    pub(crate) revision: u64,
    pub(crate) withdrawn: bool,
    pub(crate) rule_set: serde_json::Value,
}

pub(crate) fn stored_rule(
    conn: &Connection,
    gateway: DeviceId,
    plugin_id: &str,
    writer: DeviceId,
) -> Result<Option<StoredRule>, Error> {
    let row: Option<(String, i64, bool, String)> = conn
        .query_row(
            "SELECT plugin_name,logical_revision,withdrawn,rule_set_json FROM phone_rule_sets \
             WHERE gateway_device_id=? AND plugin_id=? AND writer_device_id=?",
            params![gateway.to_string(), plugin_id, writer.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    row.map(|(plugin_name, revision, withdrawn, json)| {
        Ok(StoredRule {
            plugin_name,
            revision: u64::try_from(revision).map_err(|_| Error::Database)?,
            withdrawn,
            rule_set: serde_json::from_str(&json).map_err(|_| Error::Database)?,
        })
    })
    .transpose()
}

/// The gateway's last reported master switch and entries.
fn gateway_state(
    conn: &Connection,
    gateway: DeviceId,
) -> Result<Option<(bool, Vec<PhoneRuleStateEntry>)>, Error> {
    let row: Option<(bool, String)> = conn
        .query_row(
            "SELECT master_enabled,entries_json FROM phone_rule_states WHERE gateway_device_id=?",
            [gateway.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    row.map(|(master, json)| {
        Ok((
            master,
            serde_json::from_str(&json).map_err(|_| Error::Database)?,
        ))
    })
    .transpose()
}

/// This device's own rule set for one gateway and plugin, as the gateway last reported it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhoneRuleSetView {
    pub plugin_name: String,
    pub logical_revision: u64,
    pub withdrawn: bool,
    /// None when withdrawn or when the stored JSON is not a valid rule set.
    pub rule_set: Option<RuleSet>,
    /// The gateway's reported status for exactly this revision, when it has reported one.
    pub status: Option<String>,
    /// The gateway's master switch as last reported.
    pub master_enabled: Option<bool>,
}

fn usable_rule_set(stored: &StoredRule) -> Option<RuleSet> {
    if stored.withdrawn {
        return None;
    }
    serde_json::from_value::<RuleSet>(stored.rule_set.clone())
        .ok()
        .filter(|set| validate_rule_set(set).is_ok())
}

fn reported_status(
    entries: &[PhoneRuleStateEntry],
    plugin_id: &str,
    writer: DeviceId,
    revision: u64,
) -> Option<String> {
    entries
        .iter()
        .find(|entry| {
            entry.plugin_id == plugin_id
                && entry.writer_device_id == writer
                && entry.logical_revision == revision
        })
        .map(|entry| entry.status.clone())
}

/// A stored match row, before its identifiers are parsed.
struct MatchRow {
    match_id: String,
    plugin_id: String,
    writer: String,
    rule_id: String,
    trigger: String,
    outcomes_json: String,
    message_id: Option<String>,
    command_id: Option<String>,
    at_ms: i64,
}

fn match_record(gateway: DeviceId, row: MatchRow) -> Result<PhoneRuleMatchRecord, Error> {
    let parse = |text: &str| Uuid::parse_str(text).map_err(|_| Error::Database);
    Ok(PhoneRuleMatchRecord {
        gateway_device_id: gateway,
        match_id: parse(&row.match_id)?,
        plugin_id: row.plugin_id,
        writer_device_id: DeviceId(parse(&row.writer)?),
        rule_id: row.rule_id,
        trigger: row.trigger,
        outcomes: serde_json::from_str(&row.outcomes_json).map_err(|_| Error::Database)?,
        message_id: row
            .message_id
            .as_deref()
            .map(|text| parse(text).map(MessageId))
            .transpose()?,
        command_id: row
            .command_id
            .as_deref()
            .map(|text| parse(text).map(CommandId))
            .transpose()?,
        at_ms: row.at_ms,
    })
}

impl Client {
    /// Live rule sets written by this device, including gateways without a current capability.
    pub fn phone_rule_sets_written(&self) -> Result<Vec<(DeviceId, String)>, Error> {
        let guard = self.lock()?;
        let mut statement = guard.conn.prepare(
            "SELECT gateway_device_id, plugin_id FROM phone_rule_sets \
             WHERE writer_device_id=? AND withdrawn=0 ORDER BY gateway_device_id, plugin_id",
        )?;
        let rows = statement.query_map([guard.config.device_id.to_string()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        rows.map(|row| {
            let (gateway, plugin_id) = row?;
            Ok((
                gateway.parse::<DeviceId>().map_err(|_| Error::Database)?,
                plugin_id,
            ))
        })
        .collect()
    }

    /// Devices whose phone-rules capability this client holds, sorted by id.
    pub fn phone_rule_gateways(&self) -> Result<Vec<DeviceId>, Error> {
        let guard = self.lock()?;
        let mut statement = guard
            .conn
            .prepare("SELECT device_id FROM phone_rules_capabilities ORDER BY device_id")?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        rows.map(|row| {
            let text = row?;
            text.parse::<DeviceId>().map_err(|_| Error::Database)
        })
        .collect()
    }

    /// This device's own row for one gateway and plugin, with the gateway's reported status.
    pub fn phone_rule_set(
        &self,
        gateway: DeviceId,
        plugin_id: &str,
    ) -> Result<Option<PhoneRuleSetView>, Error> {
        let guard = self.lock()?;
        let own = guard.config.device_id;
        let Some(stored) = stored_rule(&guard.conn, gateway, plugin_id, own)? else {
            return Ok(None);
        };
        let state = gateway_state(&guard.conn, gateway)?;
        let status = state
            .as_ref()
            .and_then(|(_, entries)| reported_status(entries, plugin_id, own, stored.revision));
        Ok(Some(PhoneRuleSetView {
            plugin_name: stored.plugin_name.clone(),
            logical_revision: stored.revision,
            withdrawn: stored.withdrawn,
            rule_set: usable_rule_set(&stored),
            status,
            master_enabled: state.map(|(master, _)| master),
        }))
    }

    /// Matches the gateway reported for this device's rule set, newest first. `before` is the
    /// `(at_ms, match_id)` of the last item of the previous page. `limit` is 1 to 100.
    pub fn phone_rule_matches(
        &self,
        gateway: DeviceId,
        plugin_id: &str,
        before: Option<(i64, Uuid)>,
        limit: u32,
    ) -> Result<Vec<PhoneRuleMatchRecord>, Error> {
        if !(1..=100).contains(&limit) {
            return Err(Error::InvalidRequest("phone rule match limit"));
        }
        let guard = self.lock()?;
        let own = guard.config.device_id.to_string();
        let (before_at, before_id) = match before {
            Some((at_ms, id)) => (Some(at_ms), Some(id.to_string())),
            None => (None, None),
        };
        let mut statement = guard.conn.prepare(
            "SELECT match_id,plugin_id,writer_device_id,rule_id,trigger,outcomes_json,message_id,command_id,at_ms \
             FROM phone_rule_matches \
             WHERE gateway_device_id=?1 AND plugin_id=?2 AND writer_device_id=?3 \
             AND (?4 IS NULL OR at_ms<?4 OR (at_ms=?4 AND match_id<?5)) \
             ORDER BY at_ms DESC, match_id DESC LIMIT ?6",
        )?;
        let rows = statement.query_map(
            params![
                gateway.to_string(),
                plugin_id,
                own,
                before_at,
                before_id,
                i64::from(limit),
            ],
            |row| {
                Ok(MatchRow {
                    match_id: row.get(0)?,
                    plugin_id: row.get(1)?,
                    writer: row.get(2)?,
                    rule_id: row.get(3)?,
                    trigger: row.get(4)?,
                    outcomes_json: row.get(5)?,
                    message_id: row.get(6)?,
                    command_id: row.get(7)?,
                    at_ms: row.get(8)?,
                })
            },
        )?;
        rows.map(|row| match_record(gateway, row?)).collect()
    }
}
