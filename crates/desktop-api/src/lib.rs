//! Sanitized UI view models (the Rust side of `src/bridge/bridge.ts`). Only display data is
//! serialized: no credentials, tokens, keys, file keys, raw paths or core records.
use peppy_client_core::{
    AppFilter, AttachmentId, AttachmentInfo, AttachmentState, Client, ComposeDraft,
    ConversationFolder, ConversationFolderReason, DeferredMediaStatus, Direction, Error,
    GatewayRoute, MediaPage, MediaPageAround, Message, MessageId, MirroredNotification,
    SendRefusalReason, SendState, SenderUnblockStatus, Transport,
};
pub use peppy_client_core::{NotificationPreferences, NotificationPreview as Preview};
use serde::{Deserialize, Serialize};
pub mod rcs_receive;
#[cfg(test)]
mod rcs_receive_privacy_tests;
use std::collections::BTreeMap;

pub mod account_access;
pub mod attachment_retention;
pub use attachment_retention::*;
pub mod avatar;
pub mod compose;
pub mod gateways;
pub mod group;
pub mod group_member_change;
pub mod group_name_change;
pub use group::*;
pub mod images;
pub mod mms_plan;
pub mod networks;
pub use networks::{ConversationSource, NetworkAccountStateView, NetworkPlaceholderView};
pub mod notification_activation;
pub use notification_activation::*;
pub mod notification_dismissal;
pub use notification_dismissal::{NotificationDismissalBlock, NotificationDismissalBlockReason};
pub mod launch_progress;
pub use launch_progress::*;
pub mod quick_reply;
pub mod reactions;
pub use reactions::{
    ConversationReactions, MessageReactionView, OwnReactionRefusal, OwnReactionRequestState,
    OwnReactionRequestView, ReactionActorView, ReactionRouteDto, ReactionSubmitView,
};
pub mod rcs_status;
pub use rcs_status::*;
pub mod search;
pub use search::*;
pub mod search_history;
pub use search_history::*;
pub mod send_recovery;
pub use send_recovery::{SendRecoveryKind, SendRecoveryView, SentAgainView, send_recovery_view};
#[cfg(test)]
mod send_again_flow_tests;
#[cfg(test)]
mod send_again_tests;

#[cfg(test)]
mod conversation_contract_goldens {
    use super::*;
    use crate::group::{
        GroupNameChangeUnavailableReason, GroupNameChangeView, GroupNoticeKindView,
        GroupNoticeView, GroupState, GroupView,
    };
    use crate::reactions::ReactionSupportDto;
    use serde_json::json;

    fn message() -> MessageView {
        MessageView {
            network: None,
            network_placeholder: None,
            id: "m".into(),
            revision: "1".into(),
            sender: MessageSender::Other,
            sender_address: None,
            sender_name: None,
            body: "hello".into(),
            one_time_code: None,
            timestamp: "2".into(),
            ordered_at: None,
            status: None,
            status_at: None,
            time_fallback: None,
            group_hint: None,
            attachments: vec![],
            transport: None,
            subject: None,
            participants: None,
            rcs_reported: false,
            send_cancellation: None,
            send_recovery: None,
            sent_again: None,
            reactions: None,
            own_reaction_request: None,
            reactable: None,
            reply_to: None,
        }
    }

    fn minimal() -> ConversationView {
        ConversationView {
            source: None,
            id: "c".into(),
            name: "Chat".into(),
            nickname: None,
            preview: "".into(),
            unread: 0,
            messages: vec![],
            has_older_messages: None,
            participants: None,
            recipientless_draft: false,
            draft_only: true,
            compose_intent: true,
            pinned: false,
            folder: ConversationFolder::Inbox,
            folder_reason: None,
            unblock: None,
            can_unblock: false,
            rcs_encryption: None,
            rcs_history_gap: false,
            group: None,
            reaction_support: None,
            reaction_gateway_id: None,
        }
    }

