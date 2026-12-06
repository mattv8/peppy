//! Apply rules for network records, run inside the journal apply transaction. `Outcome::Invalid`
//! quarantines the record and the caller rolls the transaction back. `Outcome::Ignored` consumes
//! an insert-once duplicate without effect and counts it. Connector authorization follows journal
//! order (C1); relational checks, timestamp bounds and placeholder rules live here too. `send.rs`
//! (W3-N-SEND) owns the outbound lifecycle: queueing, attempts and settling.

use super::payload::{
    NetworkAccountState, NetworkAttachmentState, NetworkConnectorRegistered, NetworkConversation,
    NetworkDirection, NetworkMessage, NetworkMessageUpdate, NetworkPlaceholder, NetworkReactions,
    NetworkReadWatermark, NetworkRecordsCapability, NetworkSendOutcome, NetworkSendRequest,
    NetworkSendResult,
};
use super::store::{
    APPLY_FUTURE_LIMIT_MS, authorizing_registration, is_future, newer_than, wire_string,
};
use crate::{Error, PrivatePayload, notifications};
use peppy_domain::DeviceId;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::slice;

/// Result of applying one network record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Accepted (possibly superseded by a newer record, which is also not an error).
    Applied,
    /// An insert-once duplicate, consumed without effect and counted.
    Ignored,
    /// Malformed, unauthorized at its journal cursor, or relationally inconsistent: quarantined as
    /// `invalid_payload`.
    Invalid,
}

/// Local attachment metadata stored in `network_messages.attachments_json`. The file key stays in
/// the `attachments` table only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredAttachment {
    pub slot: u8,
    pub attachment_id: Option<String>,
    pub media_type: String,
    pub name: String,
    pub byte_size: u64,
    pub state: NetworkAttachmentState,
}

/// Applies one authenticated network record from `producer`. `sequence` is the producer's
/// sequence and orders LWW; `cursor` is the record's journal cursor and orders authorization.
/// Only the ten network kinds reach this function.
pub(crate) fn record(
    conn: &Connection,
    payload: &PrivatePayload,
    producer: DeviceId,
    sequence: i64,
    cursor: i64,
    key_epoch: u32,
    historical: bool,
) -> Result<Outcome, Error> {
    let who = producer.to_string();
    let outcome = match payload {
        PrivatePayload::NetworkRecordsCapability(p) => {
            capability(conn, p, &who, sequence, key_epoch)?
        }
        PrivatePayload::NetworkConnectorRegistered(p) => {
            connector_registered(conn, p, &who, cursor)?
        }
        PrivatePayload::NetworkAccountState(p) => account_state(conn, p, &who, sequence, cursor)?,
        PrivatePayload::NetworkConversation(p) => conversation(conn, p, &who, sequence, cursor)?,
        PrivatePayload::NetworkMessage(p) => message(conn, p, &who, cursor, historical)?,
        PrivatePayload::NetworkMessageUpdate(p) => message_update(conn, p, &who, sequence, cursor)?,
        PrivatePayload::NetworkReactions(p) => reactions(conn, p, &who, sequence, cursor)?,
        PrivatePayload::NetworkReadWatermark(p) => read_watermark(conn, p, &who, sequence)?,
        PrivatePayload::NetworkSendRequest(p) => {
            send_request(conn, p, &who, key_epoch, historical)?
        }
        PrivatePayload::NetworkSendResult(p) => send_result(conn, p, &who)?,
        _ => Outcome::Invalid,
    };
    Ok(outcome)
}

fn capability(
    conn: &Connection,
    payload: &NetworkRecordsCapability,
    device: &str,
    sequence: i64,
    key_epoch: u32,
) -> Result<Outcome, Error> {
    if payload.validate().is_err() {
        return Ok(Outcome::Invalid);
    }
    conn.execute(
        "INSERT INTO network_capabilities(device_id,version,key_epoch,producer_sequence) VALUES(?,?,?,?) \
         ON CONFLICT(device_id) DO UPDATE SET version=excluded.version,key_epoch=excluded.key_epoch,\
         producer_sequence=excluded.producer_sequence \
         WHERE excluded.key_epoch > network_capabilities.key_epoch \
         OR (excluded.key_epoch = network_capabilities.key_epoch AND excluded.version >= network_capabilities.version AND excluded.producer_sequence > network_capabilities.producer_sequence)",
        params![device, payload.version, key_epoch, sequence],
    )?;
    Ok(Outcome::Applied)
}

/// Appends one registration to the connector's history (C1). Its effect is decided by journal
/// order in `authorizing_registration`, so `at_ms` is informational. A connector cannot register
/// itself (B1). Re-applying the same registration is idempotent.
fn connector_registered(
    conn: &Connection,
    payload: &NetworkConnectorRegistered,
    producer: &str,
    cursor: i64,
) -> Result<Outcome, Error> {
    let connector = payload.connector_device_id.to_string();
    if payload.validate().is_err() || connector == producer {
        return Ok(Outcome::Invalid);
    }
    conn.execute(
        "INSERT INTO network_connector_registrations(connector_device_id,cursor,networks_json,revoked,producer_device_id) \
         VALUES(?,?,?,?,?) ON CONFLICT(connector_device_id,cursor) DO NOTHING",
        params![
            connector,
            cursor,
            serde_json::to_string(&payload.networks).map_err(|_| Error::Database)?,
            payload.revoked,
            producer
        ],
    )?;
    Ok(Outcome::Applied)
}

fn account_state(
    conn: &Connection,
    payload: &NetworkAccountState,
    producer: &str,
    sequence: i64,
    cursor: i64,
) -> Result<Outcome, Error> {
    if payload.validate().is_err() || is_future(payload.observed_at_ms, APPLY_FUTURE_LIMIT_MS) {
        return Ok(Outcome::Invalid);
    }
    let Some(authorized) = authorizing_registration(conn, producer, &payload.network, cursor)?
    else {
        return Ok(Outcome::Invalid);
    };
    conn.execute(
        &format!(
            "INSERT INTO network_accounts(network,account_id,producer_device_id,display_name,state,observed_at_ms,producer_sequence,authorized_by_cursor) VALUES(?,?,?,?,?,?,?,?) \
             ON CONFLICT(network,account_id) DO UPDATE SET producer_device_id=excluded.producer_device_id,display_name=excluded.display_name,\
             state=excluded.state,observed_at_ms=excluded.observed_at_ms,producer_sequence=excluded.producer_sequence,\
             authorized_by_cursor=excluded.authorized_by_cursor WHERE {}",
            newer_than("network_accounts", "observed_at_ms", "producer_device_id", "producer_sequence")
        ),
        params![
            payload.network,
            payload.account_id,
            producer,
            payload.display_name,
            wire_string(&payload.state)?,
            payload.observed_at_ms,
            sequence,
            authorized
        ],
    )?;
    Ok(Outcome::Applied)
}

