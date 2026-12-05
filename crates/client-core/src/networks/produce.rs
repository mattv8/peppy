//! Produce APIs for network records. Each one enqueues a record only when it wins against the
//! stored row (ADR A8), then applies it locally exactly as the journal would. A registration is
//! only enqueued: until it is journaled it never authorizes anything (C1). Writes by a device that
//! is not an authorized connector for the network are refused (B1, C1).

use super::apply::{self, Outcome, StoredAttachment};
use super::payload::{
    NetworkAccountState, NetworkAccountStatus, NetworkAttachmentState, NetworkAttachmentUpdate,
    NetworkConnectorRegistered, NetworkConversation, NetworkMessage, NetworkMessageUpdate,
    NetworkReactions, NetworkReadWatermark,
};
use super::store::{self, LOCAL_CURSOR, PRODUCE_FUTURE_LIMIT_MS, is_future, local_wins};
use crate::{
    AttachmentId, AttachmentState, Client, Ctx, DeviceId, EnvelopePurpose, Error, PrivatePayload,
    enqueue, ensure_recovery_complete, notifications, to_i64,
};
use peppy_domain::{ConversationId, MessageId};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

/// Refuses a `*_at_ms` value more than the produce bound ahead of the local clock (C5).
fn check_timestamp(timestamp: i64) -> Result<(), Error> {
    if is_future(timestamp, PRODUCE_FUTURE_LIMIT_MS) {
        Err(Error::InvalidRequest("network timestamp"))
    } else {
        Ok(())
    }
}

fn active_epoch(ctx: &Ctx) -> Result<u32, Error> {
    ctx.active_epoch
        .filter(|epoch| ctx.keys.contains_key(epoch))
        .ok_or(Error::KeysUnavailable)
}

/// Enqueues `payload` as this device's event and applies it locally, as the journal would.
fn publish(conn: &Connection, ctx: &Ctx, payload: &PrivatePayload) -> Result<(), Error> {
    let epoch = active_epoch(ctx)?;
    let (_, sequence) = enqueue(conn, ctx, EnvelopePurpose::Event, None, None, payload)?;
    match apply::record(
        conn,
        payload,
        ctx.device_id,
        to_i64(sequence)?,
        LOCAL_CURSOR,
        epoch,
        false,
    )? {
        Outcome::Applied => Ok(()),
        Outcome::Ignored | Outcome::Invalid => Err(Error::InvalidRequest("network record")),
    }
}

/// Enqueues a registration without applying it. Only the journal authorizes (C1).
fn enqueue_registration(
    conn: &Connection,
    ctx: &Ctx,
    payload: &PrivatePayload,
) -> Result<(), Error> {
    active_epoch(ctx)?;
    enqueue(conn, ctx, EnvelopePurpose::Event, None, None, payload)?;
    Ok(())
}

fn require_connector(conn: &Connection, own: &str, network: &str) -> Result<(), Error> {
    store::authorizing_registration(conn, own, network, LOCAL_CURSOR)?
        .map(|_| ())
        .ok_or(Error::InvalidRequest("network connector"))
}

/// The stored facts a produce path needs about a message.
struct MessageBase {
    producer: String,
    network: String,
    deleted: bool,
    placeholder: String,
    update_at_ms: i64,
    update_producer: String,
    attachments: Vec<StoredAttachment>,
}

fn message_base(conn: &Connection, message_id: MessageId) -> Result<Option<MessageBase>, Error> {
    let row: Option<(String, String, bool, String, i64, String, String)> = conn
        .query_row(
            "SELECT producer_device_id,network,deleted,placeholder,update_at_ms,update_producer_device_id,attachments_json \
             FROM network_messages WHERE message_id=?",
            [message_id.to_string()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            },
        )
        .optional()?;
    row.map(
        |(producer, network, deleted, placeholder, update_at_ms, update_producer, attachments)| {
            Ok(MessageBase {
                producer,
                network,
                deleted,
                placeholder,
                update_at_ms,
                update_producer,
                attachments: serde_json::from_str(&attachments).map_err(|_| Error::Database)?,
            })
        },
    )
    .transpose()
}

