//! Shared local-state helpers for network records (LWW ordering, cursor-based authorization,
//! counters, timestamp bounds) and the read APIs.

use super::apply::StoredAttachment;
use super::payload::{
    NetworkAccountStatus, NetworkAttachmentState, NetworkConversationKind, NetworkDirection,
    NetworkParticipant, NetworkPlaceholder, NetworkReaction, network_message_id,
};
use crate::networks::payload::NetworkConnectorRegistered;
use crate::{Client, DeviceId, Error, PrivatePayload, notifications};
use peppy_domain::{AttachmentId, ConversationId, MessageId};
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

pub(crate) fn registered_connector_networks(
    conn: &Connection,
    connector: DeviceId,
) -> Result<Vec<String>, Error> {
    let latest: Option<(String, bool)> = conn
        .query_row(
            "SELECT networks_json,revoked FROM network_connector_registrations \
             WHERE connector_device_id=? ORDER BY cursor DESC LIMIT 1",
            params![connector.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    match latest {
        Some((networks_json, false)) => {
            serde_json::from_str(&networks_json).map_err(|_| Error::Database)
        }
        _ => Ok(Vec::new()),
    }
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

/// A connector account as the read APIs return it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkAccountView {
    pub network: String,
    pub account_id: String,
    pub state: NetworkAccountStatus,
    pub display_name: String,
}

/// The account of `(network, account_id)`, if one was projected.
pub(crate) fn account_for(
    conn: &Connection,
    network: &str,
    account_id: &str,
) -> Result<Option<NetworkAccountView>, Error> {
    conn.prepare_cached(
        "SELECT state,display_name FROM network_accounts WHERE network=? AND account_id=?",
    )?
    .query_row(params![network, account_id], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })
    .optional()?
    .map(|(state, display_name)| {
        Ok(NetworkAccountView {
            network: network.to_owned(),
            account_id: account_id.to_owned(),
            state: from_wire(&state)?,
            display_name,
        })
    })
    .transpose()
}

/// The message a reply names, looked up by its remote id inside one conversation. An unloaded
/// target is `available: false` and still carries its derived id (ADR A2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkReplyTarget {
    pub message_id: MessageId,
    pub available: bool,
    pub direction: Option<NetworkDirection>,
    pub sender_ref: Option<String>,
    /// The sender's display name as the connector reported it. `None` when unknown or unloaded.
    pub sender_name: Option<String>,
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
    let mut statement = conn.prepare_cached(sql)?;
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

const NETWORK_CONVERSATIONS_SQL: &str =
    "SELECT c.conversation_id,c.network,c.account_id,c.remote_ref,c.kind,c.title,c.participants_json,c.ephemeral_timer_s,c.updated_at_ms,
     (SELECT COUNT(*) FROM network_messages m WHERE m.conversation_id=c.conversation_id AND m.direction='incoming' AND m.deleted=0
      AND (w.conversation_id IS NULL OR (m.sent_at_ms,m.message_id) > (w.read_through_sort_ms,w.read_through_message_id))),
     (SELECT p.body FROM network_messages p WHERE p.conversation_id=c.conversation_id AND p.deleted=0
      ORDER BY p.sent_at_ms DESC, p.local_order DESC LIMIT 1)
     FROM network_conversations c LEFT JOIN network_read_watermarks w ON w.conversation_id=c.conversation_id
     ORDER BY c.updated_at_ms DESC, c.conversation_id";

pub(crate) const SINGLE_NETWORK_CONVERSATION_SQL: &str =
    "SELECT c.conversation_id,c.network,c.account_id,c.remote_ref,c.kind,c.title,c.participants_json,c.ephemeral_timer_s,c.updated_at_ms,
     (SELECT COUNT(*) FROM network_messages m WHERE m.conversation_id=c.conversation_id AND m.direction='incoming' AND m.deleted=0
      AND (w.conversation_id IS NULL OR (m.sent_at_ms,m.message_id) > (w.read_through_sort_ms,w.read_through_message_id))),
     (SELECT p.body FROM network_messages p WHERE p.conversation_id=c.conversation_id AND p.deleted=0
      ORDER BY p.sent_at_ms DESC, p.local_order DESC LIMIT 1)
     FROM network_conversations c LEFT JOIN network_read_watermarks w ON w.conversation_id=c.conversation_id
     WHERE c.conversation_id = ?1";

type NetworkConversationRow = (
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    Option<u32>,
    i64,
    u64,
    Option<String>,
);

fn network_conversation_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<NetworkConversationRow> {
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
    ))
}