    #[test]
    fn conversation_json_goldens() {
        assert_eq!(
            serde_json::to_string(&minimal()).unwrap(),
            r#"{"id":"c","name":"Chat","preview":"","unread":0,"messages":[],"recipientlessDraft":false,"draftOnly":true,"composeIntent":true,"pinned":false,"folder":"inbox","canUnblock":false}"#
        );
        let full = ConversationView {
            source: None,
            nickname: Some("Mom".into()),
            preview: "hello".into(),
            unread: 2,
            messages: vec![message()],
            has_older_messages: Some(true),
            participants: Some(vec!["+1".into()]),
            recipientless_draft: true,
            draft_only: false,
            compose_intent: false,
            pinned: true,
            folder: ConversationFolder::Spam,
            folder_reason: Some(ConversationFolderReason::Blocked),
            unblock: Some(SenderUnblockStatus::Pending),
            can_unblock: true,
            rcs_encryption: Some(true),
            rcs_history_gap: true,
            group: Some(GroupView {
                name: Some("Group".into()),
                members: vec!["+1".into()],
                state: GroupState::Live,
                member_revision: "3".into(),
                can_create: true,
                create_needs_confirmation: false,
                can_change_members: false,
                member_changes: vec![],
                member_change_settling: false,
                can_change_name: false,
                name_change_unavailable_reason: Some(GroupNameChangeUnavailableReason::Busy),
                name_change: Some(GroupNameChangeView {
                    request_id: "r".into(),
                    name: "Group".into(),
                    state: "not_done".into(),
                    reason: Some("rejected".into()),
                }),
                notices: vec![GroupNoticeView {
                    kind: GroupNoticeKindView::Added,
                    name: Some("Group".into()),
                    member: Some("+1".into()),
                    at_ms: "4".into(),
                }],
            }),
            reaction_support: Some(ReactionSupportDto::Native),
            reaction_gateway_id: Some("g".into()),
            ..minimal()
        };
        assert_eq!(
            serde_json::to_string(&full).unwrap(),
            r#"{"id":"c","name":"Chat","nickname":"Mom","preview":"hello","unread":2,"messages":[{"id":"m","revision":"1","sender":"other","body":"hello","timestamp":"2","attachments":[]}],"hasOlderMessages":true,"participants":["+1"],"recipientlessDraft":true,"draftOnly":false,"composeIntent":false,"pinned":true,"folder":"spam","folderReason":"blocked","unblock":"pending","canUnblock":true,"rcsEncryption":true,"rcsHistoryGap":true,"group":{"name":"Group","members":["+1"],"state":"live","memberRevision":"3","canCreate":true,"createNeedsConfirmation":false,"canChangeMembers":false,"memberChanges":[],"memberChangeSettling":false,"canChangeName":false,"nameChangeUnavailableReason":"busy","nameChange":{"requestId":"r","name":"Group","state":"not_done","reason":"rejected"},"notices":[{"kind":"added","name":"Group","member":"+1","atMs":"4"}]},"reactionSupport":"native","reactionGatewayId":"g"}"#
        );
        assert_eq!(
            serde_json::to_string(&HistoryPage {
                conversation_id: "c".into(),
                messages: vec![message()],
                has_more: true,
            })
            .unwrap(),
            r#"{"conversationId":"c","messages":[{"id":"m","revision":"1","sender":"other","body":"hello","timestamp":"2","attachments":[]}],"hasMore":true}"#
        );
    }

    #[test]
    fn conversation_closed_set_goldens() {
        for (folder, expected) in [
            (ConversationFolder::Inbox, "inbox"),
            (ConversationFolder::Archived, "archived"),
            (ConversationFolder::Spam, "spam"),
        ] {
            assert_eq!(serde_json::to_value(folder).unwrap(), json!(expected));
        }
        for (reason, expected) in [
            (ConversationFolderReason::Marked, "marked"),
            (ConversationFolderReason::Blocked, "blocked"),
        ] {
            assert_eq!(serde_json::to_value(reason).unwrap(), json!(expected));
        }
        for (status, expected) in [
            (SenderUnblockStatus::Pending, "pending"),
            (SenderUnblockStatus::Failed, "failed"),
        ] {
            assert_eq!(serde_json::to_value(status).unwrap(), json!(expected));
        }
        for (value, expected) in [
            (ReactionSupportDto::Native, "native"),
            (ReactionSupportDto::Text, "text"),
            (ReactionSupportDto::NeedsPhoneUpdate, "needs_phone_update"),
            (ReactionSupportDto::None, "none"),
        ] {
            let view = ConversationView {
                source: None,
                reaction_support: Some(value),
                ..minimal()
            };
            assert_eq!(
                serde_json::to_value(view).unwrap()["reactionSupport"],
                json!(expected)
            );
        }
        for (state, expected) in [
            (GroupState::Unlinked, "unlinked"),
            (GroupState::Proving, "proving"),
            (GroupState::Live, "live"),
            (GroupState::Paused, "paused"),
            (GroupState::Withdrawn, "withdrawn"),
        ] {
            let group = GroupView {
                name: None,
                members: vec![],
                state,
                member_revision: "0".into(),
                can_create: false,
                create_needs_confirmation: false,
                can_change_members: false,
                member_changes: vec![],
                member_change_settling: false,
                can_change_name: false,
                name_change_unavailable_reason: None,
                name_change: None,
                notices: vec![],
            };
            assert_eq!(
                serde_json::to_value(group).unwrap(),
                json!({"members":[],"state":expected,"memberRevision":"0","canCreate":false,"createNeedsConfirmation":false,"canChangeMembers":false,"memberChanges":[],"memberChangeSettling":false,"canChangeName":false,"notices":[]})
            );
        }
        for (reason, expected) in [
            (GroupNameChangeUnavailableReason::Paused, "paused"),
            (
                GroupNameChangeUnavailableReason::NeedsPhoneUpdate,
                "needs_phone_update",
            ),
            (GroupNameChangeUnavailableReason::Offline, "offline"),
            (GroupNameChangeUnavailableReason::Busy, "busy"),
        ] {
            assert_eq!(serde_json::to_value(reason).unwrap(), json!(expected));
        }
        for state in ["sending", "not_done", "unknown"] {
            let change = GroupNameChangeView {
                request_id: "r".into(),
                name: "Group".into(),
                state: state.into(),
                reason: None,
            };
            assert_eq!(serde_json::to_value(change).unwrap()["state"], json!(state));
        }
        for (kind, expected) in [
            (GroupNoticeKindView::Renamed, "renamed"),
            (GroupNoticeKindView::Added, "added"),
            (GroupNoticeKindView::Removed, "removed"),
        ] {
            let notice = GroupNoticeView {
                kind,
                name: None,
                member: None,
                at_ms: "0".into(),
            };
            assert_eq!(
                serde_json::to_value(notice).unwrap(),
                json!({"kind":expected,"atMs":"0"})
            );
        }
    }

