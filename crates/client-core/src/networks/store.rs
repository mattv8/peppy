//! Shared local-state helpers for network records (LWW ordering, cursor-based authorization,
//! counters, timestamp bounds) and the read APIs.

use super::apply::StoredAttachment;
use super::payload::{
    NetworkConversationKind, NetworkDirection, NetworkParticipant, NetworkPlaceholder,
    NetworkReaction, network_message_id,
};
use crate::{Client, Error, notifications};
use peppy_domain::{ConversationId, MessageId};
use rusqlite::{Connection, OptionalExtension, ToSql, params};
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

/// A network conversation as the read APIs return it. `preview` is the newest undeleted message body.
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
    pub preview: Option<String>,
}

/// A projected message as the read APIs return it. `send_state` and `send_refusal` are the wire
/// strings of the linked send request, when there is one. `reactions` is the message's full set.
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
    pub reactions: Vec<NetworkReaction>,
}

/// The message a reply names, looked up by its remote id inside one conversation. An unloaded
/// target is `available: false` and still carries its derived id (ADR A2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkReplyTarget {
    pub message_id: MessageId,
    pub available: bool,
    pub direction: Option<NetworkDirection>,
    pub sender_ref: Option<String>,
    /// `None` when the target is unloaded or deleted.
    pub body: Option<String>,
}

/// A message window over a network conversation, in ascending `(sent_at_ms, local_order)` order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkWindow {
    pub messages: Vec<NetworkMessageView>,
    pub has_older: bool,
    pub has_newer: bool,
}

/// Where a network window is anchored. Mirrors the carrier `MessageWindowRequest`.
pub(crate) enum NetworkWindowAnchor {
    Around(MessageId),
    Older(MessageId),
    Newer(MessageId),
    Refresh(Vec<MessageId>),
}

/// Column list shared by every network message read. Column 20 is the message's reactions JSON.
const MESSAGE_COLUMNS: &str = "m.message_id,m.local_order,m.conversation_id,m.network,m.account_id,m.remote_id,m.request_id,m.direction,
     m.sender_ref,m.sender_name,m.body,m.reply_to_remote_id,m.sent_at_ms,m.attachments_json,m.placeholder,m.imported,
     m.deleted,m.edited,r.state,r.refusal,(SELECT x.reactions_json FROM network_reactions x WHERE x.message_id=m.message_id)";

/// The `SELECT` for network messages. Callers add the filter, order and limit.
fn message_select(filter: &str, order: &str) -> String {
    format!(
        "SELECT {MESSAGE_COLUMNS} FROM network_messages m LEFT JOIN network_send_requests r ON r.request_id=m.request_id \
         WHERE {filter} ORDER BY {order}"
    )
}

type MessageRow = (
    String,
    i64,
    String,
    String,
    String,
    String,
    Option<String>,
    String,
    String,
    Option<String>,
    String,
    Option<String>,
    i64,
    String,
    String,
    bool,
    bool,
    bool,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn message_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MessageRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
        row.get(9)?,
        row.get(10)?,
        row.get(11)?,
        row.get(12)?,
        row.get(13)?,
        row.get(14)?,
        row.get(15)?,
        row.get(16)?,
        row.get(17)?,
        row.get(18)?,
        row.get(19)?,
        row.get(20)?,
    ))
}

fn load_messages(
    conn: &Connection,
    sql: &str,
    params: &[&dyn ToSql],
) -> Result<Vec<NetworkMessageView>, Error> {
    let mut statement = conn.prepare(sql)?;
    let rows = statement.query_map(params, message_row)?;
    rows.map(|row| {
        let r = row?;
        let reactions: Option<String> = r.20;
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
            reactions: match reactions {
                Some(json) => serde_json::from_str(&json).map_err(|_| Error::Database)?,
                None => Vec::new(),
            },
        })
    })
    .collect()
}

