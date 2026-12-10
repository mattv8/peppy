//! Maps bridge events and account states onto the client-core produce APIs.
//!
//! Payload schema: decisions.md "Bridge event payloads v1". Every payload is strict (unknown
//! fields refused), camelCase, and bounded. Peppy ids are never read from a payload: they are
//! derived from `(network, accountId, ref)` (ADR §2). A payload that fails decoding returns
//! `InboundError::Rejected`; the caller logs it and acks anyway, so a poison event cannot wedge
//! the stream. Any other error returns `InboundError::Core` and the caller does not ack.

use peppy_client_core::{
    Client, Error as CoreError,
    networks::payload::{
        NetworkAccountStatus, NetworkAttachment, NetworkAttachmentState, NetworkConversation,
        NetworkConversationKind, NetworkDirection, NetworkMessage, NetworkMessageUpdate,
        NetworkParticipant, NetworkPlaceholder, NetworkReaction, NetworkReactions,
        network_conversation_id, network_message_id,
    },
};
use peppy_domain::{ConversationId, MessageId};
use peppy_hosted_api::connectors::ConnectorAccountState;
use serde::Deserialize;
use uuid::Uuid;

use crate::bridge_protocol::{AccountState as WireAccountState, Event, EventKind};

/// Largest attachment stored for download; larger ones are `too_large`.
pub const MEDIA_MAX_BYTES: u64 = 32 * 1024 * 1024;
/// Largest size a `too_large` attachment may record (core `max_byte_size`).
const REPORTED_MAX_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const ATTACHMENTS_MAX: usize = 16;
const REACTIONS_MAX: usize = 64;
const PARTICIPANTS_MAX: usize = 256;
const BODY_MAX_CHARS: usize = 65_536;

/// Why an event could not be applied.
#[derive(Debug, thiserror::Error)]
pub enum InboundError {
    /// The payload is invalid for its kind. Retrying cannot succeed: log it and ack.
    #[error("bridge payload rejected: {0}")]
    Rejected(&'static str),
    /// The write failed for another reason. Do not ack; the event is delivered again.
    #[error("client core write failed")]
    Core(#[source] CoreError),
}

/// Whether a produce call enqueued the record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stored {
    /// The record was enqueued.
    Enqueued,
    /// A newer or identical record already exists; nothing was enqueued.
    Superseded,
}

/// One attachment whose bytes the runtime must fetch. `media_ref` is opaque to the vault, so the
/// runtime keeps it in connector-local state (decisions "W3-N-RUN-A decisions" (3)).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingMedia {
    pub message_id: MessageId,
    pub network: String,
    pub account_id: String,
    pub slot: u8,
    pub media_ref: String,
    pub media_type: String,
    pub name: String,
    pub byte_size: u64,
    pub sent_at_ms: i64,
    pub imported: bool,
}

/// The result of applying one event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InboundOutcome {
    pub stored: Stored,
    /// Every attachment of the event, so the runtime can persist its media refs.
    pub media: Vec<PendingMedia>,
}

impl InboundOutcome {
    fn without_media(stored: Stored) -> Self {
        Self {
            stored,
            media: Vec::new(),
        }
    }
}

/// A decoded, validated event, ready for one produce call.
#[derive(Clone, Debug, PartialEq)]
pub enum Decoded {
    Conversation(NetworkConversation),
    Message {
        message: NetworkMessage,
        media: Vec<PendingMedia>,
    },
    MessageUpdate(NetworkMessageUpdate),
    Reactions(NetworkReactions),
    Read {
        conversation_id: ConversationId,
        read_through_message_id: MessageId,
    },
}