    #[test]
    fn core_enum_mirrors_match_wire() {
        for value in [
            ConversationFolder::Inbox,
            ConversationFolder::Archived,
            ConversationFolder::Spam,
        ] {
            assert_eq!(
                serde_json::to_value(value).unwrap(),
                serde_json::to_value(ConversationFolderDto::from(value)).unwrap()
            );
        }
        for value in [
            ConversationFolderReason::Marked,
            ConversationFolderReason::Blocked,
        ] {
            assert_eq!(
                serde_json::to_value(value).unwrap(),
                serde_json::to_value(ConversationFolderReasonDto::from(value)).unwrap()
            );
        }
        for value in [SenderUnblockStatus::Pending, SenderUnblockStatus::Failed] {
            assert_eq!(
                serde_json::to_value(value).unwrap(),
                serde_json::to_value(SenderUnblockStatusDto::from(value)).unwrap()
            );
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub version: &'static str,
    pub mode: &'static str,
    pub writes_paused: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_promotion_supported: Option<bool>,
    /// Opaque native device-session invalidation hint, never a credential or acknowledgement scope.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_scope_id: Option<String>,
    pub connection: Connection,
    pub encryption: Encryption,
    pub gateways: Vec<GatewayView>,
    pub conversations: Vec<ConversationView>,
    pub notifications: Vec<MirroredNotification>,
    pub app_filters: Vec<AppFilter>,
    /// Phones that cannot currently record dismissals. Empty while locked.
    pub notification_dismissal_blocks: Vec<NotificationDismissalBlock>,
    pub notification_preferences: NotificationPreferences,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_conversation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requested_redirect: Option<RequestedRedirect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draft: Option<DraftView>,
    pub head: Head,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desktop: Option<Desktop>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_role: Option<String>,
    pub pending_count: u64,
    pub quarantine_count: u64,
    /// Display-only: phone address -> resolved contact name/avatar (see `contacts`). Stored
    /// conversation names, addresses and draft recipients are never rewritten.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contact_resolution: Option<serde_json::Map<String, serde_json::Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contact_name_conflicts: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contact_books: Option<Vec<serde_json::Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contacts_pending_count: Option<u64>,
    /// `{repairRequired, projection?: {state, reason?}}`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contact_sync: Option<serde_json::Value>,
    /// Active conversation tone presets. Omitted until vault keys are unlocked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tone_overrides: Option<BTreeMap<String, u8>>,
    /// Durable replay frontiers only. Hosts omit this until their sync lane can provide it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sync_progress: Option<SyncProgress>,
    /// Bounded, read-only RCS display state. Omitted while locked or unsupported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rcs_status: Option<RcsStatusSnapshot>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RequestedRedirect {
    pub from: String,
    pub to: String,
}

/// Sanitized, exact replay status. Cursors and snapshot counts remain decimal strings so JS never
/// loses precision. `target_high_water` is a transient authenticated server cut, not a total.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncProgress {
    pub phase: SyncProgressPhase,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_completed: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_total: Option<String>,
    pub received_through: String,
    pub processed_through: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_high_water: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_received: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_expected: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_remaining: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_total: Option<String>,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SyncProgressPhase {
    Updating,
    Receiving,
    Applying,
    WaitingForKeys,
    Repairing,
    Blocked,
    Current,
}

#[cfg(test)]
mod sync_progress_shape_tests;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Connection {
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<&'static str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Encryption {
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_fingerprint: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Head {
    pub enabled: bool,
    pub capability: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinned_conversation_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub panel: Option<bool>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Desktop {
    pub tray_available: bool,
    pub start_at_login: bool,
    pub startup_supported: bool,
    pub background: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct GatewayView {
    pub id: String,
    pub name: String,
    pub sim_id: String,
    pub online: bool,
    pub simulated: bool,
    pub supports_sms: bool,
    pub supports_mms: bool,
    /// A truthful presence/capability projection. Missing from legacy cached views means unknown.
    #[serde(default)]
    pub availability: GatewayAvailability,
    /// True only while the gateway reports an active history import.
    #[serde(default)]
    pub setting_up: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub last_seen_age_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub presence: Option<GatewayPresence>,
    #[serde(default)]
    pub wake_route: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub mms_content_version: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub mms_max_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "\"carrier\" | \"fallback\"")]
    pub mms_limit_source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub mms_max_recipients: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub capability_note: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
pub enum GatewayAvailability {
    #[default]
    Unknown,
    Connected,
    Delayed,
    SettingUp,
    Offline,
    NeverConnected,
    NoSmsSim,
    SmsPermissionNeeded,
    SmsUnavailable,
    CapabilitiesUnknown,
    UnsupportedPlatform,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
pub struct GatewayPresence {
    pub state: GatewayPresenceState,
    #[ts(type = "number | null")]
    pub last_seen_age_seconds: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
pub enum GatewayPresenceState {
    Connected,
    Seen,
    Never,
}

#[cfg(test)]
mod gateway_wire_tests;

#[derive(Clone, Copy, Serialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
#[ts(rename = "ConversationFolder")]
pub enum ConversationFolderDto {
    Inbox,
    Archived,
    Spam,
}

impl From<ConversationFolder> for ConversationFolderDto {
    fn from(value: ConversationFolder) -> Self {
        match value {
            ConversationFolder::Inbox => Self::Inbox,
            ConversationFolder::Archived => Self::Archived,
            ConversationFolder::Spam => Self::Spam,
        }
    }
}

#[derive(Clone, Copy, Serialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
#[ts(rename = "ConversationFolderReason")]
pub enum ConversationFolderReasonDto {
    Marked,
    Blocked,
}

impl From<ConversationFolderReason> for ConversationFolderReasonDto {
    fn from(value: ConversationFolderReason) -> Self {
        match value {
            ConversationFolderReason::Marked => Self::Marked,
            ConversationFolderReason::Blocked => Self::Blocked,
        }
    }
}

#[derive(Clone, Copy, Serialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
#[ts(rename = "SenderUnblockStatus")]
pub enum SenderUnblockStatusDto {
    Pending,
    Failed,
}

impl From<SenderUnblockStatus> for SenderUnblockStatusDto {
    fn from(value: SenderUnblockStatus) -> Self {
        match value {
            SenderUnblockStatus::Pending => Self::Pending,
            SenderUnblockStatus::Failed => Self::Failed,
        }
    }
}

#[derive(Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct ConversationView {
    pub id: String,
    pub name: String,
    /// Personal nickname ("Rename for me"); omitted when unset. Never overwrites `name`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub nickname: Option<String>,
    pub preview: String,
    #[ts(type = "number")]
    pub unread: u64,
    pub messages: Vec<MessageView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub has_older_messages: Option<bool>,
    /// Native-provided reply addressees, excluding a confirmed self address.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub participants: Option<Vec<String>>,
    /// This row is the reusable recipientless composition, not an empty history.
    /// Draft flags are authoritative host metadata; do not infer them from an unloaded message list.
    #[serde(default)]
    pub recipientless_draft: bool,
    /// This draft row has no stored message history.
    /// Draft flags are authoritative host metadata; do not infer them from an unloaded message list.
    #[serde(default)]
    pub draft_only: bool,
    /// The draft has an active recipient compose intent, even when history exists.
    #[serde(default)]
    pub compose_intent: bool,
    pub pinned: bool,
    /// Effective folder from core: an archived conversation reads as `inbox` once a newer message arrives.
    #[ts(as = "ConversationFolderDto")]
    pub folder: ConversationFolder,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(as = "Option<ConversationFolderReasonDto>", optional)]
    pub folder_reason: Option<ConversationFolderReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(as = "Option<SenderUnblockStatusDto>", optional)]
    pub unblock: Option<SenderUnblockStatus>,
    pub can_unblock: bool,
    /// RCS encryption is only what Google reports; absent RCS facts make no claim.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub rcs_encryption: Option<bool>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(as = "Option<bool>", optional)]
    pub rcs_history_gap: bool,
    /// Present only for a group conversation (a roster or an RCS group mapping).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub group: Option<GroupView>,
    /// Reaction route the conversation offers; absent for draft-only rows.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub reaction_support: Option<reactions::ReactionSupportDto>,
    /// Gateway the reaction route uses; the UI reads its presence for the offline gate.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub reaction_gateway_id: Option<String>,
    /// Network the conversation belongs to; absent for carrier (phone-number) conversations.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub source: Option<ConversationSource>,
}

#[derive(Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct HistoryPage {
    pub conversation_id: String,
    pub messages: Vec<MessageView>,
    pub has_more: bool,
}

/// Sender side of a message view: `self` for outgoing, `other` for incoming.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "lowercase")]
pub enum MessageSender {
    #[serde(rename = "self")]
    SelfSent,
    Other,
}

/// Send or receipt status of a message. Serialized values are the UI contract's `MessageStatus`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "kebab-case")]
pub enum MessageStatus {
    QueuedLocal,
    ServerAccepted,
    GatewayPersisted,
    Preparing,
    Submitted,
    Sent,
    DeliveryConfirmed,
    FailedBeforeSubmit,
    FailedConfirmed,
    Unknown,
    Read,
}

/// Group refusal or outcome shown on a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
pub enum GroupHint {
    MembersChanged,
    UpdateRequired,
    Withdrawn,
    CreateUnknown,
    CreateNotRcs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "lowercase")]
pub enum MessageTransport {
    Sms,
    Mms,
    Rcs,
}

/// Cancellation state of a send. Serialized as the UI contract's `SendCancellationState`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "kebab-case")]
#[ts(rename = "SendCancellationState")]
pub enum SendCancellationStateDto {
    None,
    Requested,
    Confirmed,
    TooLate,
    Unknown,
}

/// Attachment state. Serialized as the UI contract's `AttachmentState`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "lowercase")]
#[ts(rename = "AttachmentState")]
pub enum AttachmentStateDto {
    Pending,
    Uploading,
    Failed,
    Ready,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "lowercase")]