fn decode_network_conversation_row(
    row: NetworkConversationRow,
) -> Result<NetworkConversationView, Error> {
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
    ) = row;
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
}

impl Client {
    /// The projected account of `(network, account_id)`, or `None` before the connector reports it.
    pub fn network_account(
        &self,
        network: &str,
        account_id: &str,
    ) -> Result<Option<NetworkAccountView>, Error> {
        let guard = self.lock()?;
        account_for(&guard.conn, network, account_id)
    }

    /// All projected network accounts in one query.
    pub fn network_accounts(&self) -> Result<Vec<NetworkAccountView>, Error> {
        let guard = self.lock()?;
        let mut stmt = guard.conn.prepare_cached(
            "SELECT network,account_id,state,display_name FROM network_accounts ORDER BY network,account_id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?;
        rows.map(|row| {
            let (network, account_id, state, display_name) = row?;
            Ok(NetworkAccountView {
                network,
                account_id,
                state: from_wire(&state)?,
                display_name,
            })
        })
        .collect()
    }

    /// Network conversations whose connector has a registration row, newest first. Unread counts
    /// are incoming messages after the conversation's read watermark.
    /// The networks a connector device is registered for, from its latest applied registration.
    /// A revoked latest registration, or none, reads as no networks.
    pub fn registered_network_connector_networks(
        &self,
        connector_device_id: DeviceId,
    ) -> Result<Vec<String>, Error> {
        let guard = self.lock()?;
        registered_connector_networks(&guard.conn, connector_device_id)
    }

    pub fn network_conversations(&self) -> Result<Vec<NetworkConversationView>, Error> {
        let guard = self.lock()?;
        let mut statement = guard.conn.prepare_cached(NETWORK_CONVERSATIONS_SQL)?;
        let rows = statement.query_map([], network_conversation_row)?;
        rows.map(|row| decode_network_conversation_row(row?))
            .collect()
    }

    /// Single-lock lookup of one projected network conversation with unread count and preview.
    /// Work is proportional to its rows, independent of other conversations.
    pub fn network_conversation(
        &self,
        conversation_id: ConversationId,
    ) -> Result<Option<NetworkConversationView>, Error> {
        let guard = self.lock()?;
        let mut statement = guard.conn.prepare_cached(SINGLE_NETWORK_CONVERSATION_SQL)?;
        statement
            .query_row([conversation_id.to_string()], network_conversation_row)
            .optional()?
            .map(decode_network_conversation_row)
            .transpose()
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
        // direction, sender_ref, sender_name, body, deleted
        type ReplyRow = (String, String, Option<String>, Option<String>, bool);
        let loaded: Option<ReplyRow> = guard
            .conn
            .query_row(
                "SELECT direction,sender_ref,sender_name,body,deleted FROM network_messages WHERE message_id=? AND conversation_id=?",
                params![message_id.to_string(), conversation_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )
            .optional()?;
        Ok(match loaded {
            None => NetworkReplyTarget {
                message_id,
                available: false,
                direction: None,
                sender_ref: None,
                sender_name: None,
                body: None,
            },
            Some((direction, sender_ref, sender_name, body, deleted)) => NetworkReplyTarget {
                message_id,
                available: true,
                direction: Some(from_wire(&direction)?),
                sender_ref: Some(sender_ref),
                sender_name: sender_name.filter(|name| !name.is_empty()),
                body: if deleted {
                    None
                } else {
                    body.filter(|body| !body.is_empty())
                },
            },
        })
    }
}

/// The link state of one network media slot (CORE-FIX-11). See `network_media_link_state`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkState {
    pub attachment_id: AttachmentId,
    pub uploaded: bool,
    pub descriptor_present: bool,
}

/// Largest id batch a batched read accepts. Larger batches are refused rather than split.
pub(crate) const MAX_CONVERSATION_BATCH: usize = 500;

/// `?1,?2,…,?n` for an `IN (…)` list or a parameter row of `n` ids.
pub(crate) fn numbered_placeholders(count: usize) -> String {
    (1..=count)
        .map(|index| format!("?{index}"))
        .collect::<Vec<_>>()
        .join(",")
}

impl Client {
    /// Positive non-network provenance for a local preparation or a carrier, draft, or contact use.
    pub fn attachment_allowed_without_networks(
        &self,
        attachment_id: AttachmentId,
    ) -> Result<bool, Error> {
        let guard = self.lock()?;
        guard.conn.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM network_attachment_refs WHERE attachment_id=?1 UNION ALL SELECT 1 FROM network_media_local WHERE prepared_attachment_id=?1)
             AND (EXISTS(SELECT 1 FROM attachments WHERE attachment_id=?1 AND state='pending_upload' AND remote_object_id IS NULL)
             OR EXISTS(SELECT 1 FROM message_attachments WHERE attachment_id=?1)
             OR EXISTS(SELECT 1 FROM message_media_meta WHERE thumbnail_attachment_id=?1)
             OR EXISTS(SELECT 1 FROM mms_acquisition_parts WHERE attachment_id=?1 OR thumbnail_attachment_id=?1)
             OR EXISTS(SELECT 1 FROM compose_drafts d, json_each(d.attachment_ids) a WHERE a.value=?1)
             OR EXISTS(SELECT 1 FROM draft_media_references WHERE attachment_id=?1)
             OR EXISTS(SELECT 1 FROM contact_photo_references WHERE attachment_id=?1 AND (retain_until IS NULL OR retain_until>CAST(strftime('%s','now') AS INTEGER))))",
            [attachment_id.to_string()],
            |row| row.get(0),
        ).map_err(Into::into)
    }

    /// Whether a network conversation with this id is stored. A primary-key lookup.
    pub fn network_conversation_exists(
        &self,
        conversation_id: ConversationId,
    ) -> Result<bool, Error> {
        let guard = self.lock()?;
        guard
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM network_conversations WHERE conversation_id=?1)",
                [conversation_id.to_string()],
                |row| row.get(0),
            )
            .map_err(Into::into)
    }

    /// The conversation a network message belongs to, through the unique message id index.
    pub fn network_message_conversation(
        &self,
        message_id: MessageId,
    ) -> Result<Option<ConversationId>, Error> {
        let guard = self.lock()?;
        guard
            .conn
            .query_row(
                "SELECT conversation_id FROM network_messages WHERE message_id=?1",
                [message_id.to_string()],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|id| id.parse().map_err(|_| Error::Database))
            .transpose()
    }

    /// The greatest `(sent_at_ms, message_id)` stored for each listed conversation, over every row
    /// including deleted ones, so the key always names a message that `set_network_read_watermark`
    /// accepts. Ids are compared as text, bytewise, exactly as the watermark comparison does.
    /// Conversations with no stored message are absent. One query, at most 500 ids.
    pub fn network_latest_message_keys(
        &self,
        conversation_ids: &[ConversationId],
    ) -> Result<std::collections::HashMap<ConversationId, (i64, MessageId)>, Error> {
        if conversation_ids.len() > MAX_CONVERSATION_BATCH {
            return Err(Error::InvalidRequest("conversation batch"));
        }
        let mut keys = std::collections::HashMap::new();
        if conversation_ids.is_empty() {
            return Ok(keys);
        }
        let guard = self.lock()?;
        let ids: Vec<String> = conversation_ids.iter().map(ToString::to_string).collect();
        let list = numbered_placeholders(ids.len());
        // The newest time per conversation, then the greatest id among the rows at that time. Both
        // steps read the (conversation_id, sent_at_ms, local_order) index.
        let sql = format!(
            "SELECT c.conversation_id,c.sent_at_ms,(SELECT MAX(y.message_id) FROM network_messages y \
             WHERE y.conversation_id=c.conversation_id AND y.sent_at_ms=c.sent_at_ms) \
             FROM (SELECT conversation_id,MAX(sent_at_ms) AS sent_at_ms FROM network_messages \
             WHERE conversation_id IN ({list}) GROUP BY conversation_id) c"
        );
        let mut statement = guard.conn.prepare(&sql)?;
        let rows = statement.query_map(rusqlite::params_from_iter(ids.iter()), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (conversation, sent_at_ms, message) = row?;
            keys.insert(
                conversation.parse().map_err(|_| Error::Database)?,
                (sent_at_ms, message.parse().map_err(|_| Error::Database)?),
            );
        }
        Ok(keys)
    }

    /// The activity time of each listed conversation that has one: the `MAX(sort_at_ms)` the
    /// carrier list orders by (confirmed send cancellations excluded), or the newest network
    /// `sent_at_ms`. Conversations with no messages are absent. One query per kind.
    pub fn conversation_activity_ms(
        &self,
        conversation_ids: &[ConversationId],
    ) -> Result<std::collections::HashMap<ConversationId, i64>, Error> {
        if conversation_ids.len() > MAX_CONVERSATION_BATCH {
            return Err(Error::InvalidRequest("conversation batch"));
        }
        let mut activity = std::collections::HashMap::new();
        if conversation_ids.is_empty() {
            return Ok(activity);
        }
        let guard = self.lock()?;
        let ids: Vec<String> = conversation_ids.iter().map(ToString::to_string).collect();
        let list = numbered_placeholders(ids.len());
        let carrier = format!(
            "SELECT effective_conversation_id,MAX(sort_at_ms) FROM messages m WHERE effective_conversation_id IN ({list}) \
             AND NOT EXISTS(SELECT 1 FROM send_cancellations x WHERE x.message_id=m.id AND x.state='confirmed') \
             AND NOT EXISTS(SELECT 1 FROM suppressed_duplicate_messages sd WHERE sd.message_id=m.id) \
             GROUP BY effective_conversation_id"
        );
        let network = format!(
            "SELECT conversation_id,MAX(sent_at_ms) FROM network_messages WHERE conversation_id IN ({list}) GROUP BY conversation_id"
        );
        for sql in [carrier, network] {
            let mut statement = guard.conn.prepare(&sql)?;
            let rows = statement.query_map(rusqlite::params_from_iter(ids.iter()), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?))
            })?;
            for row in rows {
                let (id, newest) = row?;
                if let Some(newest) = newest {
                    let id = id.parse().map_err(|_| Error::Database)?;
                    let entry = activity.entry(id).or_insert(newest);
                    *entry = (*entry).max(newest);
                }
            }
        }
        Ok(activity)
    }
}