/// Decodes and validates one event without touching the client.
pub fn decode_event(event: &Event) -> Result<Decoded, InboundError> {
    let network = event.network.as_str();
    let account = event.account_id.as_str();
    let payload = event.payload.clone();
    match event.kind {
        EventKind::Conversation => {
            let wire: ConversationPayload = strict(payload)?;
            conversation(network, account, wire).map(Decoded::Conversation)
        }
        EventKind::Message => {
            let wire: MessagePayload = strict(payload)?;
            message(network, account, wire)
        }
        EventKind::MessageUpdate => {
            let wire: MessageUpdatePayload = strict(payload)?;
            message_update(network, account, wire).map(Decoded::MessageUpdate)
        }
        EventKind::Reactions => {
            let wire: ReactionsPayload = strict(payload)?;
            reactions(network, account, wire).map(Decoded::Reactions)
        }
        EventKind::Read => {
            let wire: ReadPayload = strict(payload)?;
            read(network, account, wire)
        }
    }
}

/// Decodes one event and applies it through the produce APIs.
pub fn apply_event(client: &Client, event: &Event) -> Result<InboundOutcome, InboundError> {
    apply_decoded(client, decode_event(event)?)
}

/// Stores an already decoded event. Pair with `decode_event` to decode each event once.
pub fn apply_decoded(client: &Client, decoded: Decoded) -> Result<InboundOutcome, InboundError> {
    match decoded {
        Decoded::Message { message, media } => {
            let stored = client.capture_network_message(message);
            Ok(InboundOutcome {
                stored: stored_flag(stored)?,
                media,
            })
        }
        Decoded::Conversation(conversation) => {
            stored_only(client.capture_network_conversation(conversation))
        }
        Decoded::MessageUpdate(update) => {
            stored_only(client.capture_network_message_update(update))
        }
        Decoded::Reactions(reactions) => stored_only(client.capture_network_reactions(reactions)),
        Decoded::Read {
            conversation_id,
            read_through_message_id,
        } => {
            stored_only(client.set_network_read_watermark(conversation_id, read_through_message_id))
        }
    }
}

/// Publishes an account state from the bridge. `observed_at_ms` is the local receive time.
pub fn apply_account_state(
    client: &Client,
    state: &WireAccountState,
    observed_at_ms: i64,
) -> Result<InboundOutcome, InboundError> {
    if observed_at_ms < 0 {
        return Err(InboundError::Rejected("account time"));
    }
    let status = account_status(state.state);
    stored_only(client.publish_network_account_state(
        &state.network,
        &state.account_id,
        state.display_name.as_deref().unwrap_or(""),
        status,
        observed_at_ms,
    ))
}

fn stored_flag(stored: Result<bool, CoreError>) -> Result<Stored, InboundError> {
    match stored {
        Ok(true) => Ok(Stored::Enqueued),
        Ok(false) => Ok(Stored::Superseded),
        Err(CoreError::InvalidRequest(reason)) => Err(InboundError::Rejected(reason)),
        Err(error) => Err(InboundError::Core(error)),
    }
}

fn stored_only(stored: Result<bool, CoreError>) -> Result<InboundOutcome, InboundError> {
    stored_flag(stored).map(InboundOutcome::without_media)
}

fn account_status(state: ConnectorAccountState) -> NetworkAccountStatus {
    match state {
        ConnectorAccountState::Connected => NetworkAccountStatus::Connected,
        ConnectorAccountState::Connecting => NetworkAccountStatus::Connecting,
        ConnectorAccountState::LoggedOut => NetworkAccountStatus::LoggedOut,
        ConnectorAccountState::BadCredentials => NetworkAccountStatus::BadCredentials,
        ConnectorAccountState::Paused => NetworkAccountStatus::Paused,
    }
}

fn strict<T: serde::de::DeserializeOwned>(payload: serde_json::Value) -> Result<T, InboundError> {
    serde_json::from_value(payload).map_err(|_| InboundError::Rejected("payload shape"))
}