pub enum AttachmentTransfer {
    Upload,
    Download,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "lowercase")]
pub enum MediaHold {
    Held,
    Requested,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "kebab-case")]
pub enum DraftAttachmentState {
    Saving,
    Local,
    Waiting,
    Uploading,
    Uploaded,
    UploadFailed,
    Downloading,
    DownloadFailed,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
pub enum RcsAttachmentState {
    Downloading,
    Stored,
    TooLarge,
    QuotaFull,
    Failed,
    Expired,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
pub enum RcsSendStatus {
    Sending,
    Sent,
    NotSent,
    SendFailed,
    OutcomeUnknown,
    MembersChanged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
pub enum MediaPreviewUnavailable {
    ThumbnailUnavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "kebab-case")]
pub enum MessageTimeFallbackKind {
    Sent,
    Delivered,
    ReceivedByPhone,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct MessageTimeFallbackView {
    pub at: String,
    pub kind: MessageTimeFallbackKind,
}

#[derive(Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct MessageView {
    pub id: String,
    pub revision: String,
    pub sender: MessageSender,
    /// Actual incoming sender, retained separately from the self/other display category.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub sender_address: Option<String>,
    /// The incoming sender's display name, set only for a network message that carried one. Carrier messages never set it.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub sender_name: Option<String>,
    pub body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub one_time_code: Option<String>,
    /// Empty only when the provider did not supply a timestamp; never synthesized from arrival.
    pub timestamp: String,
    /// Origin ordering time when no provider timestamp was supplied, as positive decimal epoch
    /// milliseconds. Used for chronological grouping only; never displayed as a sent or read time.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub ordered_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub status: Option<MessageStatus>,
    /// Gateway-recorded time of `status`, as positive decimal epoch milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub status_at: Option<String>,
    /// Prior gateway timestamp when `status_at` was cleared on `Read` and `timestamp` is empty.
    /// Preserves the provenance (`sent`, `delivered`, `received-by-phone`) without reusing `status_at`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub time_fallback: Option<MessageTimeFallbackView>,
    /// Group refusal or outcome the message view shows (see `group_hint`).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub group_hint: Option<GroupHint>,
    pub attachments: Vec<AttachmentView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub transport: Option<MessageTransport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub subject: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub participants: Option<Vec<String>>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    #[ts(as = "Option<bool>", optional)]
    pub rcs_reported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub send_cancellation: Option<SendCancellationView>,
    /// Recovery state of a carrier send that may not have reached the carrier (see `send_recovery`).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub send_recovery: Option<SendRecoveryView>,
    /// This device's explicit "Send again" copy of this message, independent of the recovery state.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub sent_again: Option<SentAgainView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub reactions: Option<Vec<MessageReactionView>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub own_reaction_request: Option<OwnReactionRequestView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub reactable: Option<ReactionRouteDto>,
    /// The message this one replies to; absent when the message is not a reply.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub reply_to: Option<MessageReplyView>,
    /// Network the message belongs to; absent for carrier messages. Carrier `transport` stays unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub network: Option<String>,
    /// Why a network message has no content (placeholder); absent for ordinary content and carrier messages.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub network_placeholder: Option<NetworkPlaceholderView>,
}

/// The reply target shown above a reply. `excerpt` is absent for a media-only target.
#[derive(Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct MessageReplyView {
    pub message_id: String,
    pub sender: MessageSender,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub sender_address: Option<String>,
    /// The quoted incoming sender's display name, for a network reply. Absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub sender_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub excerpt: Option<String>,
    /// Whether the target message is loaded on this device.
    pub available: bool,
}

#[derive(Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct SendCancellationView {
    pub state: SendCancellationStateDto,
    pub can_cancel: bool,
    pub requires_gateway_update: bool,
}

