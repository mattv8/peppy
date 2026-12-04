//! Shared local-state helpers for network records (LWW ordering, cursor-based authorization,
//! counters, timestamp bounds) and the read APIs.

use super::apply::StoredAttachment;
use super::payload::{
    NetworkConversationKind, NetworkDirection, NetworkParticipant, NetworkPlaceholder,
};
use crate::{Client, Error, notifications};
use peppy_domain::{ConversationId, MessageId};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Serialize, de::DeserializeOwned};
use uuid::Uuid;

/// The journal cursor used for records this device produces before they are journaled. It sorts
/// after every journaled registration, so local authorization sees the journaled history only (C1).
pub(crate) const LOCAL_CURSOR: i64 = i64::MAX;

/// Apply rejects a live or historical LWW timestamp more than this far ahead of the local clock (C5).
pub(crate) const APPLY_FUTURE_LIMIT_MS: i64 = 24 * 60 * 60 * 1000;

/// Produce refuses any `*_at_ms` more than this far ahead of the local clock (C5).
pub(crate) const PRODUCE_FUTURE_LIMIT_MS: i64 = 5 * 60 * 1000;

/// True when `timestamp` is further ahead of the local clock than `limit_ms` allows.
pub(crate) fn is_future(timestamp: i64, limit_ms: i64) -> bool {
    timestamp > notifications::now_ms().saturating_add(limit_ms)
}

/// SQL predicate: the incoming row (`excluded`) orders after the stored row by
/// `(timestamp, producer, sequence)`, compared lexicographically (ADR A8).
pub(crate) fn newer_than(table: &str, timestamp: &str, producer: &str, sequence: &str) -> String {
    format!(
        "excluded.{timestamp} > {table}.{timestamp} OR (excluded.{timestamp} = {table}.{timestamp} AND (excluded.{producer} > {table}.{producer} OR (excluded.{producer} = {table}.{producer} AND excluded.{sequence} > {table}.{sequence})))"
    )
}

/// Whether a local write at `timestamp` by `own` beats `stored` (`(timestamp, producer)`).
/// Equal producers are the same device, whose next sequence is always larger.
pub(crate) fn local_wins(stored: Option<(i64, String)>, timestamp: i64, own: &str) -> bool {
    match stored {
        None => true,
        Some((stored_timestamp, producer)) => {
            (timestamp, own) >= (stored_timestamp, producer.as_str())
        }
    }
}

/// The journal cursor of the registration that authorizes `connector` for `network` at `cursor`
/// (C1). The effective registration is the one with the greatest cursor below `cursor`; it must
/// list `network` and must not be revoked. Later registrations never change earlier records.
pub(crate) fn authorizing_registration(
    conn: &Connection,
    connector: &str,
    network: &str,
    cursor: i64,
) -> Result<Option<i64>, Error> {
    let effective: Option<(i64, String, bool)> = conn
        .query_row(
            "SELECT cursor,networks_json,revoked FROM network_connector_registrations \
             WHERE connector_device_id=? AND cursor<? ORDER BY cursor DESC LIMIT 1",
            params![connector, cursor],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((registered, networks_json, revoked)) = effective else {
        return Ok(None);
    };
    let networks: Vec<String> =
        serde_json::from_str(&networks_json).map_err(|_| Error::Database)?;
    Ok((!revoked && networks.iter().any(|listed| listed == network)).then_some(registered))
}

/// Serializes a wire enum to its snake_case string form.
pub(crate) fn wire_string<T: Serialize>(value: &T) -> Result<String, Error> {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .ok_or(Error::Database)
}

/// Parses a stored wire string back into its enum.
pub(crate) fn from_wire<T: DeserializeOwned>(value: &str) -> Result<T, Error> {
    serde_json::from_value(serde_json::Value::String(value.to_owned())).map_err(|_| Error::Database)
}

/// A projected message as the read APIs return it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkConversationView {
    pub conversation_id: ConversationId,
    pub network: String,
    pub account_id: String,
    pub remote_ref: String,
    pub kind: NetworkConversationKind,
    pub title: String,
    pub participants: Vec<NetworkParticipant>,
    pub ephemeral_timer_s: Option<u32>,
    pub updated_at_ms: i64,
    pub unread_count: u64,
}

/// A projected message as the read APIs return it. `send_state` and `send_refusal` are the wire
/// strings of the linked send request, when there is one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkMessageView {
    pub message_id: MessageId,
    pub local_order: i64,
    pub conversation_id: ConversationId,
    pub network: String,
    pub account_id: String,
    pub remote_id: String,
    pub request_id: Option<Uuid>,
    pub direction: NetworkDirection,
    pub sender_ref: String,
    pub sender_name: Option<String>,
    pub body: String,
    pub reply_to_remote_id: Option<String>,
    pub sent_at_ms: i64,
    pub attachments: Vec<StoredAttachment>,
    pub placeholder: NetworkPlaceholder,
    pub imported: bool,
    pub deleted: bool,
    pub edited: bool,
    pub send_state: Option<String>,
    pub send_refusal: Option<String>,
}