/// Writes one update of a message this device produced. Returns false when it does not win. A
/// placeholder message takes no new content, but may still be deleted (C3).
fn update_message(
    conn: &Connection,
    ctx: &Ctx,
    update: &NetworkMessageUpdate,
) -> Result<bool, Error> {
    update.validate()?;
    check_timestamp(update.updated_at_ms)?;
    let own = ctx.device_id.to_string();
    let base =
        message_base(conn, update.message_id)?.ok_or(Error::InvalidRequest("network message"))?;
    if base.producer != own {
        return Err(Error::InvalidRequest("network message"));
    }
    require_connector(conn, &own, &base.network)?;
    let content = !update.deleted && (update.body.is_some() || !update.attachments.is_empty());
    if content && base.placeholder != "none" {
        return Err(Error::InvalidRequest("network placeholder"));
    }
    if base.deleted
        || !local_wins(
            Some((base.update_at_ms, base.update_producer)),
            update.updated_at_ms,
            &own,
        )
    {
        return Ok(false);
    }
    publish(
        conn,
        ctx,
        &PrivatePayload::NetworkMessageUpdate(update.clone()),
    )?;
    Ok(true)
}

impl Client {
    /// Registers `connector_device_id` for `networks`. The registration replaces the connector's
    /// whole network set; omitted networks are revoked, and `revoked` revokes every listed one.
    /// It takes effect only once the journal applies it, in journal order (C1).
    pub fn register_network_connector(
        &self,
        connector_device_id: DeviceId,
        networks: Vec<String>,
        revoked: bool,
    ) -> Result<(), Error> {
        let mut guard = self.lock()?;
        ensure_recovery_complete(&guard)?;
        let (conn, ctx) = guard.parts();
        if connector_device_id == ctx.device_id {
            return Err(Error::InvalidRequest("network connector"));
        }
        let registration = NetworkConnectorRegistered {
            connector_device_id,
            networks,
            revoked,
            at_ms: notifications::now_ms(),
        };
        registration.validate()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        enqueue_registration(
            &tx,
            &ctx,
            &PrivatePayload::NetworkConnectorRegistered(registration),
        )?;
        Ok(tx.commit()?)
    }