#[derive(Clone, Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentView {
    pub id: String,
    pub name: String,
    pub media_type: String,
    #[ts(type = "number")]
    pub byte_size: u64,
    pub state: AttachmentStateDto,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub error: Option<String>,
    /// Native-generated, re-encoded PNG thumbnail data URL only (never a path or SVG/HTML).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub preview_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub transfer: Option<AttachmentTransfer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub retryable: Option<bool>,
    /// A deferred original is waiting for the gateway's upload policy or an accepted manual sync.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub media_hold: Option<MediaHold>,
    /// Producer metadata links a ready thumbnail independently from the original's transfer state.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub media_meta: Option<Box<MediaMetadataView>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    #[ts(inline)]
    pub remote_state: Option<RemoteAttachmentStateDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub local_available: Option<bool>,
    /// Draft-transfer state, present only for attachments displayed in a draft.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub draft_state: Option<DraftAttachmentState>,
    /// Original position in an RCS message; used to address a retry demand safely.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub index: Option<u32>,
    /// Sanitized incoming RCS media state for a known receive placeholder.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub rcs_state: Option<RcsAttachmentState>,
    /// Sanitized outgoing RCS media state, never an internal ledger state.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub rcs_send_status: Option<RcsSendStatus>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaCursorView {
    pub sort_at_ms: String,
    pub local_order: String,
    pub message_id: String,
    pub attachment_position: u32,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaPageItemView {
    pub message_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sender_address: Option<String>,
    pub timestamp: String,
    pub attachment: AttachmentView,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_meta: Option<MediaMetadataView>,
    pub cursor: MediaCursorView,
}
#[derive(Clone, Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct MediaMetadataView {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub height: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub duration_ms: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub thumbnail: Option<AttachmentView>,
    /// `thumbnail_unavailable` is producer-authenticated v3 completion evidence, not a host guess.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub preview_unavailable: Option<MediaPreviewUnavailable>,
}

pub fn media_metadata_view(meta: peppy_client_core::MediaMetadata) -> MediaMetadataView {
    MediaMetadataView {
        width: meta.width,
        height: meta.height,
        duration_ms: meta.duration_ms.map(|value| value.to_string()),
        thumbnail: meta
            .thumbnail
            .as_ref()
            .map(|item| attachment_view(item, None, None)),
        preview_unavailable: meta
            .thumbnail
            .is_none()
            .then_some(MediaPreviewUnavailable::ThumbnailUnavailable),
    }
}

