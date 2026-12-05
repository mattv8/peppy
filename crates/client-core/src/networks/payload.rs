use crate::{Error, media::MediaDescriptor};
use peppy_domain::{ConversationId, DeviceId, MessageId};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

fn text(value: &str, max: usize) -> bool {
    !value.contains('\0') && value.chars().count() <= max
}

fn network(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn valid(ok: bool) -> Result<(), Error> {
    if ok {
        Ok(())
    } else {
        Err(Error::InvalidRequest("network payload"))
    }
}

/// True when no attachment slot appears twice in one message or update.
fn unique_slots(slots: impl Iterator<Item = u8>) -> bool {
    let mut seen = std::collections::HashSet::new();
    slots.into_iter().all(|slot| seen.insert(slot))
}

macro_rules! wire_enum {
    ($name:ident { $($variant:ident),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($variant),+ }
    };
}

wire_enum!(NetworkAccountStatus {
    Connected,
    Connecting,
    LoggedOut,
    BadCredentials,
    Paused
});
wire_enum!(NetworkConversationKind { Direct, Group });
wire_enum!(NetworkDirection { Incoming, Outgoing });
wire_enum!(NetworkPlaceholder {
    None,
    Disappearing,
    ViewOnce,
    Unsupported
});
wire_enum!(NetworkAttachmentState {
    Available,
    Pending,
    TooLarge,
    QuotaFull,
    Failed,
    Expired
});
wire_enum!(NetworkSendOutcome {
    Sent,
    Failed,
    Unknown,
    NotSent
});
wire_enum!(NetworkSendRefusal {
    Expired,
    AccountUnavailable,
    ConversationUnavailable,
    Rejected,
    Busy
});

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkRecordsCapability {
    pub version: u32,
}
impl NetworkRecordsCapability {
    pub fn validate(&self) -> Result<(), Error> {
        valid((1..=super::capability::CURRENT_VERSION).contains(&self.version))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkConnectorRegistered {
    pub connector_device_id: DeviceId,
    pub networks: Vec<String>,
    pub revoked: bool,
    pub at_ms: i64,
}
impl NetworkConnectorRegistered {
    pub fn validate(&self) -> Result<(), Error> {
        valid((1..=16).contains(&self.networks.len()) && self.networks.iter().all(|n| network(n)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkAccountState {
    pub network: String,
    pub account_id: String,
    pub display_name: String,
    pub state: NetworkAccountStatus,
    pub observed_at_ms: i64,
}
impl NetworkAccountState {
    pub fn validate(&self) -> Result<(), Error> {
        valid(
            network(&self.network) && text(&self.account_id, 128) && text(&self.display_name, 128),
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkParticipant {
    #[serde(rename = "ref")]
    pub reference: String,
    pub name: Option<String>,
}
impl NetworkParticipant {
    pub fn validate(&self) -> Result<(), Error> {
        valid(text(&self.reference, 256) && self.name.as_ref().is_none_or(|s| text(s, 128)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkConversation {
    pub conversation_id: ConversationId,
    pub network: String,
    pub account_id: String,
    pub remote_ref: String,
    #[serde(rename = "conversation_kind")]
    pub kind: NetworkConversationKind,
    pub title: String,
    pub participants: Vec<NetworkParticipant>,
    pub ephemeral_timer_s: Option<u32>,
    pub updated_at_ms: i64,
}
impl NetworkConversation {
    pub fn validate(&self) -> Result<(), Error> {
        valid(
            network(&self.network)
                && text(&self.account_id, 128)
                && text(&self.remote_ref, 256)
                && text(&self.title, 256)
                && self.participants.len() <= 256
                && self.participants.iter().all(|p| p.validate().is_ok())
                && self.conversation_id
                    == network_conversation_id(&self.network, &self.account_id, &self.remote_ref),
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkAttachment {
    pub slot: u8,
    pub attachment: Option<MediaDescriptor>,
    pub media_type: String,
    pub name: String,
    pub byte_size: u64,
    pub state: NetworkAttachmentState,
}
impl NetworkAttachment {
    pub fn validate(&self) -> Result<(), Error> {
        valid(
            text(&self.media_type, 127)
                && !self.name.is_empty()
                && text(&self.name, 255)
                && !self.name.contains(['/', '\\'])
                && self.name != "."
                && self.name != ".."
                && self.byte_size <= self.max_byte_size()
                && self
                    .attachment
                    .as_ref()
                    .is_none_or(MediaDescriptor::is_valid),
        )
    }

    /// A `too_large` attachment is never downloaded, so it may record the network's real size.
    fn max_byte_size(&self) -> u64 {
        const STORED_MAX_BYTES: u64 = 32 * 1024 * 1024;
        const REPORTED_MAX_BYTES: u64 = 4 * 1024 * 1024 * 1024;
        if self.state == NetworkAttachmentState::TooLarge {
            REPORTED_MAX_BYTES
        } else {
            STORED_MAX_BYTES
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkMessage {
    pub message_id: MessageId,
    pub conversation_id: ConversationId,
    /// The conversation's `remote_ref`. It derives both ids, so a message never needs its
    /// conversation row to be verified (C2).
    pub conversation_ref: String,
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
    pub attachments: Vec<NetworkAttachment>,
    pub placeholder: NetworkPlaceholder,
    pub imported: bool,
}
impl NetworkMessage {
    pub fn validate(&self) -> Result<(), Error> {
        valid(
            network(&self.network)
                && text(&self.account_id, 128)
                && text(&self.conversation_ref, 256)
                && self.conversation_id
                    == network_conversation_id(
                        &self.network,
                        &self.account_id,
                        &self.conversation_ref,
                    )
                && self.message_id
                    == network_message_id(
                        &self.network,
                        &self.account_id,
                        &self.conversation_ref,
                        &self.remote_id,
                    )
                && text(&self.remote_id, 256)
                && text(&self.sender_ref, 256)
                && self.sender_name.as_ref().is_none_or(|s| text(s, 128))
                && text(&self.body, 65_536)
                && self
                    .reply_to_remote_id
                    .as_ref()
                    .is_none_or(|s| text(s, 256))
                && self.attachments.len() <= 16
                && unique_slots(self.attachments.iter().map(|a| a.slot))
                && self.attachments.iter().all(|a| a.validate().is_ok())
                && (!matches!(
                    self.placeholder,
                    NetworkPlaceholder::Disappearing | NetworkPlaceholder::ViewOnce
                ) || (self.body.is_empty() && self.attachments.is_empty())),
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkAttachmentUpdate {
    pub slot: u8,
    pub state: NetworkAttachmentState,
    pub attachment: Option<MediaDescriptor>,
}
impl NetworkAttachmentUpdate {
    pub fn validate(&self) -> Result<(), Error> {
        valid(
            self.attachment
                .as_ref()
                .is_none_or(MediaDescriptor::is_valid),
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkMessageUpdate {
    pub message_id: MessageId,
    pub body: Option<String>,
    pub deleted: bool,
    pub attachments: Vec<NetworkAttachmentUpdate>,
    pub updated_at_ms: i64,
}
impl NetworkMessageUpdate {
    pub fn validate(&self) -> Result<(), Error> {
        valid(
            self.body.as_ref().is_none_or(|s| text(s, 65_536))
                && self.attachments.len() <= 16
                && unique_slots(self.attachments.iter().map(|a| a.slot))
                && self.attachments.iter().all(|a| a.validate().is_ok()),
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkReaction {
    pub sender_ref: String,
    pub sender_name: Option<String>,
    pub emoji: String,
}
impl NetworkReaction {
    pub fn validate(&self) -> Result<(), Error> {
        valid(
            text(&self.sender_ref, 256)
                && self.sender_name.as_ref().is_none_or(|s| text(s, 128))
                && text(&self.emoji, 16),
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkReactions {
    pub message_id: MessageId,
    pub reactions: Vec<NetworkReaction>,
    pub observed_at_ms: i64,
}
impl NetworkReactions {
    pub fn validate(&self) -> Result<(), Error> {
        valid(self.reactions.len() <= 64 && self.reactions.iter().all(|r| r.validate().is_ok()))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkReadWatermark {
    pub conversation_id: ConversationId,
    pub read_through_sort_ms: i64,
    pub read_through_message_id: MessageId,
    pub writer_device_id: DeviceId,
}
impl NetworkReadWatermark {
    /// `i64::MAX` cannot be a stored message time, so it can never be a watermark (C4).
    pub fn validate(&self) -> Result<(), Error> {
        valid(self.read_through_sort_ms != i64::MAX)
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkSendRequest {
    pub request_id: Uuid,
    pub conversation_id: ConversationId,
    /// The conversation's `remote_ref`. It derives `conversation_id`, so apply verifies the id
    /// without the conversation row (C9).
    pub conversation_ref: String,
    pub network: String,
    pub account_id: String,
    pub connector_device_id: DeviceId,
    pub body: String,
    pub reply_to_message_id: Option<MessageId>,
    pub requested_at_ms: i64,
}
impl NetworkSendRequest {
    pub fn validate(&self) -> Result<(), Error> {
        valid(
            network(&self.network)
                && text(&self.account_id, 128)
                && text(&self.conversation_ref, 256)
                && self.conversation_id
                    == network_conversation_id(
                        &self.network,
                        &self.account_id,
                        &self.conversation_ref,
                    )
                && !self.body.is_empty()
                && text(&self.body, 4096),
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkSendResult {
    pub request_id: Uuid,
    pub outcome: NetworkSendOutcome,
    pub refusal: Option<NetworkSendRefusal>,
    pub remote_id: Option<String>,
    pub settled_at_ms: i64,
}
impl NetworkSendResult {
    pub fn validate(&self) -> Result<(), Error> {
        valid(self.remote_id.as_ref().is_none_or(|s| text(s, 256)))
    }
}

fn network_id(prefix: &[u8], parts: &[&str]) -> Uuid {
    let mut hash = Sha256::new();
    hash.update(prefix);
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            hash.update(b"\0");
        }
        hash.update(part.as_bytes());
    }
    let digest = hash.finalize();
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_custom_bytes(bytes).into_uuid()
}

pub fn network_conversation_id(
    network: &str,
    account_id: &str,
    remote_ref: &str,
) -> ConversationId {
    ConversationId(network_id(
        b"peppy.network.conversation.v1\0",
        &[network, account_id, remote_ref],
    ))
}

pub fn network_message_id(
    network: &str,
    account_id: &str,
    remote_ref: &str,
    remote_id: &str,
) -> MessageId {
    MessageId(network_id(
        b"peppy.network.message.v1\0",
        &[network, account_id, remote_ref, remote_id],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_accepts_supported_versions() {
        assert!(NetworkRecordsCapability { version: 1 }.validate().is_ok());
        assert!(NetworkRecordsCapability { version: 0 }.validate().is_err());
        assert!(NetworkRecordsCapability { version: 2 }.validate().is_ok());
        assert!(NetworkRecordsCapability { version: 3 }.validate().is_err());
    }

    #[test]
    fn capability_round_trips() {
        let payload = NetworkRecordsCapability { version: 1 };
        let json = serde_json::to_string(&payload).unwrap();
        assert_eq!(
            serde_json::from_str::<NetworkRecordsCapability>(&json).unwrap(),
            payload
        );
    }

    #[test]
    fn every_private_kind_round_trips_and_is_known() {
        use crate::{PrivatePayload, is_known_private_payload_kind};
        let id = Uuid::nil().to_string();
        let fixtures = [
            (
                "network_records_capability",
                serde_json::json!({"version":1}),
            ),
            (
                "network_connector_registered",
                serde_json::json!({"connector_device_id":id,"networks":["n"],"revoked":false,"at_ms":0}),
            ),
            (
                "network_account_state",
                serde_json::json!({"network":"n","account_id":"a","display_name":"d","state":"connected","observed_at_ms":0}),
            ),
            (
                "network_conversation",
                serde_json::json!({"conversation_id":id,"network":"n","account_id":"a","remote_ref":"r","conversation_kind":"direct","title":"t","participants":[{"ref":"r","name":null}],"ephemeral_timer_s":null,"updated_at_ms":0}),
            ),
            (
                "network_message",
                serde_json::json!({"message_id":id,"conversation_id":id,"conversation_ref":"r","network":"n","account_id":"a","remote_id":"r","request_id":null,"direction":"incoming","sender_ref":"s","sender_name":null,"body":"b","reply_to_remote_id":null,"sent_at_ms":0,"attachments":[],"placeholder":"none","imported":false}),
            ),
            (
                "network_message_update",
                serde_json::json!({"message_id":id,"body":null,"deleted":false,"attachments":[],"updated_at_ms":0}),
            ),
            (
                "network_reactions",
                serde_json::json!({"message_id":id,"reactions":[],"observed_at_ms":0}),
            ),
            (
                "network_read_watermark",
                serde_json::json!({"conversation_id":id,"read_through_sort_ms":0,"read_through_message_id":id,"writer_device_id":id}),
            ),
            (
                "network_send_request",
                serde_json::json!({"request_id":id,"conversation_id":id,"conversation_ref":"r","network":"n","account_id":"a","connector_device_id":id,"body":"b","reply_to_message_id":null,"requested_at_ms":0}),
            ),
            (
                "network_send_result",
                serde_json::json!({"request_id":id,"outcome":"sent","refusal":null,"remote_id":null,"settled_at_ms":0}),
            ),
        ];
        for (kind, mut value) in fixtures {
            value["kind"] = kind.into();
            let decoded: PrivatePayload = serde_json::from_value(value.clone()).unwrap();
            assert_eq!(serde_json::to_value(decoded).unwrap(), value);
            assert!(is_known_private_payload_kind(kind));
        }
    }

    #[test]
    fn text_bounds_count_characters_and_reject_nul() {
        for max in [16, 32, 127, 128, 255, 256, 4096, 65_536] {
            assert!(text(&"é".repeat(max), max));
            assert!(!text(&"é".repeat(max + 1), max));
            assert!(!text("\0", max));
        }
    }

    #[test]
    fn payload_bounds_and_context_free_identity() {
        let id = Uuid::nil();
        let conversation_id = network_conversation_id("net", "account", "remote");
        let mut conversation = NetworkConversation {
            conversation_id,
            network: "net".into(),
            account_id: "a".repeat(128),
            remote_ref: "remote".into(),
            kind: NetworkConversationKind::Group,
            title: "t".repeat(256),
            participants: vec![],
            ephemeral_timer_s: None,
            updated_at_ms: 0,
        };
        conversation.conversation_id =
            network_conversation_id("net", &conversation.account_id, "remote");
        let participant = NetworkParticipant {
            reference: "r".repeat(256),
            name: Some("n".repeat(128)),
        };
        conversation.participants = vec![participant.clone(); 256];
        assert!(conversation.validate().is_ok());
        conversation.participants.push(participant);
        assert!(conversation.validate().is_err());
        conversation.participants.pop();
        conversation.conversation_id = ConversationId(id);
        assert!(conversation.validate().is_err());

        let attachment = NetworkAttachment {
            slot: 0,
            attachment: None,
            media_type: "m".into(),
            name: "n".into(),
            byte_size: 0,
            state: NetworkAttachmentState::Pending,
        };
        let account = "a".repeat(128);
        let remote_id = "r".repeat(256);
        let conversation_ref = "r".repeat(256);
        let mut message = NetworkMessage {
            message_id: network_message_id("net", &account, &conversation_ref, &remote_id),
            conversation_id: network_conversation_id("net", &account, &conversation_ref),
            conversation_ref,
            network: "net".into(),
            account_id: account,
            remote_id,
            request_id: None,
            direction: NetworkDirection::Incoming,
            sender_ref: "s".repeat(256),
            sender_name: Some("n".repeat(128)),
            body: "b".repeat(65_536),
            reply_to_remote_id: Some("r".repeat(256)),
            sent_at_ms: 0,
            attachments: (0..16)
                .map(|slot| NetworkAttachment {
                    slot,
                    ..attachment.clone()
                })
                .collect(),
            placeholder: NetworkPlaceholder::None,
            imported: false,
        };
        assert!(message.validate().is_ok());
        message.attachments.push(NetworkAttachment {
            slot: 16,
            ..attachment.clone()
        });
        assert!(message.validate().is_err());
        message.attachments.pop();
        message.attachments[1].slot = 0;
        assert!(message.validate().is_err());
        message.attachments[1].slot = 1;
        message.attachments[2].name.clear();
        assert!(message.validate().is_err());
        message.attachments[2].name = "n".into();
        assert!(message.validate().is_ok());
        message.attachments.clear();
        message.placeholder = NetworkPlaceholder::ViewOnce;
        assert!(message.validate().is_err());
        message.body.clear();
        assert!(message.validate().is_ok());

        let reaction = NetworkReaction {
            sender_ref: "s".repeat(256),
            sender_name: Some("n".repeat(128)),
            emoji: "e".repeat(16),
        };
        let mut reactions = NetworkReactions {
            message_id: MessageId(id),
            reactions: vec![reaction; 64],
            observed_at_ms: 0,
        };
        assert!(reactions.validate().is_ok());
        reactions.reactions.push(reactions.reactions[0].clone());
        assert!(reactions.validate().is_err());

        let request_account = "a".repeat(128);
        let mut request = NetworkSendRequest {
            request_id: id,
            conversation_id: network_conversation_id("net", &request_account, "r"),
            conversation_ref: "r".into(),
            network: "net".into(),
            account_id: request_account,
            connector_device_id: DeviceId(id),
            body: "b".repeat(4096),
            reply_to_message_id: None,
            requested_at_ms: 0,
        };
        assert!(request.validate().is_ok());
        request.body.push('b');
        assert!(request.validate().is_err());
        request.body.clear();
        assert!(request.validate().is_err());

        let mut result = NetworkSendResult {
            request_id: id,
            outcome: NetworkSendOutcome::Sent,
            refusal: None,
            remote_id: Some("r".repeat(256)),
            settled_at_ms: 0,
        };
        assert!(result.validate().is_ok());
        result.remote_id.as_mut().unwrap().push('r');
        assert!(result.validate().is_err());
    }

    #[test]
    fn registration_enforces_network_count_and_syntax() {
        let mut payload = NetworkConnectorRegistered {
            connector_device_id: DeviceId(Uuid::nil()),
            networks: vec!["a".repeat(32); 16],
            revoked: false,
            at_ms: 0,
        };
        assert!(payload.validate().is_ok());
        payload.networks.push("a".into());
        assert!(payload.validate().is_err());
        payload.networks = vec![];
        assert!(payload.validate().is_err());
        for bad in ["", "a_b", "A", "a\0b", &"a".repeat(33)] {
            payload.networks = vec![bad.into()];
            assert!(payload.validate().is_err());
        }
    }

    #[test]
    fn attachment_enforces_size_and_basename() {
        let mut attachment = NetworkAttachment {
            slot: 0,
            attachment: None,
            media_type: "x".repeat(127),
            name: "n".repeat(255),
            byte_size: 32 * 1024 * 1024,
            state: NetworkAttachmentState::Pending,
        };
        assert!(attachment.validate().is_ok());
        attachment.byte_size += 1;
        assert!(attachment.validate().is_err());
        attachment.state = NetworkAttachmentState::TooLarge;
        assert!(attachment.validate().is_ok());
        attachment.byte_size = 4 * 1024 * 1024 * 1024;
        assert!(attachment.validate().is_ok());
        attachment.byte_size += 1;
        assert!(attachment.validate().is_err());
        attachment.state = NetworkAttachmentState::Pending;
        attachment.byte_size = 0;
        attachment.name = "../file".into();
        assert!(attachment.validate().is_err());
    }

    #[test]
    fn account_reaction_and_update_boundaries() {
        let mut account = NetworkAccountState {
            network: "n".repeat(32),
            account_id: "a".repeat(128),
            display_name: "d".repeat(128),
            state: NetworkAccountStatus::Paused,
            observed_at_ms: 0,
        };
        assert!(account.validate().is_ok());
        account.display_name.push('d');
        assert!(account.validate().is_err());
        account.display_name.pop();
        account.account_id.push('a');
        assert!(account.validate().is_err());

        let mut reaction = NetworkReaction {
            sender_ref: "s".repeat(256),
            sender_name: Some("n".repeat(128)),
            emoji: "e".repeat(16),
        };
        assert!(reaction.validate().is_ok());
        reaction.emoji.push('e');
        assert!(reaction.validate().is_err());
        reaction.emoji.pop();
        reaction.sender_ref.push('s');
        assert!(reaction.validate().is_err());

        let slot = NetworkAttachmentUpdate {
            slot: 0,
            state: NetworkAttachmentState::Pending,
            attachment: None,
        };
        let mut update = NetworkMessageUpdate {
            message_id: MessageId(Uuid::nil()),
            body: Some("b".repeat(65_536)),
            deleted: false,
            attachments: (0..16)
                .map(|slot_index| NetworkAttachmentUpdate {
                    slot: slot_index,
                    ..slot.clone()
                })
                .collect(),
            updated_at_ms: 0,
        };
        assert!(update.validate().is_ok());
        update.attachments.push(NetworkAttachmentUpdate {
            slot: 16,
            ..slot.clone()
        });
        assert!(update.validate().is_err());
        update.attachments.pop();
        update.attachments[1].slot = 0;
        assert!(update.validate().is_err());
        update.attachments[1].slot = 1;
        update.body.as_mut().unwrap().push('b');
        assert!(update.validate().is_err());
    }

    #[test]
    fn network_ids_match_adr_known_answers() {
        assert_eq!(
            network_conversation_id("whatsapp", "account", "chat").to_string(),
            "f98d54d7-8be3-8189-8a8d-161f11abcac9"
        );
        assert_eq!(
            network_message_id("whatsapp", "account", "chat", "message").to_string(),
            "69e9ad1f-29ad-886f-8b2f-9871f7f3b1c2"
        );
        assert_ne!(
            network_message_id("whatsapp", "account", "chat", "message"),
            network_message_id("whatsapp", "account", "other", "message")
        );
    }
}