// ---- wire payloads (decisions.md "Bridge event payloads v1") ----

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ConversationPayload {
    conversation_ref: String,
    #[serde(rename = "type")]
    kind: ConversationKindWire,
    title: String,
    participants: Vec<ParticipantPayload>,
    ephemeral_timer_s: Option<u32>,
    updated_at_ms: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum ConversationKindWire {
    Direct,
    Group,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ParticipantPayload {
    #[serde(rename = "ref")]
    reference: String,
    name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MessagePayload {
    message_ref: String,
    conversation_ref: String,
    direction: DirectionWire,
    sender_ref: String,
    sender_name: Option<String>,
    request_id: Option<String>,
    text: String,
    reply_to_ref: Option<String>,
    sent_at_ms: i64,
    attachments: Vec<AttachmentPayload>,
    placeholder: PlaceholderWire,
    imported: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum DirectionWire {
    Incoming,
    Outgoing,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum PlaceholderWire {
    None,
    Disappearing,
    ViewOnce,
    Unsupported,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AttachmentPayload {
    slot: u8,
    media_ref: String,
    media_type: String,
    name: String,
    byte_size: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MessageUpdatePayload {
    message_ref: String,
    conversation_ref: String,
    text: Option<String>,
    deleted: bool,
    updated_at_ms: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReactionsPayload {
    message_ref: String,
    conversation_ref: String,
    reactions: Vec<ReactionPayload>,
    observed_at_ms: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReactionPayload {
    sender_ref: String,
    sender_name: Option<String>,
    emoji: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReadPayload {
    conversation_ref: String,
    read_through_ref: String,
    /// Bounds-checked only: the watermark time comes from the stored message (ADR C4).
    read_at_ms: i64,
}

// ---- decoding into core payloads ----

fn conversation(
    network: &str,
    account: &str,
    wire: ConversationPayload,
) -> Result<NetworkConversation, InboundError> {
    ref_text(&wire.conversation_ref, 1, 256)?;
    ref_text(&wire.title, 1, 256)?;
    non_negative(wire.updated_at_ms)?;
    if wire.participants.len() > PARTICIPANTS_MAX {
        return Err(InboundError::Rejected("participants"));
    }
    let participants = wire
        .participants
        .into_iter()
        .map(|participant| {
            ref_text(&participant.reference, 1, 256)?;
            optional_text(participant.name.as_deref(), 128)?;
            Ok(NetworkParticipant {
                reference: participant.reference,
                name: participant.name,
            })
        })
        .collect::<Result<Vec<_>, InboundError>>()?;
    let conversation = NetworkConversation {
        conversation_id: network_conversation_id(network, account, &wire.conversation_ref),
        network: network.to_owned(),
        account_id: account.to_owned(),
        remote_ref: wire.conversation_ref,
        kind: match wire.kind {
            ConversationKindWire::Direct => NetworkConversationKind::Direct,
            ConversationKindWire::Group => NetworkConversationKind::Group,
        },
        title: wire.title,
        participants,
        ephemeral_timer_s: wire.ephemeral_timer_s,
        updated_at_ms: wire.updated_at_ms,
    };
    validated(conversation.validate(), conversation)
}

fn message(network: &str, account: &str, wire: MessagePayload) -> Result<Decoded, InboundError> {
    ref_text(&wire.message_ref, 1, 256)?;
    ref_text(&wire.conversation_ref, 1, 256)?;
    ref_text(&wire.sender_ref, 1, 256)?;
    optional_text(wire.sender_name.as_deref(), 128)?;
    optional_text(wire.reply_to_ref.as_deref(), 256)?;
    non_negative(wire.sent_at_ms)?;
    text_bounds(&wire.text, 0, BODY_MAX_CHARS)?;
    if wire.attachments.len() > ATTACHMENTS_MAX {
        return Err(InboundError::Rejected("attachments"));
    }
    let placeholder = match wire.placeholder {
        PlaceholderWire::None => NetworkPlaceholder::None,
        PlaceholderWire::Disappearing => NetworkPlaceholder::Disappearing,
        PlaceholderWire::ViewOnce => NetworkPlaceholder::ViewOnce,
        PlaceholderWire::Unsupported => NetworkPlaceholder::Unsupported,
    };
    let has_placeholder = !matches!(placeholder, NetworkPlaceholder::None);
    if wire.text.is_empty() && !has_placeholder && wire.attachments.is_empty() {
        return Err(InboundError::Rejected("empty message"));
    }
    let (direction, request_id) = match (wire.direction, wire.request_id) {
        (DirectionWire::Incoming, None) => (NetworkDirection::Incoming, None),
        (DirectionWire::Incoming, Some(_)) => {
            return Err(InboundError::Rejected("request id on incoming"));
        }
        (DirectionWire::Outgoing, request) => (
            NetworkDirection::Outgoing,
            request
                .map(|value| canonical_uuid(&value).ok_or(InboundError::Rejected("request id")))
                .transpose()?,
        ),
    };
    let message_id =
        network_message_id(network, account, &wire.conversation_ref, &wire.message_ref);
    let mut attachments = Vec::with_capacity(wire.attachments.len());
    let mut media = Vec::with_capacity(wire.attachments.len());
    for item in wire.attachments {
        media.push(PendingMedia {
            message_id,
            network: network.to_owned(),
            account_id: account.to_owned(),
            slot: item.slot,
            media_ref: item.media_ref.clone(),
            media_type: item.media_type.clone(),
            name: item.name.clone(),
            byte_size: item.byte_size,
            sent_at_ms: wire.sent_at_ms,
            imported: wire.imported,
        });
        attachments.push(attachment(item)?);
    }
    let message = NetworkMessage {
        message_id,
        conversation_id: network_conversation_id(network, account, &wire.conversation_ref),
        conversation_ref: wire.conversation_ref,
        network: network.to_owned(),
        account_id: account.to_owned(),
        remote_id: wire.message_ref,
        request_id,
        direction,
        sender_ref: wire.sender_ref,
        sender_name: wire.sender_name,
        body: wire.text,
        reply_to_remote_id: wire.reply_to_ref,
        sent_at_ms: wire.sent_at_ms,
        attachments,
        placeholder,
        imported: wire.imported,
    };
    validated(message.validate(), message).map(|message| Decoded::Message { message, media })
}

/// One message attachment. Bridge attachments are never `available`: media download is a later
/// step, and `media_ref` is opaque to the core record.
fn attachment(wire: AttachmentPayload) -> Result<NetworkAttachment, InboundError> {
    if wire.slot > 15 {
        return Err(InboundError::Rejected("attachment slot"));
    }
    ref_text(&wire.media_ref, 1, 256)?;
    ref_text(&wire.media_type, 1, 127)?;
    ref_text(&wire.name, 1, 255)?;
    if wire.name.contains(['/', '\\']) || wire.name == "." || wire.name == ".." {
        return Err(InboundError::Rejected("attachment name"));
    }
    if wire.byte_size > REPORTED_MAX_BYTES {
        return Err(InboundError::Rejected("attachment size"));
    }
    let state = if wire.byte_size > MEDIA_MAX_BYTES {
        NetworkAttachmentState::TooLarge
    } else {
        NetworkAttachmentState::Pending
    };
    Ok(NetworkAttachment {
        slot: wire.slot,
        attachment: None,
        media_type: wire.media_type,
        name: wire.name,
        byte_size: wire.byte_size,
        state,
    })
}

fn message_update(
    network: &str,
    account: &str,
    wire: MessageUpdatePayload,
) -> Result<NetworkMessageUpdate, InboundError> {
    ref_text(&wire.message_ref, 1, 256)?;
    ref_text(&wire.conversation_ref, 1, 256)?;
    non_negative(wire.updated_at_ms)?;
    // Exactly one of `text` (an edit) or `deleted: true`.
    let body = match (wire.text, wire.deleted) {
        (Some(text), false) => {
            text_bounds(&text, 1, BODY_MAX_CHARS)?;
            Some(text)
        }
        (None, true) => None,
        _ => return Err(InboundError::Rejected("update must be text or deleted")),
    };
    let update = NetworkMessageUpdate {
        message_id: network_message_id(network, account, &wire.conversation_ref, &wire.message_ref),
        body,
        deleted: wire.deleted,
        attachments: Vec::new(),
        updated_at_ms: wire.updated_at_ms,
    };
    validated(update.validate(), update)
}

fn reactions(
    network: &str,
    account: &str,
    wire: ReactionsPayload,
) -> Result<NetworkReactions, InboundError> {
    ref_text(&wire.message_ref, 1, 256)?;
    ref_text(&wire.conversation_ref, 1, 256)?;
    non_negative(wire.observed_at_ms)?;
    if wire.reactions.len() > REACTIONS_MAX {
        return Err(InboundError::Rejected("reactions"));
    }
    let reactions = wire
        .reactions
        .into_iter()
        .map(|reaction| {
            ref_text(&reaction.sender_ref, 1, 256)?;
            optional_text(reaction.sender_name.as_deref(), 128)?;
            ref_text(&reaction.emoji, 1, 16)?;
            Ok(NetworkReaction {
                sender_ref: reaction.sender_ref,
                sender_name: reaction.sender_name,
                emoji: reaction.emoji,
            })
        })
        .collect::<Result<Vec<_>, InboundError>>()?;
    let set = NetworkReactions {
        message_id: network_message_id(network, account, &wire.conversation_ref, &wire.message_ref),
        reactions,
        observed_at_ms: wire.observed_at_ms,
    };
    validated(set.validate(), set)
}

fn read(network: &str, account: &str, wire: ReadPayload) -> Result<Decoded, InboundError> {
    ref_text(&wire.conversation_ref, 1, 256)?;
    ref_text(&wire.read_through_ref, 1, 256)?;
    // The watermark time comes from the stored message (ADR C4); `read_at_ms` is validated only.
    non_negative(wire.read_at_ms)?;
    Ok(Decoded::Read {
        conversation_id: network_conversation_id(network, account, &wire.conversation_ref),
        read_through_message_id: network_message_id(
            network,
            account,
            &wire.conversation_ref,
            &wire.read_through_ref,
        ),
    })
}

// ---- bounds helpers ----

/// Core validation failures are payload rejections, not write failures.
fn validated<T>(result: Result<(), CoreError>, value: T) -> Result<T, InboundError> {
    match result {
        Ok(()) => Ok(value),
        Err(CoreError::InvalidRequest(reason)) => Err(InboundError::Rejected(reason)),
        Err(error) => Err(InboundError::Core(error)),
    }
}

fn non_negative(value: i64) -> Result<(), InboundError> {
    if value < 0 {
        Err(InboundError::Rejected("negative time"))
    } else {
        Ok(())
    }
}

/// Non-empty identifier-like text: `min..=max` chars, no NUL.
fn ref_text(value: &str, min: usize, max: usize) -> Result<(), InboundError> {
    text_bounds(value, min, max)
}

fn optional_text(value: Option<&str>, max: usize) -> Result<(), InboundError> {
    match value {
        Some(value) => text_bounds(value, 1, max),
        None => Ok(()),
    }
}

fn text_bounds(value: &str, min: usize, max: usize) -> Result<(), InboundError> {
    let chars = value.chars().count();
    if (min..=max).contains(&chars) && !value.contains('\0') {
        Ok(())
    } else {
        Err(InboundError::Rejected("text bounds"))
    }
}

/// Accepts only the lowercase hyphenated form (the form the Go peer emits).
fn canonical_uuid(value: &str) -> Option<Uuid> {
    let parsed = Uuid::parse_str(value).ok()?;
    (parsed.hyphenated().to_string() == value).then_some(parsed)
}