fn conversation(
    conn: &Connection,
    payload: &NetworkConversation,
    producer: &str,
    sequence: i64,
    cursor: i64,
) -> Result<Outcome, Error> {
    if payload.validate().is_err() || is_future(payload.updated_at_ms, APPLY_FUTURE_LIMIT_MS) {
        return Ok(Outcome::Invalid);
    }
    let Some(authorized) = authorizing_registration(conn, producer, &payload.network, cursor)?
    else {
        return Ok(Outcome::Invalid);
    };
    conn.execute(
        &format!(
            "INSERT INTO network_conversations(conversation_id,network,account_id,producer_device_id,remote_ref,kind,title,participants_json,ephemeral_timer_s,updated_at_ms,producer_sequence,authorized_by_cursor) VALUES(?,?,?,?,?,?,?,?,?,?,?,?) \
             ON CONFLICT(conversation_id) DO UPDATE SET network=excluded.network,account_id=excluded.account_id,producer_device_id=excluded.producer_device_id,\
             remote_ref=excluded.remote_ref,kind=excluded.kind,title=excluded.title,participants_json=excluded.participants_json,\
             ephemeral_timer_s=excluded.ephemeral_timer_s,updated_at_ms=excluded.updated_at_ms,producer_sequence=excluded.producer_sequence,\
             authorized_by_cursor=excluded.authorized_by_cursor WHERE {}",
            newer_than("network_conversations", "updated_at_ms", "producer_device_id", "producer_sequence")
        ),
        params![
            payload.conversation_id.to_string(),
            payload.network,
            payload.account_id,
            producer,
            payload.remote_ref,
            wire_string(&payload.kind)?,
            payload.title,
            serde_json::to_string(&payload.participants).map_err(|_| Error::Database)?,
            payload.ephemeral_timer_s,
            payload.updated_at_ms,
            sequence,
            authorized
        ],
    )?;
    Ok(Outcome::Applied)
}

/// Insert-once per message. A duplicate, with the same or different content, keeps the first
/// write and is counted, not quarantined (ADR §1). The ids are verified by the payload itself, so
/// a message never waits for its conversation row (C2).
fn message(
    conn: &Connection,
    payload: &NetworkMessage,
    producer: &str,
    cursor: i64,
    historical: bool,
) -> Result<Outcome, Error> {
    if payload.validate().is_err() {
        return Ok(Outcome::Invalid);
    }
    let Some(authorized) = authorizing_registration(conn, producer, &payload.network, cursor)?
    else {
        return Ok(Outcome::Invalid);
    };
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM network_messages WHERE message_id=?)",
        [payload.message_id.to_string()],
        |row| row.get(0),
    )?;
    if exists {
        return Ok(Outcome::Ignored);
    }
    let mut stored = Vec::with_capacity(payload.attachments.len());
    for attachment in &payload.attachments {
        if let Some(descriptor) = &attachment.attachment
            && !crate::store_remote_media(conn, slice::from_ref(descriptor))?
        {
            return Ok(Outcome::Invalid);
        }
        stored.push(StoredAttachment {
            slot: attachment.slot,
            attachment_id: attachment
                .attachment
                .as_ref()
                .map(|descriptor| descriptor.attachment_id.to_string()),
            media_type: attachment.media_type.clone(),
            name: attachment.name.clone(),
            byte_size: attachment.byte_size,
            state: attachment.state,
        });
    }
    let inserted = conn.execute(
        "INSERT INTO network_messages(message_id,conversation_id,network,account_id,producer_device_id,remote_id,request_id,direction,\
         sender_ref,sender_name,body,reply_to_remote_id,sent_at_ms,attachments_json,placeholder,imported,authorized_by_cursor) \
         VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(message_id) DO NOTHING",
        params![
            payload.message_id.to_string(),
            payload.conversation_id.to_string(),
            payload.network,
            payload.account_id,
            producer,
            payload.remote_id,
            payload.request_id.map(|id| id.to_string()),
            wire_string(&payload.direction)?,
            payload.sender_ref,
            payload.sender_name,
            payload.body,
            payload.reply_to_remote_id,
            payload.sent_at_ms,
            serde_json::to_string(&stored).map_err(|_| Error::Database)?,
            wire_string(&payload.placeholder)?,
            payload.imported,
            authorized
        ],
    )?;
    if inserted == 0 {
        return Ok(Outcome::Ignored);
    }
    sync_attachment_refs(conn, &payload.message_id.to_string())?;
    if let Some(request_id) = payload.request_id {
        conn.execute(
            "UPDATE network_send_requests SET state='sent',remote_id=?,updated_at_ms=? \
             WHERE request_id=? AND connector_device_id=? AND state IN ('sending','unknown')",
            params![
                payload.remote_id,
                payload.sent_at_ms,
                request_id.to_string(),
                producer
            ],
        )?;
    }
    if !historical && !payload.imported && payload.direction == NetworkDirection::Incoming {
        queue_banner(conn, payload)?;
    }
    Ok(Outcome::Applied)
}