/// This device's newest own registration of `connector` that the journal has not yet settled.
/// Settled rows (a journal row for the envelope that is not `pending`) are excluded in SQL, so
/// they are never decoded. Unsettled rows are scanned newest first by producer sequence and the
/// first registration of `connector` is returned. The journal echoes this device's envelopes in
/// producer order, so every unsettled row is newer than every settled one. The link is the
/// envelope id, which the outbox and the journal share exactly.
fn unsettled_own_registration(
    conn: &Connection,
    ctx: &crate::Ctx,
    connector: &str,
) -> Result<Option<NetworkConnectorRegistered>, Error> {
    // A settled row has a journal row for its envelope that is not `pending`. Excluding those in
    // SQL keeps them from being decoded. `NOT EXISTS` rather than a LEFT JOIN, so an envelope with
    // several journal rows is never returned twice.
    let mut statement = conn.prepare(
        "SELECT o.envelope_id,o.plain,o.wire FROM outbox o WHERE o.purpose='event' AND o.state IN ('unsealed','queued','acknowledged') \
         AND NOT EXISTS(SELECT 1 FROM journal j WHERE j.envelope_id=o.envelope_id AND j.status<>'pending') ORDER BY o.seq DESC",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, Option<Vec<u8>>>(1)?,
            row.get::<_, Option<Vec<u8>>>(2)?,
        ))
    })?;
    for row in rows {
        let (plain, wire) = row?;
        let payload = if let Some(plain) = plain {
            crate::decode::<PrivatePayload>(&plain)?
        } else if let Some(wire) = wire {
            let envelope: crate::Envelope = crate::decode(&wire)?;
            match crate::open_payload(ctx, &envelope) {
                Ok(crate::Opened::Payload(payload)) => payload,
                _ => continue,
            }
        } else {
            continue;
        };
        let PrivatePayload::NetworkConnectorRegistered(registration) = payload else {
            continue;
        };
        if registration.connector_device_id.to_string() != connector {
            continue;
        }
        return Ok(Some(registration));
    }
    Ok(None)
}