/// Whether `conversation` is a network conversation (carrier ids never are).
pub(crate) fn is_network_conversation(
    conn: &Connection,
    conversation: ConversationId,
) -> Result<bool, Error> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM network_conversations WHERE conversation_id=?",
            [conversation.to_string()],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// The `(sent_at_ms, local_order)` key of a message in a conversation, or `NotFound`.
fn message_key(
    conn: &Connection,
    conversation: ConversationId,
    message: MessageId,
) -> Result<(i64, i64), Error> {
    conn.query_row(
        "SELECT sent_at_ms,local_order FROM network_messages WHERE message_id=? AND conversation_id=?",
        params![message.to_string(), conversation.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()?
    .ok_or(Error::NotFound)
}

/// Whether a message of `conversation` exists strictly after (`newer`) or before the given key.
fn edge_exists(
    conn: &Connection,
    conversation: ConversationId,
    key: (i64, i64),
    newer: bool,
) -> Result<bool, Error> {
    let comparator = if newer { ">" } else { "<" };
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM network_messages WHERE conversation_id=? AND (sent_at_ms {comparator} ? OR (sent_at_ms = ? AND local_order {comparator} ?)))"
    );
    Ok(conn.query_row(
        &sql,
        params![conversation.to_string(), key.0, key.0, key.1],
        |row| row.get(0),
    )?)
}

/// A window over one network conversation. The carrier window's `Around` keeps the anchor and up
/// to half the window before it; `Older`/`Newer` exclude the anchor.
pub(crate) fn network_message_window(
    conn: &Connection,
    conversation: ConversationId,
    anchor: NetworkWindowAnchor,
) -> Result<NetworkWindow, Error> {
    const WINDOW: i64 = 50;
    let conv = conversation.to_string();
    let messages = match anchor {
        NetworkWindowAnchor::Around(message) => {
            let (sent, order) = message_key(conn, conversation, message)?;
            let mut older = load_messages(
                conn,
                &message_select(
                    "m.conversation_id=? AND (m.sent_at_ms<? OR (m.sent_at_ms=? AND m.local_order<=?))",
                    "m.sent_at_ms DESC,m.local_order DESC LIMIT ?",
                ),
                &[&conv, &sent, &sent, &order, &(WINDOW / 2 + 1)],
            )?;
            older.reverse();
            let newer = load_messages(
                conn,
                &message_select(
                    "m.conversation_id=? AND (m.sent_at_ms>? OR (m.sent_at_ms=? AND m.local_order>?))",
                    "m.sent_at_ms ASC,m.local_order ASC LIMIT ?",
                ),
                &[&conv, &sent, &sent, &order, &(WINDOW - older.len() as i64)],
            )?;
            older.extend(newer);
            older
        }
        NetworkWindowAnchor::Older(message) => {
            let (sent, order) = message_key(conn, conversation, message)?;
            let mut older = load_messages(
                conn,
                &message_select(
                    "m.conversation_id=? AND (m.sent_at_ms<? OR (m.sent_at_ms=? AND m.local_order<?))",
                    "m.sent_at_ms DESC,m.local_order DESC LIMIT ?",
                ),
                &[&conv, &sent, &sent, &order, &WINDOW],
            )?;
            older.reverse();
            older
        }
        NetworkWindowAnchor::Newer(message) => {
            let (sent, order) = message_key(conn, conversation, message)?;
            load_messages(
                conn,
                &message_select(
                    "m.conversation_id=? AND (m.sent_at_ms>? OR (m.sent_at_ms=? AND m.local_order>?))",
                    "m.sent_at_ms ASC,m.local_order ASC LIMIT ?",
                ),
                &[&conv, &sent, &sent, &order, &WINDOW],
            )?
        }
        NetworkWindowAnchor::Refresh(ids) => {
            let ids: Vec<String> = ids.iter().map(MessageId::to_string).collect();
            let ids_json = serde_json::to_string(&ids).map_err(|_| Error::Database)?;
            load_messages(
                conn,
                &message_select(
                    "m.conversation_id=? AND m.message_id IN (SELECT value FROM json_each(?))",
                    "m.sent_at_ms ASC,m.local_order ASC",
                ),
                &[&conv, &ids_json],
            )?
        }
    };
    let (Some(first), Some(last)) = (messages.first(), messages.last()) else {
        return Ok(NetworkWindow {
            messages,
            has_older: false,
            has_newer: false,
        });
    };
    let has_older = edge_exists(
        conn,
        conversation,
        (first.sent_at_ms, first.local_order),
        false,
    )?;
    let has_newer = edge_exists(
        conn,
        conversation,
        (last.sent_at_ms, last.local_order),
        true,
    )?;
    Ok(NetworkWindow {
        messages,
        has_older,
        has_newer,
    })
}