/// Queues the live banner for an incoming network message. Its title is the conversation title
/// (or "New message" while the conversation row is compacted away) and the network label. Stale
/// messages queue nothing, as carrier messages do. The body is the copy for placeholders.
fn queue_banner(conn: &Connection, message: &NetworkMessage) -> Result<(), Error> {
    if !notifications::banner_is_fresh(Some(message.sent_at_ms), notifications::now_ms()) {
        return Ok(());
    }
    let conversation_title: Option<String> = conn
        .query_row(
            "SELECT title FROM network_conversations WHERE conversation_id=?",
            [message.conversation_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    let title = notifications::network_banner_title(
        conversation_title.as_deref().unwrap_or("New message"),
        &network_label(&message.network),
    );
    conn.execute(
        "INSERT OR IGNORE INTO banner_candidates(id,kind,conversation_id,title,body,created_at) \
         VALUES(?, 'network_message', ?, ?, ?, ?)",
        params![
            message.message_id.to_string(),
            message.conversation_id.to_string(),
            title,
            banner_body(message),
            notifications::now_ms(),
        ],
    )?;
    Ok(())
}

/// Placeholders never carry content, so their banner body is fixed copy.
fn banner_body(message: &NetworkMessage) -> String {
    match message.placeholder {
        NetworkPlaceholder::None => message.body.clone(),
        NetworkPlaceholder::Disappearing => "Disappearing message".into(),
        NetworkPlaceholder::ViewOnce => "View-once photo".into(),
        NetworkPlaceholder::Unsupported => "Unsupported message".into(),
    }
}

/// The user-facing name of a network id, as shown in banner titles.
pub(crate) fn network_label(network: &str) -> String {
    match network {
        "whatsapp" => "WhatsApp".into(),
        other => {
            let mut chars = other.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().chain(chars).collect())
                .unwrap_or_default()
        }
    }
}

/// Last-writer-wins per message by `(updated_at_ms, producer, sequence)`. Only the base message's
/// producer may update it (B1), and only while it is authorized at the update's cursor (C1). A
/// placeholder message takes no new content, though it may still be deleted (C3). A deletion is a
/// tombstone: later updates cannot resurrect it.
fn message_update(
    conn: &Connection,
    payload: &NetworkMessageUpdate,
    producer: &str,
    sequence: i64,
    cursor: i64,
) -> Result<Outcome, Error> {
    if payload.validate().is_err() {
        return Ok(Outcome::Invalid);
    }
    type BaseRow = (
        String,
        String,
        bool,
        i64,
        String,
        i64,
        String,
        String,
        String,
    );
    let base: Option<BaseRow> = conn
        .query_row(
            "SELECT producer_device_id,network,deleted,update_at_ms,update_producer_device_id,update_sequence,attachments_json,body,placeholder \
             FROM network_messages WHERE message_id=?",
            [payload.message_id.to_string()],
            |row| {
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
                ))
            },
        )
        .optional()?;
    let Some((
        base_producer,
        network,
        deleted,
        at_ms,
        update_producer,
        update_sequence,
        attachments_json,
        body,
        placeholder,
    )) = base
    else {
        return Ok(Outcome::Invalid);
    };
    if base_producer != producer
        || authorizing_registration(conn, producer, &network, cursor)?.is_none()
        || is_future(payload.updated_at_ms, APPLY_FUTURE_LIMIT_MS)
    {
        return Ok(Outcome::Invalid);
    }
    let content = !payload.deleted && (payload.body.is_some() || !payload.attachments.is_empty());
    if content && placeholder != "none" {
        return Ok(Outcome::Invalid);
    }
    let newer = (payload.updated_at_ms, producer, sequence)
        > (at_ms, update_producer.as_str(), update_sequence);
    if !newer || deleted {
        return Ok(Outcome::Applied);
    }
    if payload.deleted {
        conn.execute(
            "UPDATE network_messages SET body='',attachments_json='[]',deleted=1,update_at_ms=?,update_producer_device_id=?,update_sequence=? WHERE message_id=?",
            params![payload.updated_at_ms, producer, sequence, payload.message_id.to_string()],
        )?;
        sync_attachment_refs(conn, &payload.message_id.to_string())?;
        return Ok(Outcome::Applied);
    }
    let mut attachments: Vec<StoredAttachment> =
        serde_json::from_str(&attachments_json).map_err(|_| Error::Database)?;
    for change in &payload.attachments {
        let Some(item) = attachments.iter_mut().find(|item| item.slot == change.slot) else {
            return Ok(Outcome::Invalid);
        };
        if let Some(descriptor) = &change.attachment {
            if !crate::store_remote_media(conn, slice::from_ref(descriptor))? {
                return Ok(Outcome::Invalid);
            }
            item.attachment_id = Some(descriptor.attachment_id.to_string());
        }
        item.state = change.state;
    }
    let edited = payload.body.is_some();
    let body = payload.body.clone().unwrap_or(body);
    conn.execute(
        "UPDATE network_messages SET body=?,edited=MAX(edited,?),attachments_json=?,update_at_ms=?,update_producer_device_id=?,update_sequence=? WHERE message_id=?",
        params![
            body,
            edited,
            serde_json::to_string(&attachments).map_err(|_| Error::Database)?,
            payload.updated_at_ms,
            producer,
            sequence,
            payload.message_id.to_string()
        ],
    )?;
    sync_attachment_refs(conn, &payload.message_id.to_string())?;
    Ok(Outcome::Applied)
}