/// Snapshot/history callers can enrich each visible attachment without relying on attachment order.
pub fn message_attachment_media_metadata_view(
    client: &Client,
    message_id: MessageId,
    attachment_id: AttachmentId,
) -> Result<Option<MediaMetadataView>, Error> {
    client
        .message_attachment_media_metadata(message_id, attachment_id)
        .map(|metadata| metadata.map(media_metadata_view))
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaPageView {
    pub items: Vec<MediaPageItemView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<MediaCursorView>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaPageAroundView {
    pub target: MediaPageItemView,
    pub newer: Vec<MediaPageItemView>,
    pub older: Vec<MediaPageItemView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub newer_cursor: Option<MediaCursorView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub older_cursor: Option<MediaCursorView>,
}

#[derive(Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct DraftView {
    pub id: String,
    pub conversation_id: String,
    pub text: String,
    pub recipient_ids: Vec<String>,
    pub attachment_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub attachments: Option<Vec<AttachmentView>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub gateway_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub sim_id: Option<String>,
    pub revision: String,
    /// Group name for a draft to two or more members.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub group_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub sync: Option<DraftSyncView>,
}

impl std::fmt::Debug for DraftView {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DraftView")
            .field("id", &self.id)
            .field("conversation_id", &self.conversation_id)
            .field("revision", &self.revision)
            .field(
                "attachment_count",
                &self.attachments.as_ref().map_or(0, Vec::len),
            )
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "kebab-case")]
pub enum DraftSyncStateView {
    LocalOnly,
    SavedLocal,
    Syncing,
    Synced,
    Paused,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "kebab-case")]
pub enum DraftNoticeView {
    RestoredAfterExpiry,
    KeptAfterSent,
    UpdatedFromOtherDevice,
}

#[derive(Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct DraftSyncView {
    pub state: DraftSyncStateView,
    pub expires_at: Option<String>,
    pub conflicts: Vec<DraftConflictView>,
    pub notice: Option<DraftNoticeView>,
    pub send_requires_connection: bool,
}

#[derive(Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct DraftConflictView {
    pub branch_id: String,
    pub text: String,
    pub attachment_ids: Vec<String>,
    pub recipient_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub gateway_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub sim_id: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SendResultView {
    /// True only when the send was durably committed to the local encrypted outbox.
    pub accepted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Stored draft revision after the send (the cleared draft), for the next CAS save.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parts: Option<u32>,
    /// Current members and revision, only for a `members_changed` group refusal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<GroupRefusalView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refused_attachment_ids: Option<Vec<String>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicCopyView {
    pub url: String,
    pub expires_in_seconds: u64,
}

pub fn send_state_label(state: SendState) -> MessageStatus {
    match state {
        SendState::QueuedLocal => MessageStatus::QueuedLocal,
        SendState::AcceptedServer => MessageStatus::ServerAccepted,
        SendState::PersistedGateway => MessageStatus::GatewayPersisted,
        SendState::AttemptRecorded => MessageStatus::Preparing,
        SendState::SubmittedToOs => MessageStatus::Submitted,
        SendState::Sent => MessageStatus::Sent,
        SendState::Delivered => MessageStatus::DeliveryConfirmed,
        SendState::FailedBeforeSubmission => MessageStatus::FailedBeforeSubmit,
        SendState::FailedConfirmed => MessageStatus::FailedConfirmed,
        SendState::OutcomeUnknown => MessageStatus::Unknown,
    }
}

pub fn attachment_state_label(state: AttachmentState) -> AttachmentStateDto {
    match state {
        AttachmentState::PendingUpload => AttachmentStateDto::Uploading,
        AttachmentState::Uploaded | AttachmentState::Available => AttachmentStateDto::Ready,
        AttachmentState::PendingDownload => AttachmentStateDto::Pending,
    }
}

pub fn attachment_view(
    info: &AttachmentInfo,
    error: Option<String>,
    preview_url: Option<String>,
) -> AttachmentView {
    let retryable = error.as_ref().map(|_| true);
    AttachmentView {
        id: info.attachment_id.to_string(),
        name: info.display_name.clone(),
        media_type: info.media_type.clone(),
        byte_size: info.plaintext_bytes,
        state: if error.is_some() {
            AttachmentStateDto::Failed
        } else {
            attachment_state_label(info.state)
        },
        error,
        preview_url,
        transfer: match info.state {
            AttachmentState::PendingUpload => Some(AttachmentTransfer::Upload),
            AttachmentState::PendingDownload => Some(AttachmentTransfer::Download),
            AttachmentState::Uploaded | AttachmentState::Available => None,
        },
        retryable,
        media_hold: None,
        media_meta: None,
        remote_state: None,
        local_available: None,
        draft_state: None,
        index: None,
        rcs_state: None,
        rcs_send_status: None,
    }
}

/// Adds the durable deferred-original state without exposing its selection or transfer internals.
pub fn attachment_view_with_media_status(
    info: &AttachmentInfo,
    error: Option<String>,
    preview_url: Option<String>,
    status: Option<DeferredMediaStatus>,
) -> AttachmentView {
    let mut view = attachment_view(info, error, preview_url);
    view.media_hold = match status {
        Some(DeferredMediaStatus::Retryable { reason }) => {
            view.error = Some(reason.to_owned());
            Some(MediaHold::Held)
        }
        Some(DeferredMediaStatus::Held) => Some(MediaHold::Held),
        Some(DeferredMediaStatus::UploadQueued) => Some(MediaHold::Requested),
        Some(DeferredMediaStatus::Available) | None => None,
    };
    view
}

/// A failed snapshot lookup must neither expose an original nor invent a deferred-sync action.
pub fn snapshot_attachment_view(
    info: &AttachmentInfo,
    error: Option<String>,
    status: Result<Option<DeferredMediaStatus>, Error>,
) -> AttachmentView {
    match status {
        Ok(status) => attachment_view_with_media_status(info, error, None, status),
        Err(_) => {
            let mut view = attachment_view(
                info,
                Some("Media availability could not be verified. Refresh to try again.".into()),
                None,
            );
            view.state = AttachmentStateDto::Failed;
            view.retryable = Some(false);
            view
        }
    }
}