impl Client {
    /// The networks this device intends `connector_device_id` to serve, for UI and disable intent
    /// only. It is this device's newest own registration the journal has not yet settled (outbox
    /// `unsealed`, `queued` or `acknowledged`, with no journal row or a `pending` one), else the
    /// latest journaled registration. A revoked result reads as empty. Authorization never reads
    /// this: it stays on the journal (C1).
    pub fn intended_network_connector_networks(
        &self,
        connector_device_id: DeviceId,
    ) -> Result<Vec<String>, Error> {
        let mut guard = self.lock()?;
        let (conn, ctx) = guard.parts();
        let connector = connector_device_id.to_string();
        let intended = match unsettled_own_registration(conn, &ctx, &connector)? {
            Some(registration) => Some((registration.networks, registration.revoked)),
            None => conn
                .query_row(
                    "SELECT networks_json,revoked FROM network_connector_registrations \
                     WHERE connector_device_id=? ORDER BY cursor DESC LIMIT 1",
                    params![connector],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
                )
                .optional()?
                .map(|(networks_json, revoked)| {
                    serde_json::from_str::<Vec<String>>(&networks_json)
                        .map(|networks| (networks, revoked))
                        .map_err(|_| Error::Database)
                })
                .transpose()?,
        };
        match intended {
            Some((networks, false)) => Ok(networks),
            _ => Ok(Vec::new()),
        }
    }
}