impl Client {
    /// Network conversations whose connector has a registration row, newest first. Unread counts
    /// are incoming messages after the conversation's read watermark.
    pub fn network_conversations(&self) -> Result<Vec<NetworkConversationView>, Error> {
        let guard = self.lock()?;
        let sql = String::from(
            "SELECT c.conversation_id,c.network,c.account_id,c.remote_ref,c.kind,c.title,c.participants_json,c.ephemeral_timer_s,c.updated_at_ms,
             (SELECT COUNT(*) FROM network_messages m WHERE m.conversation_id=c.conversation_id AND m.direction='incoming' AND m.deleted=0
              AND (w.conversation_id IS NULL OR m.sent_at_ms > w.read_through_sort_ms))
             FROM network_conversations c LEFT JOIN network_read_watermarks w ON w.conversation_id=c.conversation_id
             ORDER BY c.updated_at_ms DESC, c.conversation_id"
        );
        let mut statement = guard.conn.prepare(&sql)?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, Option<u32>>(7)?,
                row.get::<_, i64>(8)?,
                row.get::<_, u64>(9)?,
            ))
        })?;
        rows.map(|row| {
            let (
                id,
                network,
                account_id,
                remote_ref,
                kind,
                title,
                participants,
                timer,
                updated,
                unread,
            ) = row?;
            Ok(NetworkConversationView {
                conversation_id: id.parse().map_err(|_| Error::Database)?,
                network,
                account_id,
                remote_ref,
                kind: from_wire(&kind)?,
                title,
                participants: serde_json::from_str(&participants).map_err(|_| Error::Database)?,
                ephemeral_timer_s: timer,
                updated_at_ms: updated,
                unread_count: unread,
            })
        })
        .collect()
    }

    /// One page of a network conversation, newest first. `before` is the `(sent_at_ms,
    /// local_order)` of the last row of the previous page; `None` starts at the newest message.
    pub fn network_messages_page(
        &self,
        conversation_id: ConversationId,
        before: Option<(i64, i64)>,
        limit: u32,
    ) -> Result<Vec<NetworkMessageView>, Error> {
        let guard = self.lock()?;
        let (before_sent, before_order) = before.unwrap_or((i64::MAX, i64::MAX));
        let sql = "SELECT m.message_id,m.local_order,m.conversation_id,m.network,m.account_id,m.remote_id,m.request_id,m.direction,
             m.sender_ref,m.sender_name,m.body,m.reply_to_remote_id,m.sent_at_ms,m.attachments_json,m.placeholder,m.imported,
             m.deleted,m.edited,r.state,r.refusal
             FROM network_messages m LEFT JOIN network_send_requests r ON r.request_id=m.request_id
             WHERE m.conversation_id=? AND (m.sent_at_ms < ? OR (m.sent_at_ms = ? AND m.local_order < ?))
             ORDER BY m.sent_at_ms DESC, m.local_order DESC LIMIT ?";
        let mut statement = guard.conn.prepare(sql)?;
        let rows = statement.query_map(
            params![
                conversation_id.to_string(),
                before_sent,
                before_sent,
                before_order,
                i64::from(limit.clamp(1, 100))
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, Option<String>>(9)?,
                    row.get::<_, String>(10)?,
                    row.get::<_, Option<String>>(11)?,
                    row.get::<_, i64>(12)?,
                    row.get::<_, String>(13)?,
                    row.get::<_, String>(14)?,
                    row.get::<_, bool>(15)?,
                    row.get::<_, bool>(16)?,
                    row.get::<_, bool>(17)?,
                    row.get::<_, Option<String>>(18)?,
                    row.get::<_, Option<String>>(19)?,
                ))
            },
        )?;
        rows.map(|row| {
            let r = row?;
            Ok(NetworkMessageView {
                message_id: r.0.parse().map_err(|_| Error::Database)?,
                local_order: r.1,
                conversation_id: r.2.parse().map_err(|_| Error::Database)?,
                network: r.3,
                account_id: r.4,
                remote_id: r.5,
                request_id: r
                    .6
                    .map(|id| id.parse::<Uuid>())
                    .transpose()
                    .map_err(|_| Error::Database)?,
                direction: from_wire(&r.7)?,
                sender_ref: r.8,
                sender_name: r.9,
                body: r.10,
                reply_to_remote_id: r.11,
                sent_at_ms: r.12,
                attachments: serde_json::from_str(&r.13).map_err(|_| Error::Database)?,
                placeholder: from_wire(&r.14)?,
                imported: r.15,
                deleted: r.16,
                edited: r.17,
                send_state: r.18,
                send_refusal: r.19,
            })
        })
        .collect()
    }
}