    /// Publishes this connector's account state. Returns false when a newer state already wins.
    pub fn publish_network_account_state(
        &self,
        network: &str,
        account_id: &str,
        display_name: &str,
        state: NetworkAccountStatus,
        observed_at_ms: i64,
    ) -> Result<bool, Error> {
        let account = NetworkAccountState {
            network: network.to_owned(),
            account_id: account_id.to_owned(),
            display_name: display_name.to_owned(),
            state,
            observed_at_ms,
        };
        account.validate()?;
        check_timestamp(observed_at_ms)?;
        let mut guard = self.lock()?;
        ensure_recovery_complete(&guard)?;
        let (conn, ctx) = guard.parts();
        let own = ctx.device_id.to_string();
        require_connector(conn, &own, network)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let stored: Option<(i64, String)> = tx
            .query_row(
                "SELECT observed_at_ms,producer_device_id FROM network_accounts WHERE network=? AND account_id=?",
                params![network, account_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if !local_wins(stored, observed_at_ms, &own) {
            return Ok(false);
        }
        publish(&tx, &ctx, &PrivatePayload::NetworkAccountState(account))?;
        tx.commit()?;
        Ok(true)
    }

    /// Publishes a conversation of this connector's network. Returns false when a newer version
    /// already wins.
    pub fn capture_network_conversation(
        &self,
        conversation: NetworkConversation,
    ) -> Result<bool, Error> {
        conversation.validate()?;
        check_timestamp(conversation.updated_at_ms)?;
        let mut guard = self.lock()?;
        ensure_recovery_complete(&guard)?;
        let (conn, ctx) = guard.parts();
        let own = ctx.device_id.to_string();
        require_connector(conn, &own, &conversation.network)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let stored: Option<(i64, String)> = tx
            .query_row(
                "SELECT updated_at_ms,producer_device_id FROM network_conversations WHERE conversation_id=?",
                [conversation.conversation_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if !local_wins(stored, conversation.updated_at_ms, &own) {
            return Ok(false);
        }
        publish(
            &tx,
            &ctx,
            &PrivatePayload::NetworkConversation(conversation),
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Publishes a message once. A message that is already stored is not enqueued again.
    pub fn capture_network_message(&self, message: NetworkMessage) -> Result<bool, Error> {
        message.validate()?;
        check_timestamp(message.sent_at_ms)?;
        let mut guard = self.lock()?;
        ensure_recovery_complete(&guard)?;
        let (conn, ctx) = guard.parts();
        require_connector(conn, &ctx.device_id.to_string(), &message.network)?;
        let stored: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM network_messages WHERE message_id=?)",
            [message.message_id.to_string()],
            |row| row.get(0),
        )?;
        if stored {
            return Ok(false);
        }
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        publish(&tx, &ctx, &PrivatePayload::NetworkMessage(message))?;
        tx.commit()?;
        Ok(true)
    }

    /// Publishes a message update for a message this connector produced.
    pub fn capture_network_message_update(
        &self,
        update: NetworkMessageUpdate,
    ) -> Result<bool, Error> {
        let mut guard = self.lock()?;
        ensure_recovery_complete(&guard)?;
        let (conn, ctx) = guard.parts();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = update_message(&tx, &ctx, &update)?;
        tx.commit()?;
        Ok(changed)
    }

    /// Publishes the full reaction set of a message this connector produced.
    pub fn capture_network_reactions(&self, reactions: NetworkReactions) -> Result<bool, Error> {
        reactions.validate()?;
        check_timestamp(reactions.observed_at_ms)?;
        let mut guard = self.lock()?;
        ensure_recovery_complete(&guard)?;
        let (conn, ctx) = guard.parts();
        let own = ctx.device_id.to_string();
        let base = message_base(conn, reactions.message_id)?
            .ok_or(Error::InvalidRequest("network message"))?;
        if base.producer != own {
            return Err(Error::InvalidRequest("network message"));
        }
        require_connector(conn, &own, &base.network)?;
        let stored: Option<(i64, String)> = conn
            .query_row(
                "SELECT observed_at_ms,producer_device_id FROM network_reactions WHERE message_id=?",
                [reactions.message_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if !local_wins(stored, reactions.observed_at_ms, &own) {
            return Ok(false);
        }
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        publish(&tx, &ctx, &PrivatePayload::NetworkReactions(reactions))?;
        tx.commit()?;
        Ok(true)
    }

    /// Moves this device's read watermark of a network conversation to a message of it. The
    /// watermark time comes from the stored message (C4). It is enqueued only when strictly
    /// greater than the stored one (B1, A8).
    pub fn set_network_read_watermark(
        &self,
        conversation_id: ConversationId,
        read_through_message_id: MessageId,
    ) -> Result<bool, Error> {
        let mut guard = self.lock()?;
        ensure_recovery_complete(&guard)?;
        let (conn, ctx) = guard.parts();
        let (message_conversation, sent_at_ms): (String, i64) = conn
            .query_row(
                "SELECT conversation_id,sent_at_ms FROM network_messages WHERE message_id=?",
                [read_through_message_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or(Error::InvalidRequest("network message"))?;
        if message_conversation != conversation_id.to_string() {
            return Err(Error::InvalidRequest("network message"));
        }
        let stored: Option<(i64, String)> = conn
            .query_row(
                "SELECT read_through_sort_ms,read_through_message_id FROM network_read_watermarks WHERE conversation_id=?",
                [conversation_id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let candidate = (sent_at_ms, read_through_message_id.to_string());
        if stored.is_some_and(|stored| candidate <= stored) {
            return Ok(false);
        }
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        publish(
            &tx,
            &ctx,
            &PrivatePayload::NetworkReadWatermark(NetworkReadWatermark {
                conversation_id,
                read_through_sort_ms: sent_at_ms,
                read_through_message_id,
                writer_device_id: ctx.device_id,
            }),
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Links a prepared attachment (pending upload) to one slot of a message this connector
    /// produced, so the upload loop sends it (A3).
    pub fn link_network_media(
        &self,
        message_id: MessageId,
        slot: u8,
        attachment_id: AttachmentId,
    ) -> Result<(), Error> {
        let mut guard = self.lock()?;
        ensure_recovery_complete(&guard)?;
        let (conn, ctx) = guard.parts();
        let own = ctx.device_id.to_string();
        let base =
            message_base(conn, message_id)?.ok_or(Error::InvalidRequest("network message"))?;
        if base.producer != own || !base.attachments.iter().any(|item| item.slot == slot) {
            return Err(Error::InvalidRequest("network media"));
        }
        let row = crate::attachment_row(conn, attachment_id)?.ok_or(Error::NotFound)?;
        if row.state != AttachmentState::PendingUpload {
            return Err(Error::InvalidRequest("network media"));
        }
        conn.execute(
            "INSERT INTO network_media_local(message_id,slot,prepared_attachment_id) VALUES(?,?,?) \
             ON CONFLICT(message_id,slot) DO UPDATE SET prepared_attachment_id=excluded.prepared_attachment_id",
            params![message_id.to_string(), slot, attachment_id.to_string()],
        )?;
        Ok(())
    }

    /// Removes this device's link for one slot and discards the linked prepared attachment when it
    /// was never uploaded and nothing else references it. The discard follows
    /// `discard_unreferenced_attachment`'s rules and its errors are returned. An uploaded attachment
    /// is kept, and an absent link is a no-op.
    pub fn abandon_network_media(&self, message_id: MessageId, slot: u8) -> Result<(), Error> {
        // One lock acquisition covers the link read, the uploaded check and the discard, so a
        // concurrent `mark_attachment_uploaded` cannot land between the check and the discard.
        let mut guard = self.lock()?;
        let candidate = {
            let tx = guard
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            let linked: Option<String> = tx
                .query_row(
                    "SELECT prepared_attachment_id FROM network_media_local WHERE message_id=? AND slot=?",
                    params![message_id.to_string(), slot],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(linked) = linked else {
                tx.commit()?;
                return Ok(());
            };
            let attachment_id: AttachmentId = linked.parse().map_err(|_| Error::Database)?;
            tx.execute(
                "DELETE FROM network_media_local WHERE message_id=? AND slot=?",
                params![message_id.to_string(), slot],
            )?;
            let uploaded = crate::attachment_row(&tx, attachment_id)?
                .ok_or(Error::Database)?
                .remote_object_id
                .is_some();
            tx.commit()?;
            (!uploaded).then_some(attachment_id)
        };
        if let Some(attachment_id) = candidate {
            crate::discard_unreferenced_in(&mut guard, attachment_id)?;
        }
        Ok(())
    }

    /// Publishes a linked attachment as available once it is uploaded (A3). Returns false when a
    /// newer update of the message already wins.
    pub fn capture_network_media_available(
        &self,
        message_id: MessageId,
        slot: u8,
    ) -> Result<bool, Error> {
        let mut guard = self.lock()?;
        ensure_recovery_complete(&guard)?;
        let (conn, ctx) = guard.parts();
        let prepared: String = conn
            .query_row(
                "SELECT prepared_attachment_id FROM network_media_local WHERE message_id=? AND slot=?",
                params![message_id.to_string(), slot],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(Error::InvalidRequest("network media"))?;
        let attachment_id: AttachmentId = prepared.parse().map_err(|_| Error::Database)?;
        let base =
            message_base(conn, message_id)?.ok_or(Error::InvalidRequest("network message"))?;
        // Idempotent (CORE-FIX-10): a redelivered publication of the same attachment in an already
        // available slot is a no-change. It writes no event and creates no retention use.
        let attachment = attachment_id.to_string();
        if base.attachments.iter().any(|item| {
            item.slot == slot
                && item.state == NetworkAttachmentState::Available
                && item.attachment_id.as_deref() == Some(attachment.as_str())
        }) {
            return Ok(false);
        }
        let descriptor = crate::descriptor_for_attachment(conn, attachment_id)?
            .ok_or(Error::InvalidRequest("attachment not uploaded"))?;
        let update = NetworkMessageUpdate {
            message_id,
            body: None,
            deleted: false,
            attachments: vec![NetworkAttachmentUpdate {
                slot,
                state: NetworkAttachmentState::Available,
                attachment: Some(descriptor),
            }],
            updated_at_ms: notifications::now_ms().max(base.update_at_ms),
        };
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = update_message(&tx, &ctx, &update)?;
        tx.commit()?;
        Ok(changed)
    }
}