impl Client {
    /// The prepared attachment linked to one slot of a message this device produced, and whether it
    /// has an uploaded descriptor. `None` when the slot has no link. A crashed connector uses it to
    /// resume without refetching.
    pub fn network_media_link(
        &self,
        message_id: MessageId,
        slot: u8,
    ) -> Result<Option<(AttachmentId, bool)>, Error> {
        let guard = self.lock()?;
        let linked: Option<String> = guard
            .conn
            .query_row(
                "SELECT prepared_attachment_id FROM network_media_local WHERE message_id=?1 AND slot=?2",
                params![message_id.to_string(), slot],
                |row| row.get(0),
            )
            .optional()?;
        let Some(linked) = linked else {
            return Ok(None);
        };
        let attachment_id: AttachmentId = linked.parse().map_err(|_| Error::Database)?;
        let row = crate::attachment_row(&guard.conn, attachment_id)?.ok_or(Error::Database)?;
        Ok(Some((attachment_id, row.remote_object_id.is_some())))
    }

    /// The link of one slot with its descriptor state, for the connector's resume decisions. A link
    /// is `uploaded` only once its attachment row holds a remote object id, and a descriptor is
    /// published from that same id, so `uploaded == descriptor_present` today. Both are reported so
    /// callers can state which one they rely on. `None` when the slot has no link.
    pub fn network_media_link_state(
        &self,
        message_id: MessageId,
        slot: u8,
    ) -> Result<Option<LinkState>, Error> {
        let guard = self.lock()?;
        let linked: Option<String> = guard
            .conn
            .query_row(
                "SELECT prepared_attachment_id FROM network_media_local WHERE message_id=?1 AND slot=?2",
                params![message_id.to_string(), slot],
                |row| row.get(0),
            )
            .optional()?;
        let Some(linked) = linked else {
            return Ok(None);
        };
        let attachment_id: AttachmentId = linked.parse().map_err(|_| Error::Database)?;
        let row = crate::attachment_row(&guard.conn, attachment_id)?.ok_or(Error::Database)?;
        let descriptor_present =
            crate::descriptor_for_attachment(&guard.conn, attachment_id)?.is_some();
        Ok(Some(LinkState {
            attachment_id,
            uploaded: row.remote_object_id.is_some(),
            descriptor_present,
        }))
    }

    /// The projected state of one slot of a network message. `None` when the message or the slot is
    /// unknown, or the message was deleted (its slots are cleared).
    pub fn network_attachment_slot_state(
        &self,
        message_id: MessageId,
        slot: u8,
    ) -> Result<Option<NetworkAttachmentState>, Error> {
        let guard = self.lock()?;
        let json: Option<String> = guard
            .conn
            .query_row(
                "SELECT attachments_json FROM network_messages WHERE message_id=?1",
                [message_id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        let Some(json) = json else {
            return Ok(None);
        };
        let attachments: Vec<StoredAttachment> =
            serde_json::from_str(&json).map_err(|_| Error::Database)?;
        Ok(attachments
            .iter()
            .find(|item| item.slot == slot)
            .map(|item| item.state))
    }
}