impl Client {
    /// Network conversations whose connector has a registration row, newest first. Unread counts
    /// are incoming messages after the conversation's read watermark.
    pub fn network_conversations(&self) -> Result<Vec<NetworkConversationView>, Error> {
        let guard = self.lock()?;
        let sql = String::from(
            "SELECT c.conversation_id,c.network,c.account_id,c.remote_ref,c.kind,c.title,c.participants_json,c.ephemeral_timer_s,c.updated_at_ms,
             (SELECT COUNT(*) FROM network_messages m WHERE m.conversation_id=c.conversation_id AND m.direction='incoming' AND m.deleted=0
              AND (w.conversation_id IS NULL OR m.sent_at_ms > w.read_through_sort_ms)),
             (SELECT p.body FROM network_messages p WHERE p.conversation_id=c.conversation_id AND p.deleted=0
              ORDER BY p.sent_at_ms DESC, p.local_order DESC LIMIT 1)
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
                row.get::<_, Option<String>>(10)?,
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
                preview,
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
                preview,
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
        let sql = message_select(
            "m.conversation_id=? AND (m.sent_at_ms < ? OR (m.sent_at_ms = ? AND m.local_order < ?))",
            "m.sent_at_ms DESC, m.local_order DESC LIMIT ?",
        );
        let conv = conversation_id.to_string();
        let limit = i64::from(limit.clamp(1, 100));
        load_messages(
            &guard.conn,
            &sql,
            &[&conv, &before_sent, &before_sent, &before_order, &limit],
        )
    }

    /// The reply target named by `remote_id` in `conversation_id`. `NotFound` when the conversation
    /// is unknown, because its derived message id needs the conversation's remote ref.
    pub fn network_reply_target(
        &self,
        conversation_id: ConversationId,
        remote_id: &str,
    ) -> Result<NetworkReplyTarget, Error> {
        let guard = self.lock()?;
        let (network, account_id, remote_ref): (String, String, String) = guard
            .conn
            .query_row(
                "SELECT network,account_id,remote_ref FROM network_conversations WHERE conversation_id=?",
                [conversation_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?
            .ok_or(Error::NotFound)?;
        let message_id = network_message_id(&network, &account_id, &remote_ref, remote_id);
        let loaded: Option<(String, String, Option<String>, bool)> = guard
            .conn
            .query_row(
                "SELECT direction,sender_ref,body,deleted FROM network_messages WHERE message_id=? AND conversation_id=?",
                params![message_id.to_string(), conversation_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        Ok(match loaded {
            None => NetworkReplyTarget {
                message_id,
                available: false,
                direction: None,
                sender_ref: None,
                body: None,
            },
            Some((direction, sender_ref, body, deleted)) => NetworkReplyTarget {
                message_id,
                available: true,
                direction: Some(from_wire(&direction)?),
                sender_ref: Some(sender_ref),
                body: if deleted {
                    None
                } else {
                    body.filter(|body| !body.is_empty())
                },
            },
        })
    }
}