/// Makes `network_attachment_refs` match one message's live attachments: a non-deleted message's
/// slots that name an attachment. Only the rows that differ change. A removed or replaced
/// reference is deleted first, which enqueues its retention candidate (`network_attachment_ref_
/// candidate_delete`); an added one is then inserted. Called after every write that can change
/// `attachments_json` or `deleted`.
pub(crate) fn sync_attachment_refs(conn: &Connection, message_id: &str) -> Result<(), Error> {
    let live: Option<(bool, String)> = conn
        .query_row(
            "SELECT deleted,attachments_json FROM network_messages WHERE message_id=?",
            [message_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let desired: Vec<(i64, String)> = match live {
        Some((false, json)) => {
            let attachments: Vec<StoredAttachment> =
                serde_json::from_str(&json).map_err(|_| Error::Database)?;
            attachments
                .into_iter()
                .filter_map(|item| {
                    item.attachment_id
                        .map(|attachment_id| (i64::from(item.slot), attachment_id))
                })
                .collect()
        }
        _ => Vec::new(),
    };
    let current: Vec<(i64, String)> = conn
        .prepare("SELECT slot,attachment_id FROM network_attachment_refs WHERE message_id=?")?
        .query_map([message_id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (slot, attachment_id) in &current {
        if !desired.contains(&(*slot, attachment_id.clone())) {
            conn.execute(
                "DELETE FROM network_attachment_refs WHERE message_id=? AND slot=?",
                params![message_id, slot],
            )?;
        }
    }
    for (slot, attachment_id) in &desired {
        if !current.contains(&(*slot, attachment_id.clone())) {
            conn.execute(
                "INSERT INTO network_attachment_refs(message_id,slot,attachment_id) VALUES(?,?,?)
                 ON CONFLICT(message_id,slot) DO UPDATE SET attachment_id=excluded.attachment_id",
                params![message_id, slot, attachment_id],
            )?;
        }
    }
    Ok(())
}

/// Full-set last-writer-wins per message, from the message's own producer (B1), while authorized
/// at the cursor (C1).
fn reactions(
    conn: &Connection,
    payload: &NetworkReactions,
    producer: &str,
    sequence: i64,
    cursor: i64,
) -> Result<Outcome, Error> {
    if payload.validate().is_err() {
        return Ok(Outcome::Invalid);
    }
    let base: Option<(String, String)> = conn
        .query_row(
            "SELECT producer_device_id,network FROM network_messages WHERE message_id=?",
            [payload.message_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((base_producer, network)) = base else {
        return Ok(Outcome::Invalid);
    };
    if base_producer != producer || is_future(payload.observed_at_ms, APPLY_FUTURE_LIMIT_MS) {
        return Ok(Outcome::Invalid);
    }
    let Some(authorized) = authorizing_registration(conn, producer, &network, cursor)? else {
        return Ok(Outcome::Invalid);
    };
    conn.execute(
        &format!(
            "INSERT INTO network_reactions(message_id,producer_device_id,reactions_json,observed_at_ms,producer_sequence,authorized_by_cursor) VALUES(?,?,?,?,?,?) \
             ON CONFLICT(message_id) DO UPDATE SET producer_device_id=excluded.producer_device_id,reactions_json=excluded.reactions_json,\
             observed_at_ms=excluded.observed_at_ms,producer_sequence=excluded.producer_sequence,\
             authorized_by_cursor=excluded.authorized_by_cursor WHERE {}",
            newer_than("network_reactions", "observed_at_ms", "producer_device_id", "producer_sequence")
        ),
        params![
            payload.message_id.to_string(),
            producer,
            serde_json::to_string(&payload.reactions).map_err(|_| Error::Database)?,
            payload.observed_at_ms,
            sequence,
            authorized
        ],
    )?;
    Ok(Outcome::Applied)
}

/// Monotonic: a watermark is kept only while it is strictly greater than the stored one by
/// `(read_through_sort_ms, read_through_message_id)`. The writer must be the producer (B1). The
/// referenced message must exist in the conversation with exactly that time (C4).
fn read_watermark(
    conn: &Connection,
    payload: &NetworkReadWatermark,
    producer: &str,
    sequence: i64,
) -> Result<Outcome, Error> {
    if payload.validate().is_err() || payload.writer_device_id.to_string() != producer {
        return Ok(Outcome::Invalid);
    }
    let message: Option<(String, i64)> = conn
        .query_row(
            "SELECT conversation_id,sent_at_ms FROM network_messages WHERE message_id=?",
            [payload.read_through_message_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    match message {
        Some((conversation, sent_at_ms))
            if conversation == payload.conversation_id.to_string()
                && sent_at_ms == payload.read_through_sort_ms => {}
        _ => return Ok(Outcome::Invalid),
    }
    conn.execute(
        "INSERT INTO network_read_watermarks(conversation_id,read_through_sort_ms,read_through_message_id,writer_device_id,producer_device_id,producer_sequence) VALUES(?,?,?,?,?,?) \
         ON CONFLICT(conversation_id) DO UPDATE SET read_through_sort_ms=excluded.read_through_sort_ms,\
         read_through_message_id=excluded.read_through_message_id,writer_device_id=excluded.writer_device_id,\
         producer_device_id=excluded.producer_device_id,producer_sequence=excluded.producer_sequence \
         WHERE excluded.read_through_sort_ms > network_read_watermarks.read_through_sort_ms \
         OR (excluded.read_through_sort_ms = network_read_watermarks.read_through_sort_ms \
         AND excluded.read_through_message_id > network_read_watermarks.read_through_message_id)",
        params![
            payload.conversation_id.to_string(),
            payload.read_through_sort_ms,
            payload.read_through_message_id.to_string(),
            producer,
            producer,
            sequence
        ],
    )?;
    Ok(Outcome::Applied)
}

/// Insert-once per request. `from_snapshot` is set when the record was learned from a snapshot or
/// requeued by decoder recovery (`historical`), and such a request is never attempted (B2).
fn send_request(
    conn: &Connection,
    payload: &NetworkSendRequest,
    requester: &str,
    key_epoch: u32,
    historical: bool,
) -> Result<Outcome, Error> {
    if payload.validate().is_err() || payload.connector_device_id.to_string() == requester {
        return Ok(Outcome::Invalid);
    }
    let inserted = conn.execute(
        "INSERT INTO network_send_requests(request_id,conversation_id,network,account_id,connector_device_id,body,reply_to_message_id,\
         requested_at_ms,requester_device_id,key_epoch,state,refusal,remote_id,updated_at_ms,from_snapshot) \
         VALUES(?,?,?,?,?,?,?,?,?,?,'sending',NULL,NULL,?,?) ON CONFLICT(request_id) DO NOTHING",
        params![
            payload.request_id.to_string(),
            payload.conversation_id.to_string(),
            payload.network,
            payload.account_id,
            payload.connector_device_id.to_string(),
            payload.body,
            payload.reply_to_message_id.map(|id| id.to_string()),
            payload.requested_at_ms,
            requester,
            key_epoch,
            payload.requested_at_ms,
            historical
        ],
    )?;
    Ok(if inserted == 0 {
        Outcome::Ignored
    } else {
        Outcome::Applied
    })
}

/// First terminal result wins (`state='sending'` only). Only the request's connector may settle
/// it.
fn send_result(
    conn: &Connection,
    payload: &NetworkSendResult,
    producer: &str,
) -> Result<Outcome, Error> {
    if payload.validate().is_err() {
        return Ok(Outcome::Invalid);
    }
    let connector: Option<String> = conn
        .query_row(
            "SELECT connector_device_id FROM network_send_requests WHERE request_id=?",
            [payload.request_id.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    match connector {
        Some(connector) if connector == producer => {}
        _ => return Ok(Outcome::Invalid),
    }
    let state = match payload.outcome {
        NetworkSendOutcome::Sent => "sent",
        NetworkSendOutcome::Failed => "failed",
        NetworkSendOutcome::Unknown => "unknown",
        NetworkSendOutcome::NotSent => "not_sent",
    };
    let refusal = payload.refusal.as_ref().map(wire_string).transpose()?;
    conn.execute(
        "UPDATE network_send_requests SET state=?,refusal=?,remote_id=?,updated_at_ms=? WHERE request_id=? AND state='sending'",
        params![
            state,
            refusal,
            payload.remote_id,
            payload.settled_at_ms,
            payload.request_id.to_string()
        ],
    )?;
    Ok(Outcome::Applied)
}

#[cfg(test)]
mod tests {
    //! Apply rules that a produce API cannot forge: journal-ordered authorization, relational
    //! mismatches, placeholders, timestamp bounds, watermarks and send-request flags.
    use super::*;
    use crate::networks::payload::{
        NetworkAccountStatus, NetworkConversationKind, NetworkDirection, NetworkParticipant,
        NetworkPlaceholder, NetworkReadWatermark, NetworkRecordsCapability, NetworkSendOutcome,
        NetworkSendRefusal, NetworkSendRequest, NetworkSendResult, network_conversation_id,
        network_message_id,
    };
    use crate::{Client, ClientConfig, DatabaseKey, KeyProfile, VaultId};
    use peppy_crypto::{create_vault_check_header, derive_root_key};
    use peppy_domain::{ConversationId, MessageId};
    use std::cell::Cell;
    use tempfile::TempDir;
    use uuid::Uuid;

    struct Fixture {
        _dir: TempDir,
        client: Client,
        /// The next journal cursor `apply` hands out. Monotonic, so `apply` calls are journal
        /// ordered.
        cursor: Cell<i64>,
    }

    fn fixture() -> Fixture {
        let dir = TempDir::new().unwrap();
        let vault_id = VaultId::new();
        let profile = KeyProfile::new(vault_id.0, 1).unwrap();
        let root = derive_root_key("correct horse battery staple", &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        let config = ClientConfig {
            database_path: dir.path().join("apply.db"),
            vault_id,
            device_id: DeviceId::new(),
        };
        let client = Client::open(config, DatabaseKey::new(&[9; 32]).unwrap()).unwrap();
        client
            .unlock(&profile, &header, "correct horse battery staple")
            .unwrap();
        Fixture {
            _dir: dir,
            client,
            cursor: Cell::new(0),
        }
    }

    impl Fixture {
        /// Applies at the next journal cursor, with `sequence` as the producer sequence.
        fn apply(&self, payload: PrivatePayload, producer: DeviceId, sequence: i64) -> Outcome {
            self.apply_at(payload, producer, sequence, 1, false)
        }
        fn apply_at(
            &self,
            payload: PrivatePayload,
            producer: DeviceId,
            sequence: i64,
            key_epoch: u32,
            historical: bool,
        ) -> Outcome {
            let cursor = self.cursor.get() + 1;
            self.apply_cursor(payload, producer, sequence, cursor, key_epoch, historical)
        }
        /// Applies at an explicit journal cursor (for arrival orders that differ from cursors).
        fn apply_cursor(
            &self,
            payload: PrivatePayload,
            producer: DeviceId,
            sequence: i64,
            cursor: i64,
            key_epoch: u32,
            historical: bool,
        ) -> Outcome {
            self.cursor.set(self.cursor.get().max(cursor));
            let guard = self.client.lock().unwrap();
            record(
                &guard.conn,
                &payload,
                producer,
                sequence,
                cursor,
                key_epoch,
                historical,
            )
            .unwrap()
        }
        fn count(&self, sql: &str) -> i64 {
            let guard = self.client.lock().unwrap();
            guard.conn.query_row(sql, [], |row| row.get(0)).unwrap()
        }
        fn text(&self, sql: &str) -> String {
            let guard = self.client.lock().unwrap();
            guard.conn.query_row(sql, [], |row| row.get(0)).unwrap()
        }
    }

    fn registration(
        connector: DeviceId,
        networks: &[&str],
        revoked: bool,
        at_ms: i64,
    ) -> PrivatePayload {
        PrivatePayload::NetworkConnectorRegistered(NetworkConnectorRegistered {
            connector_device_id: connector,
            networks: networks.iter().map(|n| (*n).to_owned()).collect(),
            revoked,
            at_ms,
        })
    }

    fn conversation(remote: &str, title: &str, updated_at_ms: i64) -> NetworkConversation {
        NetworkConversation {
            conversation_id: network_conversation_id("whatsapp", "acct", remote),
            network: "whatsapp".into(),
            account_id: "acct".into(),
            remote_ref: remote.into(),
            kind: NetworkConversationKind::Group,
            title: title.into(),
            participants: vec![NetworkParticipant {
                reference: "alice".into(),
                name: None,
            }],
            ephemeral_timer_s: None,
            updated_at_ms,
        }
    }

    fn message(conversation: &NetworkConversation, remote_id: &str) -> NetworkMessage {
        NetworkMessage {
            message_id: network_message_id(
                &conversation.network,
                &conversation.account_id,
                &conversation.remote_ref,
                remote_id,
            ),
            conversation_id: conversation.conversation_id,
            conversation_ref: conversation.remote_ref.clone(),
            network: conversation.network.clone(),
            account_id: conversation.account_id.clone(),
            remote_id: remote_id.into(),
            request_id: None,
            direction: NetworkDirection::Incoming,
            sender_ref: "alice".into(),
            sender_name: None,
            body: "hi".into(),
            reply_to_remote_id: None,
            sent_at_ms: 30,
            attachments: Vec::new(),
            placeholder: NetworkPlaceholder::None,
            imported: false,
        }
    }

    fn update(message_id: MessageId, body: &str, at_ms: i64) -> NetworkMessageUpdate {
        NetworkMessageUpdate {
            message_id,
            body: Some(body.into()),
            deleted: false,
            attachments: Vec::new(),
            updated_at_ms: at_ms,
        }
    }

    fn watermark(
        conversation_id: ConversationId,
        read_through_sort_ms: i64,
        read_through_message_id: MessageId,
        writer: DeviceId,
    ) -> PrivatePayload {
        PrivatePayload::NetworkReadWatermark(NetworkReadWatermark {
            conversation_id,
            read_through_sort_ms,
            read_through_message_id,
            writer_device_id: writer,
        })
    }

    #[test]
    fn capability_versions_are_epoch_scoped_and_cannot_downgrade() {
        let f = fixture();
        let device = DeviceId::new();
        let cap = |version| {
            PrivatePayload::NetworkRecordsCapability(NetworkRecordsCapability { version })
        };
        let waiting = || {
            f.client
                .network_capability_status(&[device])
                .unwrap()
                .waiting_devices
        };
        assert_eq!(f.apply(cap(1), device, 1), Outcome::Applied);
        assert_eq!(waiting(), vec![device]);
        assert_eq!(f.apply(cap(2), device, 2), Outcome::Applied);
        assert!(waiting().is_empty());
        assert_eq!(f.apply(cap(1), device, 3), Outcome::Applied);
        assert!(waiting().is_empty());
        assert_eq!(f.apply_at(cap(1), device, 4, 2, false), Outcome::Applied);
        assert_eq!(waiting(), vec![device]);
        assert_eq!(f.apply_at(cap(2), device, 5, 1, false), Outcome::Applied);
        assert_eq!(waiting(), vec![device]);
        assert_eq!(f.apply(cap(3), device, 6), Outcome::Invalid);
    }

    #[test]
    fn records_before_their_registration_are_quarantined_and_never_authorized_retroactively() {
        let f = fixture();
        let desktop = DeviceId::new();
        let connector = DeviceId::new();
        let conv = conversation("chat", "Alice", 20);
        assert_eq!(
            f.apply(
                PrivatePayload::NetworkConversation(conv.clone()),
                connector,
                1
            ),
            Outcome::Invalid
        );
        assert_eq!(f.count("SELECT COUNT(*) FROM network_conversations"), 0);

        assert_eq!(
            f.apply(registration(connector, &["whatsapp"], false, 5), desktop, 2),
            Outcome::Applied
        );
        // The earlier record stays quarantined: only a re-evaluated record can be authorized.
        assert_eq!(f.count("SELECT COUNT(*) FROM network_conversations"), 0);

        assert_eq!(
            f.apply(PrivatePayload::NetworkConversation(conv), connector, 3),
            Outcome::Applied
        );
        assert_eq!(
            f.count("SELECT authorized_by_cursor FROM network_conversations"),
            2
        );
    }

    #[test]
    fn a_connector_cannot_register_itself() {
        let f = fixture();
        let connector = DeviceId::new();
        assert_eq!(
            f.apply(
                registration(connector, &["whatsapp"], false, 1),
                connector,
                1
            ),
            Outcome::Invalid
        );
        assert_eq!(
            f.count("SELECT COUNT(*) FROM network_connector_registrations"),
            0
        );
    }

    #[test]
    fn a_registration_revokes_the_networks_it_omits() {
        let f = fixture();
        let desktop = DeviceId::new();
        let connector = DeviceId::new();
        f.apply(
            registration(connector, &["whatsapp", "signal"], false, 1),
            desktop,
            1,
        );
        f.apply(registration(connector, &["whatsapp"], false, 2), desktop, 2);
        let account = |network: &str| {
            PrivatePayload::NetworkAccountState(NetworkAccountState {
                network: network.into(),
                account_id: "acct".into(),
                display_name: "Me".into(),
                state: NetworkAccountStatus::Connected,
                observed_at_ms: 10,
            })
        };
        assert_eq!(f.apply(account("signal"), connector, 1), Outcome::Invalid);
        assert_eq!(f.apply(account("whatsapp"), connector, 2), Outcome::Applied);
    }

    #[test]
    fn revocation_stops_later_records_and_keeps_accepted_history() {
        let f = fixture();
        let desktop = DeviceId::new();
        let connector = DeviceId::new();
        f.apply(registration(connector, &["whatsapp"], false, 1), desktop, 1);
        assert_eq!(
            f.apply(
                PrivatePayload::NetworkConversation(conversation("chat", "Old", 10)),
                connector,
                1
            ),
            Outcome::Applied
        );
        f.apply(registration(connector, &["whatsapp"], true, 2), desktop, 2);
        assert_eq!(
            f.apply(
                PrivatePayload::NetworkConversation(conversation("other", "New", 20)),
                connector,
                3
            ),
            Outcome::Invalid
        );
        assert_eq!(f.count("SELECT COUNT(*) FROM network_conversations"), 1);
    }

    #[test]
    fn two_registrations_decide_by_journal_order_in_either_arrival_order() {
        let outcomes = |grant_first: bool| {
            let f = fixture();
            let desktop = DeviceId::new();
            let connector = DeviceId::new();
            let grant = || registration(connector, &["whatsapp"], false, 1);
            let revoke = || registration(connector, &["whatsapp"], true, 2);
            if grant_first {
                f.apply_cursor(grant(), desktop, 1, 5, 1, false);
                f.apply_cursor(revoke(), desktop, 2, 3, 1, false);
            } else {
                f.apply_cursor(revoke(), desktop, 2, 3, 1, false);
                f.apply_cursor(grant(), desktop, 1, 5, 1, false);
            }
            let record = |cursor: i64| {
                f.apply_cursor(
                    PrivatePayload::NetworkConversation(conversation("chat", "A", 10)),
                    connector,
                    cursor,
                    cursor,
                    1,
                    false,
                )
            };
            (record(4), record(6))
        };
        // The revocation at cursor 3 governs cursor 4; the grant at cursor 5 governs cursor 6.
        assert_eq!(outcomes(true), (Outcome::Invalid, Outcome::Applied));
        assert_eq!(outcomes(false), (Outcome::Invalid, Outcome::Applied));
    }

    #[test]
    fn a_message_is_kept_without_its_conversation_row_even_after_compaction() {
        let f = fixture();
        let desktop = DeviceId::new();
        let connector = DeviceId::new();
        f.apply(registration(connector, &["whatsapp"], false, 1), desktop, 1);
        let v1 = conversation("chat", "v1", 10);
        f.apply(
            PrivatePayload::NetworkConversation(v1.clone()),
            connector,
            2,
        );
        // Compaction removes the conversation row before the message is applied.
        f.client
            .lock()
            .unwrap()
            .conn
            .execute("DELETE FROM network_conversations", [])
            .unwrap();
        let inbound = message(&v1, "m1");
        assert_eq!(
            f.apply(
                PrivatePayload::NetworkMessage(inbound.clone()),
                connector,
                3
            ),
            Outcome::Applied
        );
        assert_eq!(
            f.apply(
                PrivatePayload::NetworkConversation(conversation("chat", "v2", 20)),
                connector,
                4
            ),
            Outcome::Applied
        );
        assert_eq!(f.count("SELECT COUNT(*) FROM network_messages"), 1);
    }

    const NETWORK_BANNERS: &str =
        "SELECT COUNT(*) FROM banner_candidates WHERE kind='network_message'";

    /// Applies a registered connector's conversation and one message sent now, edited by `edit`.
    /// Returns the fixture and the connector, which produced the records.
    fn banner_fixture(
        edit: impl FnOnce(&mut NetworkMessage),
        historical: bool,
    ) -> (Fixture, DeviceId) {
        let f = fixture();
        let desktop = DeviceId::new();
        let connector = DeviceId::new();
        f.apply(registration(connector, &["whatsapp"], false, 1), desktop, 1);
        let conv = conversation("chat", "Family", 10);
        f.apply(
            PrivatePayload::NetworkConversation(conv.clone()),
            connector,
            2,
        );
        let mut inbound = message(&conv, "m1");
        inbound.sent_at_ms = crate::notifications::now_ms();
        edit(&mut inbound);
        f.apply_at(
            PrivatePayload::NetworkMessage(inbound),
            connector,
            3,
            1,
            historical,
        );
        (f, connector)
    }

    #[test]
    fn a_live_incoming_network_message_queues_one_titled_banner_candidate() {
        let (f, _) = banner_fixture(|_| {}, false);
        assert_eq!(f.count(NETWORK_BANNERS), 1);
        assert_eq!(
            f.text("SELECT title FROM banner_candidates"),
            "Family · WhatsApp"
        );
        assert_eq!(f.text("SELECT body FROM banner_candidates"), "hi");
    }

    #[test]
    fn imported_historical_and_outgoing_network_messages_queue_no_banner() {
        assert_eq!(
            banner_fixture(|m| m.imported = true, false)
                .0
                .count(NETWORK_BANNERS),
            0
        );
        assert_eq!(banner_fixture(|_| {}, true).0.count(NETWORK_BANNERS), 0);
        let (outgoing, _) = banner_fixture(|m| m.direction = NetworkDirection::Outgoing, false);
        assert_eq!(
            outgoing.count("SELECT COUNT(*) FROM network_messages"),
            1,
            "the message is stored"
        );
        assert_eq!(outgoing.count(NETWORK_BANNERS), 0);
    }

    #[test]
    fn network_placeholders_queue_their_copy_as_the_banner_body() {
        for (placeholder, copy) in [
            (NetworkPlaceholder::Disappearing, "Disappearing message"),
            (NetworkPlaceholder::ViewOnce, "View-once photo"),
            (NetworkPlaceholder::Unsupported, "Unsupported message"),
        ] {
            let (f, _) = banner_fixture(
                |m| {
                    m.placeholder = placeholder;
                    m.body = String::new();
                },
                false,
            );
            assert_eq!(f.text("SELECT body FROM banner_candidates"), copy);
        }
    }

    #[test]
    fn a_read_network_message_no_longer_offers_its_banner() {
        let (f, connector) = banner_fixture(|_| {}, false);
        assert_eq!(f.client.pending_banner_candidates(10).unwrap().len(), 1);
        let sent = f.count("SELECT sent_at_ms FROM network_messages");
        let conversation_id = network_conversation_id("whatsapp", "acct", "chat");
        let message_id = network_message_id("whatsapp", "acct", "chat", "m1");
        assert_eq!(
            f.apply(
                watermark(conversation_id, sent, message_id, connector),
                connector,
                4
            ),
            Outcome::Applied
        );
        assert!(f.client.pending_banner_candidates(10).unwrap().is_empty());
    }

    #[test]
    fn duplicate_message_does_not_store_fresh_media() {
        let f = fixture();
        let desktop = DeviceId::new();
        let connector = DeviceId::new();
        f.apply(registration(connector, &["whatsapp"], false, 1), desktop, 1);
        let conv = conversation("chat", "Alice", 20);
        let original = message(&conv, "m1");
        assert_eq!(
            f.apply(
                PrivatePayload::NetworkMessage(original.clone()),
                connector,
                2
            ),
            Outcome::Applied
        );
        let mut duplicate = original;
        duplicate.body = "replacement".into();
        duplicate
            .attachments
            .push(crate::networks::payload::NetworkAttachment {
                slot: 0,
                attachment: Some(crate::media::MediaDescriptor {
                    attachment_id: peppy_domain::AttachmentId::new(),
                    remote_object_id: Uuid::new_v4().to_string(),
                    media_type: "image/jpeg".into(),
                    display_name: "photo.jpg".into(),
                    plaintext_bytes: 42,
                    ciphertext_bytes: 64,
                    ciphertext_sha256: "ab".repeat(32),
                    stream_version: crate::media::STREAM_VERSION,
                    file_key: [7; 32],
                }),
                media_type: "image/jpeg".into(),
                name: "photo.jpg".into(),
                byte_size: 42,
                state: crate::networks::payload::NetworkAttachmentState::Available,
            });
        assert_eq!(
            f.apply(
                PrivatePayload::NetworkMessage(duplicate.clone()),
                connector,
                3
            ),
            Outcome::Ignored
        );
        assert_eq!(f.text("SELECT body FROM network_messages"), "hi");
        assert_eq!(f.count("SELECT COUNT(*) FROM attachments"), 0);
        assert_eq!(f.count("SELECT COUNT(*) FROM network_attachment_refs"), 0);
        assert!(f.client.pending_downloads().unwrap().is_empty());
        let mut fresh = message(&conv, "m2");
        fresh.attachments = duplicate.attachments;
        assert_eq!(
            f.apply(PrivatePayload::NetworkMessage(fresh), connector, 4),
            Outcome::Applied
        );
        assert_eq!(f.client.pending_downloads().unwrap().len(), 1);
    }

    #[test]
    fn a_message_with_a_forged_id_is_invalid_and_a_duplicate_is_ignored() {
        let f = fixture();
        let desktop = DeviceId::new();
        let connector = DeviceId::new();
        f.apply(registration(connector, &["whatsapp"], false, 1), desktop, 1);
        let conv = conversation("chat", "Alice", 20);
        let mut forged = message(&conv, "m1");
        forged.message_id = MessageId::new();
        assert_eq!(
            f.apply(PrivatePayload::NetworkMessage(forged), connector, 2),
            Outcome::Invalid
        );
        let genuine = message(&conv, "m1");
        assert_eq!(
            f.apply(
                PrivatePayload::NetworkMessage(genuine.clone()),
                connector,
                3
            ),
            Outcome::Applied
        );
        assert_eq!(
            f.apply(PrivatePayload::NetworkMessage(genuine), connector, 4),
            Outcome::Ignored
        );
        assert_eq!(f.count("SELECT COUNT(*) FROM network_messages"), 1);
    }

    #[test]
    fn only_the_base_message_producer_may_update_it_and_older_updates_lose() {
        let f = fixture();
        let desktop = DeviceId::new();
        let connector = DeviceId::new();
        f.apply(registration(connector, &["whatsapp"], false, 1), desktop, 1);
        let conv = conversation("chat", "Alice", 20);
        let base = message(&conv, "m1");
        f.apply(PrivatePayload::NetworkConversation(conv), connector, 2);
        f.apply(PrivatePayload::NetworkMessage(base.clone()), connector, 3);
        assert_eq!(
            f.apply(
                PrivatePayload::NetworkMessageUpdate(update(base.message_id, "x", 50)),
                desktop,
                1
            ),
            Outcome::Invalid
        );
        assert_eq!(
            f.apply(
                PrivatePayload::NetworkMessageUpdate(update(base.message_id, "new", 100)),
                connector,
                4
            ),
            Outcome::Applied
        );
        assert_eq!(
            f.apply(
                PrivatePayload::NetworkMessageUpdate(update(base.message_id, "old", 50)),
                connector,
                5
            ),
            Outcome::Applied
        );
        assert_eq!(f.text("SELECT body FROM network_messages"), "new");
    }

    #[test]
    fn content_updates_to_a_placeholder_are_quarantined_but_deletion_is_allowed() {
        let f = fixture();
        let desktop = DeviceId::new();
        let connector = DeviceId::new();
        f.apply(registration(connector, &["whatsapp"], false, 1), desktop, 1);
        let conv = conversation("chat", "Alice", 20);
        let mut placeholder = message(&conv, "m1");
        placeholder.placeholder = NetworkPlaceholder::ViewOnce;
        placeholder.body.clear();
        f.apply(
            PrivatePayload::NetworkMessage(placeholder.clone()),
            connector,
            2,
        );
        assert_eq!(
            f.apply(
                PrivatePayload::NetworkMessageUpdate(update(placeholder.message_id, "x", 50)),
                connector,
                3
            ),
            Outcome::Invalid
        );
        assert_eq!(
            f.apply(
                PrivatePayload::NetworkMessageUpdate(NetworkMessageUpdate {
                    message_id: placeholder.message_id,
                    body: None,
                    deleted: true,
                    attachments: Vec::new(),
                    updated_at_ms: 60,
                }),
                connector,
                4
            ),
            Outcome::Applied
        );
        assert_eq!(f.count("SELECT deleted FROM network_messages"), 1);
    }

    #[test]
    fn a_watermark_must_name_a_message_of_its_conversation_at_its_exact_time() {
        let f = fixture();
        let desktop = DeviceId::new();
        let connector = DeviceId::new();
        f.apply(registration(connector, &["whatsapp"], false, 1), desktop, 1);
        let conv = conversation("chat", "Alice", 20);
        let other = conversation("other", "Bob", 20);
        let mut inbound = message(&conv, "m1");
        inbound.sent_at_ms = 30;
        let mut foreign = message(&other, "x1");
        foreign.sent_at_ms = 40;
        f.apply(
            PrivatePayload::NetworkConversation(conv.clone()),
            connector,
            2,
        );
        f.apply(
            PrivatePayload::NetworkMessage(inbound.clone()),
            connector,
            3,
        );
        f.apply(
            PrivatePayload::NetworkConversation(other.clone()),
            connector,
            4,
        );
        f.apply(
            PrivatePayload::NetworkMessage(foreign.clone()),
            connector,
            5,
        );
        let id = conv.conversation_id;
        let reject = |sort: i64, message_id: MessageId| {
            f.apply(watermark(id, sort, message_id, connector), connector, 9)
        };
        assert_eq!(reject(30, MessageId::new()), Outcome::Invalid, "random id");
        assert_eq!(
            reject(40, foreign.message_id),
            Outcome::Invalid,
            "cross conversation"
        );
        assert_eq!(
            reject(31, inbound.message_id),
            Outcome::Invalid,
            "mismatched time"
        );
        assert_eq!(
            reject(i64::MAX, inbound.message_id),
            Outcome::Invalid,
            "i64::MAX"
        );
        assert_eq!(
            f.apply(
                watermark(id, 30, inbound.message_id, connector),
                connector,
                10
            ),
            Outcome::Applied
        );
        assert_eq!(f.count("SELECT COUNT(*) FROM network_read_watermarks"), 1);
    }

    #[test]
    fn watermark_writer_must_be_its_producer() {
        let f = fixture();
        let desktop = DeviceId::new();
        let connector = DeviceId::new();
        f.apply(registration(connector, &["whatsapp"], false, 1), desktop, 1);
        let conv = conversation("chat", "Alice", 20);
        let inbound = message(&conv, "m1");
        f.apply(
            PrivatePayload::NetworkConversation(conv.clone()),
            connector,
            2,
        );
        f.apply(
            PrivatePayload::NetworkMessage(inbound.clone()),
            connector,
            3,
        );
        assert_eq!(
            f.apply(
                watermark(conv.conversation_id, 30, inbound.message_id, desktop),
                connector,
                4
            ),
            Outcome::Invalid
        );
        assert_eq!(
            f.apply(
                watermark(conv.conversation_id, 30, inbound.message_id, connector),
                connector,
                5
            ),
            Outcome::Applied
        );
        assert_eq!(f.count("SELECT COUNT(*) FROM network_read_watermarks"), 1);
    }

    #[test]
    fn far_future_lww_timestamps_are_quarantined_live_or_historical() {
        let f = fixture();
        let desktop = DeviceId::new();
        let connector = DeviceId::new();
        f.apply(registration(connector, &["whatsapp"], false, 1), desktop, 1);
        let day = 24 * 60 * 60 * 1000;
        let now = crate::notifications::now_ms();
        let mut ahead = conversation("chat", "Ahead", now + 2 * day);
        assert_eq!(
            f.apply(
                PrivatePayload::NetworkConversation(ahead.clone()),
                connector,
                2
            ),
            Outcome::Invalid
        );
        assert_eq!(
            f.apply_at(
                PrivatePayload::NetworkConversation(ahead.clone()),
                connector,
                3,
                1,
                true
            ),
            Outcome::Invalid
        );
        ahead.updated_at_ms = now + 60 * 60 * 1000;
        assert_eq!(
            f.apply(PrivatePayload::NetworkConversation(ahead), connector, 4),
            Outcome::Applied
        );
    }

    #[test]
    fn send_requests_from_history_are_flagged_and_the_first_terminal_result_wins() {
        let f = fixture();
        let desktop = DeviceId::new();
        let connector = DeviceId::new();
        let requester = DeviceId::new();
        f.apply(registration(connector, &["whatsapp"], false, 1), desktop, 1);
        let conv = conversation("chat", "Alice", 20);
        f.apply(
            PrivatePayload::NetworkConversation(conv.clone()),
            connector,
            2,
        );
        let request = |historical_id: Uuid| NetworkSendRequest {
            request_id: historical_id,
            conversation_id: conv.conversation_id,
            conversation_ref: conv.remote_ref.clone(),
            network: "whatsapp".into(),
            account_id: "acct".into(),
            connector_device_id: connector,
            body: "hello".into(),
            reply_to_message_id: None,
            requested_at_ms: 40,
        };
        let live = Uuid::new_v4();
        let learned = Uuid::new_v4();
        assert_eq!(
            f.apply_at(
                PrivatePayload::NetworkSendRequest(request(live)),
                requester,
                3,
                1,
                false
            ),
            Outcome::Applied
        );
        assert_eq!(
            f.apply_at(
                PrivatePayload::NetworkSendRequest(request(learned)),
                requester,
                4,
                1,
                true
            ),
            Outcome::Applied
        );
        let flag = |id: Uuid| {
            f.count(&format!(
                "SELECT from_snapshot FROM network_send_requests WHERE request_id='{id}'"
            ))
        };
        assert_eq!(flag(live), 0);
        assert_eq!(flag(learned), 1);

        let result =
            |outcome: NetworkSendOutcome, refusal: Option<NetworkSendRefusal>| NetworkSendResult {
                request_id: live,
                outcome,
                refusal,
                remote_id: Some("remote-1".into()),
                settled_at_ms: 50,
            };
        assert_eq!(
            f.apply(
                PrivatePayload::NetworkSendResult(result(NetworkSendOutcome::Sent, None)),
                requester,
                5
            ),
            Outcome::Invalid
        );
        assert_eq!(
            f.apply(
                PrivatePayload::NetworkSendResult(result(NetworkSendOutcome::Sent, None)),
                connector,
                6
            ),
            Outcome::Applied
        );
        assert_eq!(
            f.apply(
                PrivatePayload::NetworkSendResult(result(
                    NetworkSendOutcome::NotSent,
                    Some(NetworkSendRefusal::Rejected)
                )),
                connector,
                7
            ),
            Outcome::Applied
        );
        assert_eq!(
            f.text(&format!(
                "SELECT state FROM network_send_requests WHERE request_id='{live}'"
            )),
            "sent"
        );
    }

    #[test]
    fn a_send_request_applies_without_its_conversation_row_and_a_forged_id_is_invalid() {
        let f = fixture();
        let desktop = DeviceId::new();
        let connector = DeviceId::new();
        let requester = DeviceId::new();
        f.apply(registration(connector, &["whatsapp"], false, 1), desktop, 1);
        let conv = conversation("chat", "Alice", 20);
        let request = |conversation_id: ConversationId| NetworkSendRequest {
            request_id: Uuid::new_v4(),
            conversation_id,
            conversation_ref: conv.remote_ref.clone(),
            network: "whatsapp".into(),
            account_id: "acct".into(),
            connector_device_id: connector,
            body: "hello".into(),
            reply_to_message_id: None,
            requested_at_ms: 40,
        };
        // No conversation row exists: the derivation alone verifies the id.
        assert_eq!(f.count("SELECT COUNT(*) FROM network_conversations"), 0);
        assert_eq!(
            f.apply(
                PrivatePayload::NetworkSendRequest(request(conv.conversation_id)),
                requester,
                2
            ),
            Outcome::Applied
        );
        assert_eq!(
            f.apply(
                PrivatePayload::NetworkSendRequest(request(ConversationId::new())),
                requester,
                3
            ),
            Outcome::Invalid
        );
        assert_eq!(f.count("SELECT COUNT(*) FROM network_send_requests"), 1);
    }

    #[test]
    fn conversation_lww_orders_by_timestamp_before_producer() {
        let f = fixture();
        let desktop = DeviceId::new();
        let first = DeviceId::new();
        let second = DeviceId::new();
        f.apply(registration(first, &["whatsapp"], false, 1), desktop, 1);
        f.apply(registration(second, &["whatsapp"], false, 1), desktop, 2);
        f.apply(
            PrivatePayload::NetworkConversation(conversation("chat", "A", 10)),
            first,
            1,
        );
        f.apply(
            PrivatePayload::NetworkConversation(conversation("chat", "B", 9)),
            second,
            1,
        );
        assert_eq!(f.text("SELECT title FROM network_conversations"), "A");
        f.apply(
            PrivatePayload::NetworkConversation(conversation("chat", "C", 11)),
            second,
            2,
        );
        assert_eq!(f.text("SELECT title FROM network_conversations"), "C");
    }

    #[test]
    fn capability_keeps_the_newest_epoch_per_device() {
        let f = fixture();
        let device = DeviceId::new();
        let capability =
            || PrivatePayload::NetworkRecordsCapability(NetworkRecordsCapability { version: 1 });
        f.apply_at(capability(), device, 1, 2, false);
        f.apply_at(capability(), device, 9, 1, false);
        assert_eq!(
            f.count(&format!(
                "SELECT key_epoch FROM network_capabilities WHERE device_id='{device}'"
            )),
            2
        );
    }
}