/// Converts media pages with the same deferred-original view used by message snapshots.
pub fn media_page_view_with_media_status(
    client: &Client,
    page: MediaPage,
) -> Result<MediaPageView, Error> {
    let items = page
        .items
        .into_iter()
        .map(|item| media_page_item_view_with_media_status(client, item))
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(MediaPageView {
        items,
        next_cursor: page.next_cursor.map(cursor_view),
    })
}

fn media_page_item_view_with_media_status(
    client: &Client,
    item: peppy_client_core::MediaPageItem,
) -> Result<MediaPageItemView, Error> {
    Ok(MediaPageItemView {
        message_id: item.message.record.message_id.to_string(),
        sender_address: (item.message.direction == Direction::Incoming)
            .then_some(item.message.sender_address)
            .flatten(),
        timestamp: positive_ms_to_decimal(item.message.sent_at_ms).unwrap_or_default(),
        attachment: attachment_view_with_media_status(
            &item.attachment,
            None,
            None,
            client.deferred_media_status(item.attachment.attachment_id)?,
        ),
        media_meta: item.media_meta.map(media_metadata_view),
        cursor: cursor_view(item.cursor),
    })
}

/// Converts media-page neighbors with deferred-original status.
pub fn media_page_around_view_with_media_status(
    client: &Client,
    page: MediaPageAround,
) -> Result<MediaPageAroundView, Error> {
    Ok(MediaPageAroundView {
        target: media_page_item_view_with_media_status(client, page.target)?,
        newer: page
            .newer
            .into_iter()
            .map(|item| media_page_item_view_with_media_status(client, item))
            .collect::<Result<Vec<_>, Error>>()?,
        older: page
            .older
            .into_iter()
            .map(|item| media_page_item_view_with_media_status(client, item))
            .collect::<Result<Vec<_>, Error>>()?,
        newer_cursor: page.newer_cursor.map(cursor_view),
        older_cursor: page.older_cursor.map(cursor_view),
    })
}

pub fn media_page_view(page: MediaPage) -> MediaPageView {
    MediaPageView {
        items: page.items.into_iter().map(media_page_item_view).collect(),
        next_cursor: page.next_cursor.map(cursor_view),
    }
}

pub fn media_page_around_view(page: MediaPageAround) -> MediaPageAroundView {
    MediaPageAroundView {
        target: media_page_item_view(page.target),
        newer: page.newer.into_iter().map(media_page_item_view).collect(),
        older: page.older.into_iter().map(media_page_item_view).collect(),
        newer_cursor: page.newer_cursor.map(cursor_view),
        older_cursor: page.older_cursor.map(cursor_view),
    }
}

fn cursor_view(cursor: peppy_client_core::MediaCursor) -> MediaCursorView {
    MediaCursorView {
        sort_at_ms: cursor.sort_at_ms.to_string(),
        local_order: cursor.local_order.to_string(),
        message_id: cursor.message_id.to_string(),
        attachment_position: cursor.attachment_position,
    }
}

fn media_page_item_view(item: peppy_client_core::MediaPageItem) -> MediaPageItemView {
    MediaPageItemView {
        message_id: item.message.record.message_id.to_string(),
        sender_address: (item.message.direction == Direction::Incoming)
            .then_some(item.message.sender_address)
            .flatten(),
        timestamp: positive_ms_to_decimal(item.message.sent_at_ms).unwrap_or_default(),
        attachment: attachment_view(&item.attachment, None, None),
        media_meta: item.media_meta.map(media_metadata_view),
        cursor: cursor_view(item.cursor),
    }
}

/// Display address of the other party.
pub fn counterpart(message: &Message) -> String {
    match message.payload.direction {
        Direction::Incoming => message
            .payload
            .sender_address
            .clone()
            .unwrap_or_else(|| "Unknown sender".into()),
        Direction::Outgoing if message.payload.recipients.is_empty() => "Unknown recipient".into(),
        Direction::Outgoing => message.payload.recipients.join(", "),
    }
}

pub fn message_view(message: &Message, attachments: Vec<AttachmentView>) -> MessageView {
    let timestamp = positive_ms_to_decimal(message.payload.sent_at_ms);
    let ordered_at = timestamp
        .is_none()
        .then(|| positive_ms_to_decimal(message.payload.ordered_at_ms))
        .flatten();
    MessageView {
        network: None,
        network_placeholder: None,
        id: message.payload.record.message_id.to_string(),
        revision: message.payload.record.source_sequence.0.to_string(),
        sender: if message.payload.direction == Direction::Outgoing {
            MessageSender::SelfSent
        } else {
            MessageSender::Other
        },
        sender_address: (message.payload.direction == Direction::Incoming)
            .then(|| message.payload.sender_address.clone())
            .flatten(),
        sender_name: None,
        body: message.payload.body.clone(),
        one_time_code: (message.payload.direction == Direction::Incoming)
            .then(|| peppy_client_core::one_time_code::detect(&message.payload.body))
            .flatten()
            .map(|code| code.code),
        timestamp: timestamp.unwrap_or_default(),
        ordered_at,
        status: message.send_state.map(send_state_label),
        status_at: positive_ms_to_decimal(message.status_at_ms),
        time_fallback: None,
        group_hint: message.send_refusal.and_then(group_hint),
        attachments,
        transport: match message.payload.transport {
            Transport::Sms => Some(MessageTransport::Sms),
            Transport::Mms => Some(MessageTransport::Mms),
            Transport::Rcs => None,
        },
        subject: message.payload.subject.clone(),
        participants: {
            let mut values = message.payload.recipients.clone();
            if let Some(sender) = &message.payload.sender_address
                && !values.contains(sender)
            {
                values.push(sender.clone());
            }
            (!values.is_empty()).then_some(values)
        },
        rcs_reported: false,
        send_cancellation: None,
        send_recovery: None,
        sent_again: None,
        reactions: reactions::reactions_view(&message.reactions),
        own_reaction_request: message
            .own_reaction_request
            .as_ref()
            .map(reactions::own_reaction_request_view),
        reactable: reactions::reactable_wire(message.reactable),
        reply_to: None,
    }
}

/// The message-level hint for a group refusal, one wire value per core reason. The composer
/// shows the same reasons on the send result; the message keeps them so they survive a restart
/// and reach every device.
fn group_hint(reason: SendRefusalReason) -> Option<GroupHint> {
    match reason {
        SendRefusalReason::MembersChanged => Some(GroupHint::MembersChanged),
        SendRefusalReason::UpdateRequired => Some(GroupHint::UpdateRequired),
        SendRefusalReason::Withdrawn => Some(GroupHint::Withdrawn),
        SendRefusalReason::CreateUnconfirmed => Some(GroupHint::CreateUnknown),
        SendRefusalReason::CreateNotRcs => Some(GroupHint::CreateNotRcs),
    }
}

fn positive_ms_to_decimal(value: Option<i64>) -> Option<String> {
    value
        .filter(|value| *value > 0)
        .map(|value| value.to_string())
}

pub fn draft_view(draft: &ComposeDraft) -> DraftView {
    DraftView {
        id: draft.draft_id.to_string(),
        conversation_id: draft.conversation_id.to_string(),
        text: draft.text.clone(),
        recipient_ids: draft.recipients.clone(),
        attachment_ids: draft
            .attachment_ids
            .iter()
            .map(ToString::to_string)
            .collect(),
        gateway_id: draft.route.as_ref().map(|route| match route {
            GatewayRoute::Carrier {
                gateway_device_id, ..
            }
            | GatewayRoute::RcsLink { gateway_device_id } => gateway_device_id.to_string(),
        }),
        sim_id: draft.route.as_ref().and_then(|route| match route {
            GatewayRoute::Carrier {
                subscription_id, ..
            } => Some(subscription_id.clone()),
            GatewayRoute::RcsLink { .. } => None,
        }),
        attachments: None,
        revision: draft.revision.to_string(),
        group_name: draft.group_name.clone(),
        sync: None,
    }
}

pub fn draft_view_with_sync(client: &Client, draft: &ComposeDraft) -> Result<DraftView, Error> {
    let mut view = draft_view(draft);
    let status = client.draft_sync_status(draft.draft_id)?;
    let state = match status.state {
        peppy_client_core::DraftSyncState::LocalOnly => DraftSyncStateView::LocalOnly,
        peppy_client_core::DraftSyncState::SavedLocal => DraftSyncStateView::SavedLocal,
        peppy_client_core::DraftSyncState::Syncing => DraftSyncStateView::Syncing,
        peppy_client_core::DraftSyncState::Synced => DraftSyncStateView::Synced,
        peppy_client_core::DraftSyncState::Paused => DraftSyncStateView::Paused,
        peppy_client_core::DraftSyncState::Failed => DraftSyncStateView::Failed,
    };
    view.sync = Some(DraftSyncView {
        state,
        expires_at: status
            .expires_at_ms
            .and_then(|ms| time::OffsetDateTime::from_unix_timestamp(ms / 1000).ok())
            .and_then(|value| {
                value
                    .format(&time::format_description::well_known::Rfc3339)
                    .ok()
            }),
        conflicts: status
            .conflicts
            .into_iter()
            .map(|conflict| DraftConflictView {
                branch_id: conflict.branch_id.to_string(),
                text: conflict.text,
                attachment_ids: conflict
                    .attachment_ids
                    .into_iter()
                    .map(|id| id.to_string())
                    .collect(),
                recipient_ids: conflict.recipient_ids,
                gateway_id: conflict.route.as_ref().map(|route| match route {
                    GatewayRoute::Carrier {
                        gateway_device_id, ..
                    }
                    | GatewayRoute::RcsLink { gateway_device_id } => gateway_device_id.to_string(),
                }),
                sim_id: conflict.route.as_ref().and_then(|route| match route {
                    GatewayRoute::Carrier {
                        subscription_id, ..
                    } => Some(subscription_id.clone()),
                    GatewayRoute::RcsLink { .. } => None,
                }),
            })
            .collect(),
        notice: status.notice.map(|notice| match notice {
            peppy_client_core::DraftNotice::RestoredAfterExpiry => {
                DraftNoticeView::RestoredAfterExpiry
            }
            peppy_client_core::DraftNotice::KeptAfterSent => DraftNoticeView::KeptAfterSent,
            peppy_client_core::DraftNotice::UpdatedFromOtherDevice => {
                DraftNoticeView::UpdatedFromOtherDevice
            }
        }),
        send_requires_connection: status.send_requires_connection,
    });
    Ok(view)
}

#[cfg(test)]
mod tests;

pub mod contact_error;
pub mod contacts;
pub use contact_error::{ContactError, ContactResult};

#[cfg(test)]
mod message_wire_tests;
