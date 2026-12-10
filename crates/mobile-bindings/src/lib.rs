//! Generated native facade for the shared SQLCipher client. Native hosts own
//! transport, scheduling, carrier effects, and secure persistence.

use peppy_client_core::phone_rules::PHONE_RULE_HELD_REASON;
use peppy_client_core::{
    AttachmentInfo, AttachmentRetentionClass, AttachmentRetentionState, AttachmentState,
    AttachmentUseKind, AttachmentUseOperationKind, AttachmentUseResponse, AttachmentUseState,
    Captured, CipherObject, Client, ClientConfig, ComposeDraftUpdate, ContactBookSelection,
    DatabaseKey, DeviceId, Error as CoreError, GatewayHostFacts, GatewayMmsCleanup,
    GatewayPlatform, GatewaySettings, HistoryImportConditions, IncomingSms, KeyProfile,
    MAX_SEAL_BATCH, MessageId, MmsAcquisitionInput, MmsAcquisitionState, MmsBackfillPause,
    MmsBackfillPhase, MmsBackfillRecheck, MmsBackfillRecheckConditions, MmsBackfillRecheckOutcome,
    MmsBackfillRecheckRequest, MmsBackfillScanPlan, MmsBeginOutcome, MmsLegacyBackfillState,
    MmsPreviewState, MmsProviderIdentityQuarantine, MmsSource, NativeKeyCache, NotificationCapture,
    NotificationCaptureOutcome, NotificationTarget, PermitBlock, PermitDecision,
    PhoneReadCandidate, PhoneReadTransport, ProviderRowRef, QuarantineReason, RcsReactionEntry,
    ReactionAction, ReactionAttemptDecision, ReactionRefusal, ReactionRequestId,
    ReactionResultState, ReceivedCommand, SendCancellationState, SendCancellationView, SendResult,
    SendState, SenderUnblockOutcome, SmsAcquisitionInput, SmsAcquisitionState, SmsHistoryStatus,
    SmsReconciliationPlan, SmsScanPlan, SmsSource, Transport, VaultCheckHeader, VaultId,
};
use std::{
    fmt,
    str::FromStr,
    sync::{Arc, Mutex},
};
use zeroize::Zeroizing;

mod account_access;
mod attachment_retention;
mod hosted;
pub mod newenrollment;
mod phone_rules;
mod rcs_native;
mod rcs_receive;
#[cfg(test)]
mod rcs_receive_tests;
mod rcs_status;
mod typing;
mod vault_identity;

pub use rcs_native::{
    NativeRcsBootstrapResolution, NativeRcsCommittedSend, NativeRcsContextTuple,
    NativeRcsMappingVerification, NativeRcsSendPreparation, NativeRcsTargetDecision,
    gateway_classify_rcs_target, gateway_next_rcs_context_tuple, gateway_next_rcs_mapping_revision,
    gateway_prepare_native_rcs_send, gateway_record_rcs_pre_effect_refusal,
    gateway_record_rcs_submitted, gateway_record_rcs_transport_ack,
    gateway_resolve_rcs_bootstrap_conversations, gateway_verify_rcs_mapping,
    rcs_canonicalizer_revision,
};
pub use rcs_status::{
    NativeRcsEligibility, NativeRcsEligibilityProjection, NativeRcsLinkState, NativeRcsLinkStatus,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum CapabilityState {
    Available,
    PermissionRequired,
    ApprovalRequired,
    RegionRestricted,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CapabilityDiagnostic {
    pub name: String,
    pub state: CapabilityState,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct GatewayHealth {
    pub enrollment_state: String,
    pub diagnostics: Vec<CapabilityDiagnostic>,
}

/// Platform-independent durable gateway preferences. Native code supplies only
/// current OS facts to `gateway_policy_decision`; it never persists those facts.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeGatewaySettings {
    pub mirroring_enabled: bool,
    pub mirroring_wifi_only: bool,
    pub skip_silent: bool,
    pub sms_sync_enabled: bool,
    pub mms_sync_enabled: bool,
    pub media_wifi_only: bool,
    pub phone_read_enabled: bool,
    pub notification_mark_read_enabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeGatewayPlatform {
    Android,
    Ios,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum NativeContactBookSelection {
    Inherited {
        book_id: String,
        retire_book_ids: Vec<String>,
    },
    Owned {
        book_id: String,
    },
    Wait,
    Mint,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeGatewayHostFacts {
    pub wifi_connected: bool,
    pub notification_listener_available: bool,
    pub sms_available: bool,
    pub notification_is_silent: bool,
    pub phone_read_available: bool,
    pub notification_mark_read_available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeGatewayCapabilities {
    pub notification_mirroring_supported: bool,
    pub sms_sync_supported: bool,
    pub mms_sync_supported: bool,
    pub rcs_supported: bool,
    pub phone_read_supported: bool,
    pub notification_mark_read_supported: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeGatewayPolicyDecision {
    pub capture_notification: bool,
    pub capture_sms: bool,
    pub capture_mms: bool,
    pub transfer_media: bool,
    pub rcs_supported: bool,
    pub apply_phone_read: bool,
    pub ingest_phone_read: bool,
    pub apply_notification_mark_read: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativePhoneReadTransport {
    SMS,
    MMS,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeProviderRowRef {
    pub source_generation: String,
    pub subscription_id: String,
    pub provider_message_id: String,
    pub provider_thread_id: String,
    pub provider_date_ms: i64,
    pub source_row_fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativePhoneReadEffect {
    pub message_id: String,
    pub row: NativeProviderRowRef,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativePhoneReadCandidate {
    pub message_id: String,
    pub transport: NativePhoneReadTransport,
    pub local_order: i64,
    pub row: NativeProviderRowRef,
    pub transaction_id: Option<String>,
}

/// Android's local message-history source facts. The provider UUID stays on this device; the host
/// never states exhaustion, which Rust derives from durable history evidence.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeMessageHistorySourceFacts {
    pub provider_generation: String,
    pub sms: bool,
    pub mms: bool,
    pub permission: bool,
    pub policy: bool,
    pub force_republish: bool,
}

#[derive(Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeOpenConfig {
    pub database_path: String,
    pub vault_id: String,
    pub device_id: String,
    /// Exactly 32 random bytes supplied by native secure storage.
    pub database_key: Vec<u8>,
}

impl fmt::Debug for NativeOpenConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NativeOpenConfig")
            .field("database_path", &self.database_path)
            .field("vault_id", &self.vault_id)
            .field("device_id", &self.device_id)
            .field("database_key", &"<redacted>")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeVaultMaterial {
    pub profile_json: String,
    pub header_json: String,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeIncomingSms {
    pub conversation_id: Option<String>,
    pub sender_address: String,
    pub body: String,
    pub provider_message_id: Option<String>,
    pub imported: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeSmsSource {
    pub source_generation: String,
    pub subscription_id: String,
    pub provider_message_id: String,
    pub provider_thread_id: Option<String>,
    pub broadcast_id: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeSmsProviderAcquisitionInput {
    pub source: NativeSmsSource,
    pub incoming: bool,
    pub sender_address: Option<String>,
    pub recipients: Vec<String>,
    pub body: String,
    pub imported: bool,
    pub sent_at_ms: Option<i64>,
    pub date_sent_ms: Option<i64>,
    pub creator: Option<String>,
    pub provider_read: Option<bool>,
    pub source_row_fingerprint: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeSmsAcquisitionState {
    Pending,
    Unavailable,
    Complete,
    Paused,
}
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeSmsAcquisition {
    pub acquisition_id: String,
    pub conversation_id: String,
    pub input: NativeSmsProviderAcquisitionInput,
    pub state: NativeSmsAcquisitionState,
    pub reason: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeSmsScanStatus {
    pub checkpoint: Option<String>,
    pub history_complete: bool,
    pub paused: bool,
    pub reason: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeSmsScanPlan {
    pub source_generation: String,
    pub subscription_id: String,
    pub imported: bool,
    pub checkpoint: Option<String>,
    pub descending: bool,
    pub history_floor: Option<String>,
    pub history_upper_bound: Option<String>,
    pub history_complete: bool,
    pub paused: bool,
    pub pending_recheck_cursor: Option<String>,
    pub live_gap: Option<NativeSmsLiveGapPlan>,
    pub budget: u64,
}
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeSmsLiveGapPlan {
    pub source_generation: String,
    pub subscription_id: String,
    pub upper_bound: String,
    pub floor: String,
    pub cursor: Option<String>,
    pub token: String,
}
/// Current host conditions used solely to increase text-history capture throughput.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct NativeHistoryImportConditions {
    pub unmetered_network: bool,
    pub charging: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeSmsReconciliationPlan {
    pub source_generation: String,
    pub subscription_id: String,
    pub cursor: Option<String>,
    pub upper_bound: String,
    pub floor: Option<String>,
    pub history_upper_bound: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeSmsHistoryStatus {
    pub baseline_initialized: bool,
    pub scanning: bool,
    pub history_complete: bool,
    pub paused: bool,
    pub provider_error: bool,
    pub pending_count: u64,
    pub ambiguous_count: u64,
}
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeMmsSource {
    pub source_generation: String,
    pub subscription_id: String,
    pub provider_message_id: String,
    pub provider_thread_id: Option<String>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeMmsBackfillPause {
    AbsoluteRecoveryCapacity,
    RecoveryCapacity,
    LocalCapacity,
    RemoteStorage,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeMmsBackfillPhase {
    Live,
    LiveGap,
    ProviderRescan,
    History,
    Recheck,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeMmsBackfillDirection {
    Incoming,
    Outgoing,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeMmsBackfillRecheckOutcome {
    Verified,
    Progress,
    UnchangedUnavailable,
    UnchangedPartUnavailable,
    TransientFailure,
    ProviderChanged,
    AwaitingProvider,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct NativeMmsBackfillRecheckConditions {
    pub charging: bool,
    pub capacity_changed: bool,
    pub explicit_refresh: bool,
    pub provider_changed: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeMmsLegacyBackfillState {
    pub history_baseline: Option<String>,
    pub import_history: Option<bool>,
    pub recheck_cursor: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeMmsBackfillStatus {
    pub baseline_initialized: bool,
    pub history_upper_bound: Option<String>,
    pub history_complete: bool,
    pub pause: Option<NativeMmsBackfillPause>,
    pub pending_count: u64,
    pub quarantined_count: u64,
    pub recheck_cursor: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeMmsBackfillScanPlan {
    pub phase: NativeMmsBackfillPhase,
    pub source_generation: String,
    pub subscription_id: String,
    pub cursor: Option<String>,
    pub provider_rescan_token: Option<String>,
    pub live_gap_token: Option<String>,
    pub descending: bool,
    pub history_floor: Option<String>,
    pub history_upper_bound: Option<String>,
    pub history_complete: bool,
    pub paused: bool,
    pub pause: Option<NativeMmsBackfillPause>,
    pub budget: u64,
}
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeMmsBackfillRecheckRequest {
    pub acquisition_id: String,
    pub provider_message_id: String,
    pub direction: NativeMmsBackfillDirection,
    pub state: NativeMmsAcquisitionState,
}
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeMmsBackfillRecheck {
    pub requests: Vec<NativeMmsBackfillRecheckRequest>,
    pub cursor: Option<String>,
    pub budget: u64,
    pub continuation_due: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeMmsAcquisitionInput {
    pub source: NativeMmsSource,
    pub incoming: bool,
    pub sender_address: Option<String>,
    pub recipients: Vec<String>,
    pub subject: Option<String>,
    pub body: String,
    pub imported: bool,
    pub observed_at_ms: i64,
    pub provider_read: Option<bool>,
    pub transaction_id: Option<String>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeMmsAcquisitionState {
    Pending,
    Blocked,
    Unavailable,
    Complete,
}
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeMmsAcquisition {
    pub acquisition_id: String,
    pub conversation_id: String,
    pub input: NativeMmsAcquisitionInput,
    pub state: NativeMmsAcquisitionState,
    pub reason: Option<String>,
    pub attachment_ids: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeMmsProviderIdentityQuarantine {
    pub source: NativeMmsSource,
    pub incoming: bool,
    pub reason: String,
}
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum NativeMmsBeginOutcome {
    Acquired {
        // UniFFI lowers Box<Record> transparently while keeping this enum compact.
        acquisition: Box<NativeMmsAcquisition>,
    },
    Quarantined {
        quarantine: NativeMmsProviderIdentityQuarantine,
    },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeMmsPreviewState {
    Pending,
    Deferred,
    PermanentlyUnavailable,
    Ready,
}
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeMmsAcquisitionPart {
    pub provider_part_id: String,
    pub attachment_id: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration_ms: Option<u64>,
    pub thumbnail_attachment_id: Option<String>,
    pub preview_state: NativeMmsPreviewState,
    pub metadata_recorded: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeMmsReplyContext {
    pub recipients: Vec<String>,
    /// Deprecated; always None.
    pub blocked_reason: Option<String>,
    pub subject: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeCaptured {
    pub message_id: String,
    pub conversation_id: String,
    pub duplicate: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeNotificationCapture {
    pub notification_key: String,
    pub instance: String,
    pub package_name: String,
    pub app_name: String,
    pub title: String,
    pub text: String,
    pub category: Option<String>,
    pub posted_at: i64,
    pub dismissible: bool,
    pub app_icon_png_base64: Option<String>,
    pub mark_read_supported: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeNotificationTarget {
    pub source_device_id: String,
    pub notification_key: String,
    pub lifetime: String,
}
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeMirroredNotification {
    pub target: NativeNotificationTarget,
    pub package_name: String,
    pub app_name: String,
    pub title: String,
    pub text: String,
    pub category: Option<String>,
    pub posted_at: i64,
    pub dismissible: bool,
    pub seen: bool,
    pub dismissal_pending: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeAppFilter {
    pub source_device_id: String,
    pub package_name: String,
    pub app_name: String,
    pub muted: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeNotificationSnapshot {
    pub notifications: Vec<NativeMirroredNotification>,
    pub app_filters: Vec<NativeAppFilter>,
}
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeNotificationMarkRead {
    pub id: String,
    pub target: NativeNotificationTarget,
    pub instance: String,
}
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeNotificationDismissal {
    pub id: String,
    pub target: NativeNotificationTarget,
    pub instance: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeNotificationCaptureOutcome {
    Captured,
    Duplicate,
    FilteredOut,
    DroppedLocked,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeConversation {
    pub conversation_id: String,
    pub unread_count: u64,
    pub pinned: bool,
    pub rcs_encryption: Option<bool>,
    pub rcs_history_gap: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeSenderUnblockWork {
    pub request_id: String,
    pub numbers: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeSenderUnblockOutcome {
    Unblocked,
    NotBlocked,
    NotAllowed,
    Failed,
}

/// Sanitized message presentation data. Database keys, passphrases, purpose keys,
/// and envelope encryption keys are never returned through this record.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeMessage {
    pub message_id: String,
    pub conversation_id: String,
    pub sender_address: Option<String>,
    pub recipients: Vec<String>,
    pub body: String,
    pub subject: Option<String>,
    pub transport: String,
    pub attachment_ids: Vec<String>,
    pub incoming: bool,
    pub seen: bool,
    pub send_state: Option<String>,
    /// The gateway's recorded group refusal for this send (`members_changed`, `update_required`,
    /// `withdrawn`, `create_unconfirmed`, or `create_not_rcs`), when there is one.
    pub send_refusal: Option<String>,
    pub sent_at_ms: Option<i64>,
    pub rcs_status: Option<String>,
    pub rcs_reported: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeComposeDraft {
    pub draft_id: String,
    pub conversation_id: String,
    pub text: String,
    pub recipients: Vec<String>,
    pub attachment_ids: Vec<String>,
    /// Opaque `GatewayRoute` JSON owned by Rust's protocol crate.
    pub route_json: Option<String>,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeComposeDraftUpdate {
    pub text: String,
    pub recipients: Vec<String>,
    pub attachment_ids: Vec<String>,
    pub route_json: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeQueuedSend {
    pub message_id: String,
    pub command_id: String,
    pub envelope_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeIngestState {
    Journaled,
    Duplicate,
    Quarantined,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeIngestResult {
    pub state: NativeIngestState,
    pub quarantine_reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativePermitState {
    Permit,
    AlreadyAttempted,
    NotReceived,
    StaleEpoch,
    EpochNotActive,
    MediaUnavailable,
    Historical,
    CancellationRequested,
    /// A phone rule holds or refuses this command. Nothing was sent.
    RuleHeld,
    RestoreGuarded,
    RouteUnavailable,
    UnknownRoute,
    MappingUnproven,
    CarrierOnlyProofUnavailable,
    GroupMembersChanged,
    GroupUpdateRequired,
    GroupWithdrawn,
    GroupCreateUnconfirmed,
    GroupCreateNotRcs,
    /// The group create is needed or in flight, or its proof is pending. Nothing was sent.
    GroupCreatePending,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeSendCancellationState {
    None,
    Requested,
    Confirmed,
    TooLate,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeSendCancellationView {
    pub state: NativeSendCancellationState,
    pub can_request: bool,
    pub requires_gateway_update: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeReactionRefusal {
    Expired,
    MessageUnavailable,
    NotRcs,
    LinkUnavailable,
    Rejected,
    Busy,
    InvalidEmoji,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeReactionOutcome {
    Sent,
    Unknown,
    NotSent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeReactionAction {
    Add,
    Switch,
    Remove,
    Noop,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeReactionJob {
    pub request_id: String,
    pub message_id: String,
    pub conversation_id: String,
    pub emoji: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeGroupMemberChangeAction {
    Add,
    Remove,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeGroupMemberChangeRefusal {
    Expired,
    MembersChanged,
    AlreadyMember,
    NotMember,
    GroupUnavailable,
    LinkUnavailable,
    Rejected,
    Busy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeGroupMemberChangeOutcome {
    Done,
    NotDone,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeGroupMemberChangeJob {
    pub request_id: String,
    pub conversation_id: String,
    pub google_conversation_id: String,
    pub action: NativeGroupMemberChangeAction,
    pub member: String,
    pub member_digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum NativeGroupMemberChangeAttemptDecision {
    Proceed {
        job: NativeGroupMemberChangeJob,
    },
    Refused {
        reason: NativeGroupMemberChangeRefusal,
    },
    NotPending,
}

/// One reaction entry as the RCS link reported it, before core canonicalises the addresses.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeRcsReactionEntry {
    pub emoji: String,
    pub is_self: bool,
    pub addresses: Vec<String>,
    pub unresolved_actors: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeReactionAttemptDecision {
    pub permitted: bool,
    pub request_id: Option<String>,
    pub google_conversation_id: Option<String>,
    pub google_message_id: Option<String>,
    pub action: Option<NativeReactionAction>,
    pub emoji: Option<String>,
    pub reason: Option<NativeReactionRefusal>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeCarrierCommand {
    pub command_id: String,
    pub subscription_id: String,
    pub message: NativeMessage,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativePermit {
    pub state: NativePermitState,
    /// Present only when state is Permit. Only that state authorizes a carrier effect.
    pub command: Option<NativeCarrierCommand>,
    pub existing_send_state: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeSendResult {
    Submitted,
    Sent,
    Delivered,
    FailedBeforeSubmission,
    FailedConfirmed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeAttachmentState {
    PendingUpload,
    Uploaded,
    PendingDownload,
    Available,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeAttachmentInfo {
    pub attachment_id: String,
    pub media_type: String,
    pub display_name: String,
    pub plaintext_bytes: u64,
    pub ciphertext_bytes: u64,
    pub ciphertext_sha256: String,
    pub state: NativeAttachmentState,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeCipherObject {
    pub attachment_id: String,
    pub ciphertext_bytes: u64,
    pub ciphertext_sha256: String,
    pub remote_object_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeAttachmentUseKind {
    MessageHistory,
    PendingSend,
    ContactPhoto,
    RestoreCritical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeAttachmentUseOperationKind {
    Register,
    Release,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativePendingAttachmentRetentionOperation {
    pub operation: NativeAttachmentUseOperationKind,
    pub use_id: String,
    pub attachment_id: String,
    pub device_id: String,
    pub kind: NativeAttachmentUseKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeAttachmentUseState {
    Registered,
    Released,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeAttachmentUseResponse {
    pub use_id: String,
    pub attachment_id: String,
    pub device_id: String,
    pub kind: NativeAttachmentUseKind,
    pub state: NativeAttachmentUseState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeAttachmentRetentionClass {
    Protected,
    MessageMedia,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct NativeAttachmentUploadRetention {
    pub retention_class: NativeAttachmentRetentionClass,
    pub reference_tracking: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeRemoteAttachmentState {
    Available,
    RemovedByStoragePolicy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct NativeAttachmentRetentionState {
    pub remote: NativeRemoteAttachmentState,
    pub local_available: bool,
}

/// Bounded Android-only cleanup of finalized gateway MMS capture ciphertext.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct NativeGatewayMmsCleanup {
    pub marked: u32,
    pub unlinked: u32,
    pub pending_unlink: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum SyncStepState {
    Completed,
    Canceled,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SyncStepResult {
    pub state: SyncStepState,
    pub effects_started: u32,
}

/// A bounded native work result. After publishing a snapshot, hosts must keep
/// calling `apply_pending` until `snapshot_remaining` is zero; `applied == 0`
/// alone does not mean published history has drained.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeApplyReport {
    pub applied: u64,
    pub quarantined: u64,
    pub waiting_for_keys: u64,
    pub drained: u64,
    pub snapshot_remaining: u64,
    pub superseded: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeSnapshotPurpose {
    Resync,
    Restore,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeSnapshotProgress {
    pub generation: u64,
    pub high_water: String,
    pub expected_records: u64,
    pub received_records: u64,
    pub last_cursor: String,
    pub server_compaction_generation: Option<String>,
    pub manifest: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeSnapshotManifestEntry {
    pub cursor: String,
    pub digest: String,
    pub flags: u8,
}
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeSnapshotManifestProgress {
    pub progress: NativeSnapshotProgress,
    pub missing: u32,
}

/// State of the newest authoritative (server compaction) snapshot projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeSnapshotProjectionState {
    Draining,
    Staging,
    Promoted,
    /// Not promoted; live state was left unchanged. Fetch a new snapshot after `reason`.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeSnapshotProjectionStatus {
    pub generation: u64,
    pub high_water: String,
    pub state: NativeSnapshotProjectionState,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeSnapshotReport {
    pub journaled: u64,
    pub duplicate: u64,
    pub quarantined: u64,
    pub receive_cursor: String,
}

/// Opaque server snapshot JSON. Rust canonicalizes it exactly as `ingest_raw`,
/// preserving malformed records for quarantine during the later bounded drain.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeRawSnapshotRecord {
    pub cursor: String,
    pub envelope_json: Vec<u8>,
}

/// Stable, non-secret error codes for generated hosts.
#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum MobileBindingsError {
    #[error("the native client handle has been closed")]
    Closed,
    #[error("invalid native request")]
    InvalidRequest,
    #[error("database key must be exactly 32 bytes")]
    InvalidDatabaseKey,
    #[error("database key does not open this database")]
    WrongDatabaseKey,
    #[error("database unavailable or corrupt")]
    Database,
    #[error("unsupported local schema version")]
    UnsupportedSchema,
    #[error("database belongs to a different vault or device")]
    IdentityMismatch,
    #[error("passphrase does not open this vault profile")]
    WrongPassphrase,
    #[error("invalid passphrase or profile")]
    InvalidProfile,
    #[error("cryptographic operation failed")]
    Crypto,
    #[error("cursor conflict")]
    Conflict,
    #[error("record not found")]
    NotFound,
    #[error("stale draft")]
    StaleDraft,
    #[error("native key cache was malformed or altered")]
    InvalidKeyCache,
    #[error("keys for this epoch are unavailable")]
    KeysUnavailable,
    #[error("attachment media is invalid or unavailable")]
    InvalidMedia,
    #[error("attachment was removed by storage policy")]
    AttachmentRemovedByStoragePolicy,
    #[error("native media storage is unavailable")]
    Storage,
    #[error("MMS acquisition limit reached")]
    MmsAcquisitionLimit,
    #[error("MMS pending media quota exceeded")]
    MmsMediaQuota,
    #[error("SMS acquisition capacity reached")]
    SmsCapacity,
    #[error("snapshot exceeds what this build can import")]
    SnapshotTooLarge,
    #[error("internal native state is unavailable")]
    LockPoisoned,
    #[error("group members changed")]
    GroupMembersChanged,
    #[error("held by a phone rule")]
    RuleHeld,
}

impl From<CoreError> for MobileBindingsError {
    fn from(value: CoreError) -> Self {
        match value {
            CoreError::InvalidRequest(reason)
                if reason == PHONE_RULE_HELD_REASON
                    || reason == peppy_client_core::GROUP_LINK_HELD_REASON =>
            {
                Self::RuleHeld
            }
            CoreError::InvalidDatabaseKey => Self::InvalidDatabaseKey,
            CoreError::WrongDatabaseKey => Self::WrongDatabaseKey,
            CoreError::Database => Self::Database,
            CoreError::UnsupportedSchema => Self::UnsupportedSchema,
            CoreError::IdentityMismatch => Self::IdentityMismatch,
            CoreError::WrongPassphrase => Self::WrongPassphrase,
            CoreError::InvalidPassphrase | CoreError::InvalidProfile | CoreError::StaleKeyEpoch => {
                Self::InvalidProfile
            }
            CoreError::Crypto => Self::Crypto,
            CoreError::InvalidRequest(_)
            | CoreError::InvalidCursor
            | CoreError::NoAttempt
            | CoreError::IllegalTransition { .. }
            | CoreError::SendAgainNotAllowed => Self::InvalidRequest,
            CoreError::Conflict
            | CoreError::ExistingCommandConflict
            | CoreError::AlreadySentAgain => Self::Conflict,
            CoreError::NotFound | CoreError::SendAgainAttachmentsUnavailable => Self::NotFound,
            CoreError::StaleDraft { .. }
            | CoreError::DraftClearedBySend { .. }
            | CoreError::DraftMoved { .. } => Self::StaleDraft,
            CoreError::DraftNotDiscardable
            | CoreError::DraftNotSynced
            | CoreError::RecipientlessDraftExists
            | CoreError::DraftMergeOverflow
            | CoreError::AlreadyAttempted(_) => Self::Conflict,
            CoreError::InvalidKeyCache => Self::InvalidKeyCache,
            CoreError::KeysUnavailable => Self::KeysUnavailable,
            CoreError::InvalidMedia => Self::InvalidMedia,
            CoreError::AttachmentRemovedByStoragePolicy => Self::AttachmentRemovedByStoragePolicy,
            CoreError::Storage => Self::Storage,
            CoreError::SnapshotMismatch => Self::Conflict,
            CoreError::SnapshotTooLarge => Self::SnapshotTooLarge,
            CoreError::MmsAcquisitionLimit => Self::MmsAcquisitionLimit,
            CoreError::MmsMediaQuota => Self::MmsMediaQuota,
            CoreError::SmsCapacity => Self::SmsCapacity,
            CoreError::GroupMembersChanged => Self::GroupMembersChanged,
            // Native hosts never select the deferred recovery mode, so this is not reached there.
            CoreError::RecoveryPending => Self::Conflict,
        }
    }
}

#[cfg(test)]
mod draft_sync_error_tests {
    use super::{CoreError, MobileBindingsError};

    #[test]
    fn unsynced_draft_maps_to_the_existing_retryable_conflict() {
        assert!(matches!(
            MobileBindingsError::from(CoreError::DraftNotSynced),
            MobileBindingsError::Conflict
        ));
    }

    #[test]
    fn a_phone_rule_hold_maps_to_rule_held_and_other_invalid_requests_stay_invalid() {
        assert!(matches!(
            MobileBindingsError::from(CoreError::InvalidRequest(
                peppy_client_core::phone_rules::PHONE_RULE_HELD_REASON
            )),
            MobileBindingsError::RuleHeld
        ));
        assert!(matches!(
            MobileBindingsError::from(CoreError::InvalidRequest("invalid command id")),
            MobileBindingsError::InvalidRequest
        ));
    }

    #[test]
    fn a_group_link_hold_maps_to_rule_held() {
        assert!(matches!(
            MobileBindingsError::from(CoreError::InvalidRequest(
                "held for the phone linked to this group"
            )),
            MobileBindingsError::RuleHeld
        ));
    }
}

#[derive(uniffi::Object)]
pub struct NativeClient {
    client: Mutex<Option<Client>>,
}

/// Owns a core-created temporary plaintext file. It is deleted when this handle
/// is disposed or dropped; callers must never forward its path to a web view.
#[derive(uniffi::Object)]
pub struct NativePlaintextHandle {
    file: Mutex<Option<peppy_client_core::NativePlaintextFile>>,
}

fn parse_id<T: FromStr>(value: &str) -> Result<T, MobileBindingsError> {
    value
        .parse()
        .map_err(|_| MobileBindingsError::InvalidRequest)
}

fn parse_cursor(value: String) -> Result<peppy_client_core::Cursor, MobileBindingsError> {
    parse_canonical_u64(&value).map(peppy_client_core::Cursor)
}

fn parse_canonical_u64(value: &str) -> Result<u64, MobileBindingsError> {
    let parsed = value
        .parse::<u64>()
        .map_err(|_| MobileBindingsError::InvalidRequest)?;
    if parsed.to_string() != value {
        return Err(MobileBindingsError::InvalidRequest);
    }
    Ok(parsed)
}

fn hex_digest(value: &str) -> Result<[u8; 32], MobileBindingsError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(MobileBindingsError::InvalidRequest);
    }
    let mut digest = [0; 32];
    let (pairs, []) = value.as_bytes().as_chunks::<2>() else {
        return Err(MobileBindingsError::InvalidRequest);
    };
    for (index, pair) in pairs.iter().enumerate() {
        let high = (pair[0] as char)
            .to_digit(16)
            .ok_or(MobileBindingsError::InvalidRequest)?;
        let low = (pair[1] as char)
            .to_digit(16)
            .ok_or(MobileBindingsError::InvalidRequest)?;
        digest[index] = ((high << 4) | low) as u8;
    }
    Ok(digest)
}

/// Stable host-facing names; these exact strings are part of the native contract.
fn send_state_name(state: SendState) -> &'static str {
    match state {
        SendState::QueuedLocal => "QueuedLocal",
        SendState::AcceptedServer => "AcceptedServer",
        SendState::PersistedGateway => "PersistedGateway",
        SendState::AttemptRecorded => "AttemptRecorded",
        SendState::SubmittedToOs => "SubmittedToOs",
        SendState::Sent => "Sent",
        SendState::Delivered => "Delivered",
        SendState::FailedBeforeSubmission => "FailedBeforeSubmission",
        SendState::FailedConfirmed => "FailedConfirmed",
        SendState::OutcomeUnknown => "OutcomeUnknown",
    }
}

fn reaction_refusal(reason: NativeReactionRefusal) -> ReactionRefusal {
    match reason {
        NativeReactionRefusal::Expired => ReactionRefusal::Expired,
        NativeReactionRefusal::MessageUnavailable => ReactionRefusal::MessageUnavailable,
        NativeReactionRefusal::NotRcs => ReactionRefusal::NotRcs,
        NativeReactionRefusal::LinkUnavailable => ReactionRefusal::LinkUnavailable,
        NativeReactionRefusal::Rejected => ReactionRefusal::Rejected,
        NativeReactionRefusal::Busy => ReactionRefusal::Busy,
        NativeReactionRefusal::InvalidEmoji => ReactionRefusal::InvalidEmoji,
    }
}

fn group_member_change_refusal(
    reason: NativeGroupMemberChangeRefusal,
) -> peppy_client_core::GroupMemberChangeRefusal {
    use peppy_client_core::GroupMemberChangeRefusal as Core;
    match reason {
        NativeGroupMemberChangeRefusal::Expired => Core::Expired,
        NativeGroupMemberChangeRefusal::MembersChanged => Core::MembersChanged,
        NativeGroupMemberChangeRefusal::AlreadyMember => Core::AlreadyMember,
        NativeGroupMemberChangeRefusal::NotMember => Core::NotMember,
        NativeGroupMemberChangeRefusal::GroupUnavailable => Core::GroupUnavailable,
        NativeGroupMemberChangeRefusal::LinkUnavailable => Core::LinkUnavailable,
        NativeGroupMemberChangeRefusal::Rejected => Core::Rejected,
        NativeGroupMemberChangeRefusal::Busy => Core::Busy,
    }
}

fn native_group_member_change_refusal(
    reason: peppy_client_core::GroupMemberChangeRefusal,
) -> NativeGroupMemberChangeRefusal {
    use peppy_client_core::GroupMemberChangeRefusal as Core;
    match reason {
        Core::Expired => NativeGroupMemberChangeRefusal::Expired,
        Core::MembersChanged => NativeGroupMemberChangeRefusal::MembersChanged,
        Core::AlreadyMember => NativeGroupMemberChangeRefusal::AlreadyMember,
        Core::NotMember => NativeGroupMemberChangeRefusal::NotMember,
        Core::GroupUnavailable => NativeGroupMemberChangeRefusal::GroupUnavailable,
        Core::LinkUnavailable => NativeGroupMemberChangeRefusal::LinkUnavailable,
        Core::Rejected => NativeGroupMemberChangeRefusal::Rejected,
        Core::Busy => NativeGroupMemberChangeRefusal::Busy,
    }
}

fn native_group_member_change_job(
    job: peppy_client_core::GroupMemberChangeJob,
) -> NativeGroupMemberChangeJob {
    NativeGroupMemberChangeJob {
        request_id: job.request_id.to_string(),
        conversation_id: job.conversation_id.to_string(),
        google_conversation_id: job.google_conversation_id,
        action: match job.action {
            peppy_client_core::GroupMemberChangeAction::Add => NativeGroupMemberChangeAction::Add,
            peppy_client_core::GroupMemberChangeAction::Remove => {
                NativeGroupMemberChangeAction::Remove
            }
        },
        member: job.member,
        member_digest: job.member_digest,
    }
}

#[cfg(test)]
mod group_member_change_binding_tests {
    use super::*;

    #[test]
    fn refusal_conversions_round_trip() {
        use NativeGroupMemberChangeRefusal as Native;
        use peppy_client_core::GroupMemberChangeRefusal as Core;
        for (native, core) in [
            (Native::Expired, Core::Expired),
            (Native::MembersChanged, Core::MembersChanged),
            (Native::AlreadyMember, Core::AlreadyMember),
            (Native::NotMember, Core::NotMember),
            (Native::GroupUnavailable, Core::GroupUnavailable),
            (Native::LinkUnavailable, Core::LinkUnavailable),
            (Native::Rejected, Core::Rejected),
            (Native::Busy, Core::Busy),
        ] {
            assert_eq!(group_member_change_refusal(native), core);
            assert_eq!(native_group_member_change_refusal(core), native);
        }
    }

    #[test]
    fn job_conversion_preserves_ids_and_fields() {
        let request_id = uuid::Uuid::new_v4().to_string();
        let conversation_id = uuid::Uuid::new_v4().to_string();
        for (action, expected) in [
            (
                peppy_client_core::GroupMemberChangeAction::Add,
                NativeGroupMemberChangeAction::Add,
            ),
            (
                peppy_client_core::GroupMemberChangeAction::Remove,
                NativeGroupMemberChangeAction::Remove,
            ),
        ] {
            let job = native_group_member_change_job(peppy_client_core::GroupMemberChangeJob {
                request_id: request_id.parse().unwrap(),
                conversation_id: conversation_id.parse().unwrap(),
                google_conversation_id: "google".into(),
                action,
                member: "+12025550104".into(),
                member_digest: "digest".into(),
            });
            assert_eq!(
                job,
                NativeGroupMemberChangeJob {
                    request_id: request_id.clone(),
                    conversation_id: conversation_id.clone(),
                    google_conversation_id: "google".into(),
                    action: expected,
                    member: "+12025550104".into(),
                    member_digest: "digest".into(),
                }
            );
        }
    }

    #[test]
    fn malformed_request_ids_are_rejected() {
        let client = NativeClient {
            client: Mutex::new(None),
        };
        assert!(matches!(
            client.begin_group_member_change_attempt("bad".into()),
            Err(MobileBindingsError::InvalidRequest)
        ));
        assert!(matches!(
            client.record_group_member_change_outcome(
                "bad".into(),
                NativeGroupMemberChangeOutcome::Unknown,
                None
            ),
            Err(MobileBindingsError::InvalidRequest)
        ));
    }

    #[test]
    fn refresh_fence_methods_reject_closed_client() {
        let client = NativeClient {
            client: Mutex::new(None),
        };
        assert!(matches!(
            client.begin_group_member_change_refresh(),
            Err(MobileBindingsError::Closed)
        ));
        assert!(matches!(
            client.release_group_member_change_fences(u64::MAX, "token".into()),
            Err(MobileBindingsError::Closed)
        ));
    }

    #[test]
    fn outcomes_and_refresh_fences_reach_core() {
        let path =
            std::env::temp_dir().join(format!("peppy-binding-group-{}.db", uuid::Uuid::new_v4()));
        let vault = uuid::Uuid::new_v4().to_string();
        let device = uuid::Uuid::new_v4().to_string();
        let material = create_vault_material(vault.clone(), "test passphrase".into()).unwrap();
        let client = open_native_client(NativeOpenConfig {
            database_path: path.to_string_lossy().into_owned(),
            vault_id: vault,
            device_id: device.clone(),
            database_key: vec![7; 32],
        })
        .unwrap();
        client
            .unlock(
                material.profile_json,
                material.header_json,
                "test passphrase".into(),
            )
            .unwrap();
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(&format!("PRAGMA key = \"x'{}'\";", "07".repeat(32)))
            .unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        let conversation = uuid::Uuid::new_v4().to_string();
        db.execute("INSERT INTO group_member_change_capabilities(device_id,supported,key_epoch,producer_sequence) VALUES(?1,1,1,1)", [&device]).unwrap();
        db.execute("INSERT INTO rcs_group_mapping(conversation_id,google_conversation_id,gateway_device_id,state,proved_member_revision,member_set_digest,proof_observed_at_ms,snapshot_token,created_at_ms,updated_at_ms) VALUES(?1,'google',?2,'live',1,'digest',0,'snapshot',0,0)", rusqlite::params![conversation, device]).unwrap();
        for address in ["+15551230001", "+15551230002"] {
            db.execute("INSERT INTO conversation_group_members(conversation_id,canonical_address) VALUES(?1,?2)", rusqlite::params![conversation, address]).unwrap();
        }
        for (outcome, reason, state, stored_reason) in [
            (NativeGroupMemberChangeOutcome::Done, None, "done", None),
            (
                NativeGroupMemberChangeOutcome::NotDone,
                Some(NativeGroupMemberChangeRefusal::AlreadyMember),
                "not_done",
                Some("already_member"),
            ),
            (
                NativeGroupMemberChangeOutcome::Unknown,
                None,
                "unknown",
                None,
            ),
        ] {
            let request = uuid::Uuid::new_v4().to_string();
            let requester = uuid::Uuid::new_v4().to_string();
            db.execute("INSERT INTO group_member_change_requests(request_id,conversation_id,target_gateway_id,action,member,expected_member_revision,requested_at_ms,requester_device_id,key_epoch,state,updated_at_ms,from_snapshot,epoch_verified) VALUES(?1,?2,?3,'add','+15551230003',1,?4,?5,1,'sending',?4,0,1)", rusqlite::params![request, conversation, device, now, requester]).unwrap();
            assert!(matches!(
                client
                    .begin_group_member_change_attempt(request.clone())
                    .unwrap(),
                NativeGroupMemberChangeAttemptDecision::Proceed { .. }
            ));
            let stale = client.begin_group_member_change_refresh().unwrap();
            client
                .record_group_member_change_outcome(request.clone(), outcome, reason)
                .unwrap();
            let actual: (String, Option<String>) = db
                .query_row(
                    "SELECT state,refusal FROM group_member_change_requests WHERE request_id=?1",
                    [&request],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert_eq!(actual, (state.to_owned(), stored_reason.map(str::to_owned)));
            if state != "not_done" {
                let fresh = client.begin_group_member_change_refresh().unwrap();
                assert_eq!(
                    client
                        .release_group_member_change_fences(stale, "snapshot".into())
                        .unwrap(),
                    0
                );
                assert_eq!(
                    client
                        .release_group_member_change_fences(fresh, "wrong".into())
                        .unwrap(),
                    0
                );
                assert_eq!(
                    client
                        .release_group_member_change_fences(fresh, "snapshot".into())
                        .unwrap(),
                    1
                );
            }
        }
        drop(db);
        client.dispose().unwrap();
        drop(client);
        let _ = std::fs::remove_file(path);
    }
}

fn native_reaction_refusal(reason: ReactionRefusal) -> NativeReactionRefusal {
    match reason {
        ReactionRefusal::Expired => NativeReactionRefusal::Expired,
        ReactionRefusal::MessageUnavailable => NativeReactionRefusal::MessageUnavailable,
        ReactionRefusal::NotRcs => NativeReactionRefusal::NotRcs,
        ReactionRefusal::LinkUnavailable => NativeReactionRefusal::LinkUnavailable,
        ReactionRefusal::Rejected => NativeReactionRefusal::Rejected,
        ReactionRefusal::Busy => NativeReactionRefusal::Busy,
        ReactionRefusal::InvalidEmoji => NativeReactionRefusal::InvalidEmoji,
    }
}

fn native_reaction_attempt_decision(
    value: ReactionAttemptDecision,
) -> NativeReactionAttemptDecision {
    match value {
        ReactionAttemptDecision::Permit {
            request_id,
            google_conversation_id,
            google_message_id,
            action,
            emoji,
        } => NativeReactionAttemptDecision {
            permitted: true,
            request_id: Some(request_id.to_string()),
            google_conversation_id: Some(google_conversation_id),
            google_message_id: Some(google_message_id),
            action: Some(match action {
                ReactionAction::Add => NativeReactionAction::Add,
                ReactionAction::Switch => NativeReactionAction::Switch,
                ReactionAction::Remove => NativeReactionAction::Remove,
                ReactionAction::Noop => NativeReactionAction::Noop,
            }),
            emoji: Some(emoji),
            reason: None,
        },
        ReactionAttemptDecision::Refused { reason } => NativeReactionAttemptDecision {
            permitted: false,
            request_id: None,
            google_conversation_id: None,
            google_message_id: None,
            action: None,
            emoji: None,
            reason: Some(native_reaction_refusal(reason)),
        },
    }
}

/// Stable host-facing names; these exact strings are part of the native contract.
fn quarantine_reason_name(reason: QuarantineReason) -> &'static str {
    match reason {
        QuarantineReason::MalformedEnvelope => "MalformedEnvelope",
        QuarantineReason::WrongVault => "WrongVault",
        QuarantineReason::EnvelopeConflict => "EnvelopeConflict",
        QuarantineReason::ProfileMismatch => "ProfileMismatch",
        QuarantineReason::AuthenticationFailed => "AuthenticationFailed",
        QuarantineReason::InvalidPayload => "InvalidPayload",
        QuarantineReason::PayloadConflict => "PayloadConflict",
    }
}

fn notification_target(value: NativeNotificationTarget) -> NotificationTarget {
    NotificationTarget {
        source_device_id: value.source_device_id,
        notification_key: value.notification_key,
        lifetime: value.lifetime,
    }
}

fn gateway_settings_view(settings: GatewaySettings) -> NativeGatewaySettings {
    NativeGatewaySettings {
        mirroring_enabled: settings.mirroring_enabled,
        mirroring_wifi_only: settings.mirroring_wifi_only,
        skip_silent: settings.skip_silent,
        sms_sync_enabled: settings.sms_sync_enabled,
        mms_sync_enabled: settings.mms_sync_enabled,
        media_wifi_only: settings.media_wifi_only,
        phone_read_enabled: settings.phone_read_enabled,
        notification_mark_read_enabled: settings.notification_mark_read_enabled,
    }
}
fn gateway_settings(settings: NativeGatewaySettings) -> GatewaySettings {
    GatewaySettings {
        mirroring_enabled: settings.mirroring_enabled,
        mirroring_wifi_only: settings.mirroring_wifi_only,
        skip_silent: settings.skip_silent,
        sms_sync_enabled: settings.sms_sync_enabled,
        mms_sync_enabled: settings.mms_sync_enabled,
        media_wifi_only: settings.media_wifi_only,
        phone_read_enabled: settings.phone_read_enabled,
        notification_mark_read_enabled: settings.notification_mark_read_enabled,
    }
}
fn gateway_platform(platform: NativeGatewayPlatform) -> GatewayPlatform {
    match platform {
        NativeGatewayPlatform::Android => GatewayPlatform::Android,
        NativeGatewayPlatform::Ios => GatewayPlatform::Ios,
    }
}
fn gateway_facts(facts: NativeGatewayHostFacts) -> GatewayHostFacts {
    GatewayHostFacts {
        wifi_connected: facts.wifi_connected,
        notification_listener_available: facts.notification_listener_available,
        sms_available: facts.sms_available,
        notification_is_silent: facts.notification_is_silent,
        phone_read_available: facts.phone_read_available,
        notification_mark_read_available: facts.notification_mark_read_available,
    }
}
fn provider_row_ref(row: NativeProviderRowRef) -> ProviderRowRef {
    ProviderRowRef {
        source_generation: row.source_generation,
        subscription_id: row.subscription_id,
        provider_message_id: row.provider_message_id,
        provider_thread_id: row.provider_thread_id,
        provider_date_ms: row.provider_date_ms,
        source_row_fingerprint: row.source_row_fingerprint,
    }
}
fn phone_read_transport(value: NativePhoneReadTransport) -> PhoneReadTransport {
    match value {
        NativePhoneReadTransport::SMS => PhoneReadTransport::Sms,
        NativePhoneReadTransport::MMS => PhoneReadTransport::Mms,
    }
}
fn phone_read_transport_view(value: PhoneReadTransport) -> NativePhoneReadTransport {
    match value {
        PhoneReadTransport::Sms => NativePhoneReadTransport::SMS,
        PhoneReadTransport::Mms => NativePhoneReadTransport::MMS,
    }
}
fn phone_read_candidate(
    value: NativePhoneReadCandidate,
) -> Result<PhoneReadCandidate, MobileBindingsError> {
    Ok(PhoneReadCandidate {
        message_id: MessageId::from_str(&value.message_id)
            .map_err(|_| MobileBindingsError::InvalidRequest)?,
        transport: phone_read_transport(value.transport),
        local_order: value.local_order,
        row: provider_row_ref(value.row),
        transaction_id: value.transaction_id,
    })
}
fn phone_read_candidate_view(value: PhoneReadCandidate) -> NativePhoneReadCandidate {
    NativePhoneReadCandidate {
        message_id: value.message_id.to_string(),
        transport: phone_read_transport_view(value.transport),
        local_order: value.local_order,
        row: provider_row_ref_view(value.row),
        transaction_id: value.transaction_id,
    }
}
fn provider_row_ref_view(row: ProviderRowRef) -> NativeProviderRowRef {
    NativeProviderRowRef {
        source_generation: row.source_generation,
        subscription_id: row.subscription_id,
        provider_message_id: row.provider_message_id,
        provider_thread_id: row.provider_thread_id,
        provider_date_ms: row.provider_date_ms,
        source_row_fingerprint: row.source_row_fingerprint,
    }
}
fn notification_target_view(value: NotificationTarget) -> NativeNotificationTarget {
    NativeNotificationTarget {
        source_device_id: value.source_device_id,
        notification_key: value.notification_key,
        lifetime: value.lifetime,
    }
}
fn notification_snapshot_view(
    value: peppy_client_core::NotificationSnapshot,
) -> NativeNotificationSnapshot {
    NativeNotificationSnapshot {
        notifications: value
            .notifications
            .into_iter()
            .map(|n| NativeMirroredNotification {
                target: notification_target_view(n.target),
                package_name: n.package_name,
                app_name: n.app_name,
                title: n.title,
                text: n.text,
                category: n.category,
                posted_at: n.posted_at,
                dismissible: n.dismissible,
                seen: n.seen,
                dismissal_pending: n.dismissal_pending,
            })
            .collect(),
        app_filters: value
            .app_filters
            .into_iter()
            .map(|f| NativeAppFilter {
                source_device_id: f.source_device_id,
                package_name: f.package_name,
                app_name: f.app_name,
                muted: f.muted,
            })
            .collect(),
    }
}

fn snapshot_progress_view(progress: peppy_client_core::SnapshotProgress) -> NativeSnapshotProgress {
    NativeSnapshotProgress {
        generation: progress.generation,
        high_water: progress.high_water.0.to_string(),
        expected_records: progress.expected_records,
        received_records: progress.received_records,
        last_cursor: progress.last_cursor.0.to_string(),
        server_compaction_generation: progress.server_compaction_generation.map(|v| v.to_string()),
        manifest: progress.manifest,
    }
}

fn payload_view(payload: peppy_client_core::MessagePayload) -> NativeMessage {
    NativeMessage {
        message_id: payload.record.message_id.to_string(),
        conversation_id: payload.record.conversation_id.to_string(),
        sender_address: payload.sender_address,
        recipients: payload.recipients,
        body: payload.body,
        subject: payload.subject,
        transport: transport_name(payload.transport).into(),
        attachment_ids: payload
            .record
            .attachments
            .into_iter()
            .map(|a| a.attachment_id.to_string())
            .collect(),
        incoming: matches!(payload.direction, peppy_client_core::Direction::Incoming),
        seen: false,
        send_state: None,
        send_refusal: None,
        sent_at_ms: payload.sent_at_ms.filter(|time| *time > 0),
        rcs_status: None,
        rcs_reported: false,
    }
}

fn transport_name(transport: Transport) -> &'static str {
    match transport {
        Transport::Sms => "sms",
        Transport::Mms => "mms",
        Transport::Rcs => "rcs",
    }
}

fn attachment_state(state: AttachmentState) -> NativeAttachmentState {
    match state {
        AttachmentState::PendingUpload => NativeAttachmentState::PendingUpload,
        AttachmentState::Uploaded => NativeAttachmentState::Uploaded,
        AttachmentState::PendingDownload => NativeAttachmentState::PendingDownload,
        AttachmentState::Available => NativeAttachmentState::Available,
    }
}

fn attachment_view(info: AttachmentInfo) -> NativeAttachmentInfo {
    NativeAttachmentInfo {
        attachment_id: info.attachment_id.to_string(),
        media_type: info.media_type,
        display_name: info.display_name,
        plaintext_bytes: info.plaintext_bytes,
        ciphertext_bytes: info.ciphertext_bytes,
        ciphertext_sha256: info.ciphertext_sha256,
        state: attachment_state(info.state),
    }
}

fn cipher_view(object: CipherObject) -> NativeCipherObject {
    NativeCipherObject {
        attachment_id: object.attachment_id.to_string(),
        ciphertext_bytes: object.ciphertext_bytes,
        ciphertext_sha256: object.ciphertext_sha256,
        remote_object_id: object.remote_object_id,
    }
}

fn attachment_use_kind(value: NativeAttachmentUseKind) -> AttachmentUseKind {
    match value {
        NativeAttachmentUseKind::MessageHistory => AttachmentUseKind::MessageHistory,
        NativeAttachmentUseKind::PendingSend => AttachmentUseKind::PendingSend,
        NativeAttachmentUseKind::ContactPhoto => AttachmentUseKind::ContactPhoto,
        NativeAttachmentUseKind::RestoreCritical => AttachmentUseKind::RestoreCritical,
    }
}

fn attachment_use_kind_view(value: AttachmentUseKind) -> NativeAttachmentUseKind {
    match value {
        AttachmentUseKind::MessageHistory => NativeAttachmentUseKind::MessageHistory,
        AttachmentUseKind::PendingSend => NativeAttachmentUseKind::PendingSend,
        AttachmentUseKind::ContactPhoto => NativeAttachmentUseKind::ContactPhoto,
        AttachmentUseKind::RestoreCritical => NativeAttachmentUseKind::RestoreCritical,
    }
}

fn retention_operation_view(
    value: peppy_client_core::PendingAttachmentUseOperation,
) -> NativePendingAttachmentRetentionOperation {
    NativePendingAttachmentRetentionOperation {
        operation: match value.operation {
            AttachmentUseOperationKind::Register => NativeAttachmentUseOperationKind::Register,
            AttachmentUseOperationKind::Release => NativeAttachmentUseOperationKind::Release,
        },
        use_id: value.use_id.to_string(),
        attachment_id: value.attachment_id.to_string(),
        device_id: value.device_id.to_string(),
        kind: attachment_use_kind_view(value.kind),
    }
}

fn retention_state_view(value: AttachmentRetentionState) -> NativeAttachmentRetentionState {
    NativeAttachmentRetentionState {
        remote: match value.remote {
            peppy_client_core::RemoteAttachmentState::Available => {
                NativeRemoteAttachmentState::Available
            }
            peppy_client_core::RemoteAttachmentState::RemovedByStoragePolicy => {
                NativeRemoteAttachmentState::RemovedByStoragePolicy
            }
        },
        local_available: value.local_available,
    }
}

fn gateway_mms_cleanup_view(value: GatewayMmsCleanup) -> NativeGatewayMmsCleanup {
    NativeGatewayMmsCleanup {
        marked: value.marked,
        unlinked: value.unlinked,
        pending_unlink: value.pending_unlink,
    }
}

fn send_result(result: NativeSendResult) -> SendResult {
    match result {
        NativeSendResult::Submitted => SendResult::Submitted,
        NativeSendResult::Sent => SendResult::Sent,
        NativeSendResult::Delivered => SendResult::Delivered,
        NativeSendResult::FailedBeforeSubmission => SendResult::FailedBeforeSubmission,
        NativeSendResult::FailedConfirmed => SendResult::FailedConfirmed,
    }
}

fn permit_view(decision: PermitDecision) -> NativePermit {
    match decision {
        PermitDecision::Permit(ReceivedCommand {
            command_id,
            subscription_id,
            message,
        }) => NativePermit {
            state: NativePermitState::Permit,
            command: Some(NativeCarrierCommand {
                command_id: command_id.to_string(),
                subscription_id,
                message: payload_view(message),
            }),
            existing_send_state: None,
        },
        PermitDecision::AlreadyAttempted(state) => NativePermit {
            state: NativePermitState::AlreadyAttempted,
            command: None,
            existing_send_state: Some(send_state_name(state).to_owned()),
        },
        PermitDecision::Blocked(block) => NativePermit {
            state: match block {
                PermitBlock::NotReceived => NativePermitState::NotReceived,
                PermitBlock::StaleEpoch => NativePermitState::StaleEpoch,
                PermitBlock::EpochNotActive => NativePermitState::EpochNotActive,
                PermitBlock::MediaUnavailable => NativePermitState::MediaUnavailable,
                PermitBlock::Historical => NativePermitState::Historical,
                PermitBlock::CancellationRequested => NativePermitState::CancellationRequested,
                PermitBlock::RuleHeld => NativePermitState::RuleHeld,
                PermitBlock::RestoreGuarded => NativePermitState::RestoreGuarded,
                PermitBlock::RouteUnavailable => NativePermitState::RouteUnavailable,
                PermitBlock::UnknownRoute => NativePermitState::UnknownRoute,
                PermitBlock::MappingUnproven => NativePermitState::MappingUnproven,
                PermitBlock::CarrierOnlyProofUnavailable => {
                    NativePermitState::CarrierOnlyProofUnavailable
                }
                PermitBlock::GroupRefused(reason) => rcs_native::group_refusal_state(reason),
                PermitBlock::GroupCreatePending => NativePermitState::GroupCreatePending,
            },
            command: None,
            existing_send_state: None,
        },
    }
}

fn send_cancellation_view(view: SendCancellationView) -> NativeSendCancellationView {
    NativeSendCancellationView {
        state: match view.state {
            SendCancellationState::None => NativeSendCancellationState::None,
            SendCancellationState::Requested => NativeSendCancellationState::Requested,
            SendCancellationState::Confirmed => NativeSendCancellationState::Confirmed,
            SendCancellationState::TooLate => NativeSendCancellationState::TooLate,
            SendCancellationState::Unknown => NativeSendCancellationState::Unknown,
        },
        can_request: view.can_request,
        requires_gateway_update: view.requires_gateway_update,
    }
}

/// Admits one operation against the native handle. The lifetime mutex is held
/// only long enough to clone the shared core `Client` handle; `operation` then
/// runs with that mutex released, so slow work (Argon2 unlock, media
/// verification) never blocks other admissions such as receiver capture. The
/// core store remains the sole serializer of database access.
fn with_client<T>(
    handle: &Mutex<Option<Client>>,
    operation: impl FnOnce(&Client) -> Result<T, CoreError>,
) -> Result<T, MobileBindingsError> {
    let client = {
        let guard = handle.lock().map_err(|_| MobileBindingsError::Database)?;
        guard.as_ref().ok_or(MobileBindingsError::Closed)?.clone()
    };
    operation(&client).map_err(Into::into)
}

impl NativeClient {
    pub(crate) fn activate_enrollment_identity(
        &self,
        activation: peppy_hosted_client::newenrollment::NativeIdentityActivation,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            activation.activate(client).map_err(|_| CoreError::Crypto)
        })
    }
}

#[uniffi::export]
pub fn gateway_decrypt_rcs_attachment_to_file(
    client: Arc<NativeClient>,
    attachment_id: String,
    destination_dir: String,
) -> Result<String, MobileBindingsError> {
    let attachment_id = parse_id(&attachment_id)?;
    let destination_dir = std::path::PathBuf::from(destination_dir);
    with_client(&client.client, |core| {
        core.decrypt_attachment_to_private_file(attachment_id, &destination_dir)
    })
    .map(|path| path.to_string_lossy().into_owned())
}

fn draft_view(
    draft: peppy_client_core::ComposeDraft,
) -> Result<NativeComposeDraft, MobileBindingsError> {
    Ok(NativeComposeDraft {
        draft_id: draft.draft_id.to_string(),
        conversation_id: draft.conversation_id.to_string(),
        text: draft.text,
        recipients: draft.recipients,
        attachment_ids: draft
            .attachment_ids
            .into_iter()
            .map(|id| id.to_string())
            .collect(),
        route_json: draft
            .route
            .map(|route| serde_json::to_string(&route))
            .transpose()
            .map_err(|_| MobileBindingsError::Database)?,
        revision: draft.revision,
    })
}

fn draft_update(
    update: NativeComposeDraftUpdate,
) -> Result<ComposeDraftUpdate, MobileBindingsError> {
    Ok(ComposeDraftUpdate {
        group_name: None,
        text: update.text,
        recipients: update.recipients,
        attachment_ids: update
            .attachment_ids
            .into_iter()
            .map(|id| parse_id(&id))
            .collect::<Result<_, _>>()?,
        route: update
            .route_json
            .map(|json| serde_json::from_str(&json))
            .transpose()
            .map_err(|_| MobileBindingsError::InvalidRequest)?,
    })
}

fn mms_input(input: NativeMmsAcquisitionInput) -> MmsAcquisitionInput {
    MmsAcquisitionInput {
        source: MmsSource {
            source_generation: input.source.source_generation,
            subscription_id: input.source.subscription_id,
            provider_message_id: input.source.provider_message_id,
            provider_thread_id: input.source.provider_thread_id,
        },
        direction: if input.incoming {
            peppy_client_core::Direction::Incoming
        } else {
            peppy_client_core::Direction::Outgoing
        },
        sender_address: input.sender_address,
        recipients: input.recipients,
        subject: input.subject,
        body: input.body,
        imported: input.imported,
        observed_at_ms: input.observed_at_ms,
        provider_read: input.provider_read,
        transaction_id: input.transaction_id,
    }
}
fn incoming_sms(sms: NativeIncomingSms) -> Result<IncomingSms, MobileBindingsError> {
    Ok(IncomingSms {
        conversation_id: sms.conversation_id.as_deref().map(parse_id).transpose()?,
        sender_address: sms.sender_address,
        body: sms.body,
        provider_message_id: sms.provider_message_id,
        imported: sms.imported,
    })
}
fn sms_input(input: NativeSmsProviderAcquisitionInput) -> SmsAcquisitionInput {
    SmsAcquisitionInput {
        source: SmsSource {
            source_generation: input.source.source_generation,
            subscription_id: input.source.subscription_id,
            provider_message_id: input.source.provider_message_id,
            provider_thread_id: input.source.provider_thread_id,
            broadcast_id: input.source.broadcast_id,
        },
        direction: if input.incoming {
            peppy_client_core::Direction::Incoming
        } else {
            peppy_client_core::Direction::Outgoing
        },
        sender_address: input.sender_address,
        recipients: input.recipients,
        body: input.body,
        imported: input.imported,
        sent_at_ms: input.sent_at_ms,
        date_sent_ms: input.date_sent_ms,
        creator: input.creator,
        provider_read: input.provider_read,
        source_row_fingerprint: input.source_row_fingerprint,
    }
}
fn sms_input_view(input: SmsAcquisitionInput) -> NativeSmsProviderAcquisitionInput {
    NativeSmsProviderAcquisitionInput {
        source: NativeSmsSource {
            source_generation: input.source.source_generation,
            subscription_id: input.source.subscription_id,
            provider_message_id: input.source.provider_message_id,
            provider_thread_id: input.source.provider_thread_id,
            broadcast_id: input.source.broadcast_id,
        },
        incoming: input.direction == peppy_client_core::Direction::Incoming,
        sender_address: input.sender_address,
        recipients: input.recipients,
        body: input.body,
        imported: input.imported,
        sent_at_ms: input.sent_at_ms,
        date_sent_ms: input.date_sent_ms,
        creator: input.creator,
        provider_read: input.provider_read,
        source_row_fingerprint: input.source_row_fingerprint,
    }
}
fn sms_state_view(state: SmsAcquisitionState) -> NativeSmsAcquisitionState {
    match state {
        SmsAcquisitionState::Pending => NativeSmsAcquisitionState::Pending,
        SmsAcquisitionState::Unavailable => NativeSmsAcquisitionState::Unavailable,
        SmsAcquisitionState::Complete => NativeSmsAcquisitionState::Complete,
        SmsAcquisitionState::Paused => NativeSmsAcquisitionState::Paused,
    }
}
fn sms_state(state: NativeSmsAcquisitionState) -> SmsAcquisitionState {
    match state {
        NativeSmsAcquisitionState::Pending => SmsAcquisitionState::Pending,
        NativeSmsAcquisitionState::Unavailable => SmsAcquisitionState::Unavailable,
        NativeSmsAcquisitionState::Complete => SmsAcquisitionState::Complete,
        NativeSmsAcquisitionState::Paused => SmsAcquisitionState::Paused,
    }
}
fn sms_acquisition_view(item: peppy_client_core::SmsAcquisition) -> NativeSmsAcquisition {
    NativeSmsAcquisition {
        acquisition_id: item.acquisition_id,
        conversation_id: item.conversation_id.to_string(),
        input: sms_input_view(item.input),
        state: sms_state_view(item.state),
        reason: item.reason,
    }
}
fn sms_scan_plan_view(plan: SmsScanPlan) -> NativeSmsScanPlan {
    NativeSmsScanPlan {
        source_generation: plan.source_generation,
        subscription_id: plan.subscription_id,
        imported: plan.imported,
        checkpoint: plan.checkpoint,
        descending: plan.descending,
        history_floor: plan.history_floor,
        history_upper_bound: plan.history_upper_bound,
        history_complete: plan.history_complete,
        paused: plan.paused,
        pending_recheck_cursor: plan.pending_recheck_cursor,
        live_gap: plan.live_gap.map(|gap| NativeSmsLiveGapPlan {
            source_generation: gap.source_generation,
            subscription_id: gap.subscription_id,
            upper_bound: gap.upper_bound,
            floor: gap.floor,
            cursor: gap.cursor,
            token: gap.token,
        }),
        budget: plan.budget,
    }
}
fn sms_reconciliation_plan_view(plan: SmsReconciliationPlan) -> NativeSmsReconciliationPlan {
    NativeSmsReconciliationPlan {
        source_generation: plan.source_generation,
        subscription_id: plan.subscription_id,
        cursor: plan.cursor,
        upper_bound: plan.upper_bound,
        floor: plan.floor,
        history_upper_bound: plan.history_upper_bound,
    }
}
fn sms_history_status_view(status: SmsHistoryStatus) -> NativeSmsHistoryStatus {
    NativeSmsHistoryStatus {
        baseline_initialized: status.baseline_initialized,
        scanning: status.scanning,
        history_complete: status.history_complete,
        paused: status.paused,
        provider_error: status.provider_error,
        pending_count: status.pending_count,
        ambiguous_count: status.ambiguous_count,
    }
}
fn mms_input_view(input: MmsAcquisitionInput) -> NativeMmsAcquisitionInput {
    NativeMmsAcquisitionInput {
        source: NativeMmsSource {
            source_generation: input.source.source_generation,
            subscription_id: input.source.subscription_id,
            provider_message_id: input.source.provider_message_id,
            provider_thread_id: input.source.provider_thread_id,
        },
        incoming: input.direction == peppy_client_core::Direction::Incoming,
        sender_address: input.sender_address,
        recipients: input.recipients,
        subject: input.subject,
        body: input.body,
        imported: input.imported,
        observed_at_ms: input.observed_at_ms,
        provider_read: input.provider_read,
        transaction_id: input.transaction_id,
    }
}
fn mms_state(state: NativeMmsAcquisitionState) -> MmsAcquisitionState {
    match state {
        NativeMmsAcquisitionState::Pending => MmsAcquisitionState::Pending,
        NativeMmsAcquisitionState::Blocked => MmsAcquisitionState::Blocked,
        NativeMmsAcquisitionState::Unavailable => MmsAcquisitionState::Unavailable,
        NativeMmsAcquisitionState::Complete => MmsAcquisitionState::Complete,
    }
}
fn mms_state_view(state: MmsAcquisitionState) -> NativeMmsAcquisitionState {
    match state {
        MmsAcquisitionState::Pending => NativeMmsAcquisitionState::Pending,
        MmsAcquisitionState::Blocked => NativeMmsAcquisitionState::Blocked,
        MmsAcquisitionState::Unavailable => NativeMmsAcquisitionState::Unavailable,
        MmsAcquisitionState::Complete => NativeMmsAcquisitionState::Complete,
    }
}
fn mms_backfill_pause_view(value: MmsBackfillPause) -> NativeMmsBackfillPause {
    match value {
        MmsBackfillPause::AbsoluteRecoveryCapacity => {
            NativeMmsBackfillPause::AbsoluteRecoveryCapacity
        }
        MmsBackfillPause::RecoveryCapacity => NativeMmsBackfillPause::RecoveryCapacity,
        MmsBackfillPause::LocalCapacity => NativeMmsBackfillPause::LocalCapacity,
        MmsBackfillPause::RemoteStorage => NativeMmsBackfillPause::RemoteStorage,
    }
}
fn mms_backfill_phase(value: NativeMmsBackfillPhase) -> MmsBackfillPhase {
    match value {
        NativeMmsBackfillPhase::Live => MmsBackfillPhase::Live,
        NativeMmsBackfillPhase::LiveGap => MmsBackfillPhase::LiveGap,
        NativeMmsBackfillPhase::ProviderRescan => MmsBackfillPhase::ProviderRescan,
        NativeMmsBackfillPhase::History => MmsBackfillPhase::History,
        NativeMmsBackfillPhase::Recheck => MmsBackfillPhase::Recheck,
    }
}
fn mms_backfill_phase_view(value: MmsBackfillPhase) -> NativeMmsBackfillPhase {
    match value {
        MmsBackfillPhase::Live => NativeMmsBackfillPhase::Live,
        MmsBackfillPhase::LiveGap => NativeMmsBackfillPhase::LiveGap,
        MmsBackfillPhase::ProviderRescan => NativeMmsBackfillPhase::ProviderRescan,
        MmsBackfillPhase::History => NativeMmsBackfillPhase::History,
        MmsBackfillPhase::Recheck => NativeMmsBackfillPhase::Recheck,
    }
}
fn mms_backfill_direction_view(value: peppy_client_core::Direction) -> NativeMmsBackfillDirection {
    match value {
        peppy_client_core::Direction::Incoming => NativeMmsBackfillDirection::Incoming,
        peppy_client_core::Direction::Outgoing => NativeMmsBackfillDirection::Outgoing,
    }
}
fn mms_backfill_recheck_conditions(
    value: NativeMmsBackfillRecheckConditions,
) -> MmsBackfillRecheckConditions {
    MmsBackfillRecheckConditions {
        charging: value.charging,
        capacity_changed: value.capacity_changed,
        explicit_refresh: value.explicit_refresh,
        provider_changed: value.provider_changed,
    }
}
fn mms_backfill_recheck_outcome(
    value: NativeMmsBackfillRecheckOutcome,
) -> MmsBackfillRecheckOutcome {
    match value {
        NativeMmsBackfillRecheckOutcome::Verified => MmsBackfillRecheckOutcome::Verified,
        NativeMmsBackfillRecheckOutcome::Progress => MmsBackfillRecheckOutcome::Progress,
        NativeMmsBackfillRecheckOutcome::UnchangedUnavailable => {
            MmsBackfillRecheckOutcome::UnchangedUnavailable
        }
        NativeMmsBackfillRecheckOutcome::UnchangedPartUnavailable => {
            MmsBackfillRecheckOutcome::UnchangedPartUnavailable
        }
        NativeMmsBackfillRecheckOutcome::TransientFailure => {
            MmsBackfillRecheckOutcome::TransientFailure
        }
        NativeMmsBackfillRecheckOutcome::ProviderChanged => {
            MmsBackfillRecheckOutcome::ProviderChanged
        }
        NativeMmsBackfillRecheckOutcome::AwaitingProvider => {
            MmsBackfillRecheckOutcome::AwaitingProvider
        }
    }
}
fn mms_backfill_status_view(
    value: peppy_client_core::MmsBackfillStatus,
) -> NativeMmsBackfillStatus {
    NativeMmsBackfillStatus {
        baseline_initialized: value.baseline_initialized,
        history_upper_bound: value.history_upper_bound,
        history_complete: value.history_complete,
        pause: value.pause.map(mms_backfill_pause_view),
        pending_count: value.pending_count,
        quarantined_count: value.quarantined_count,
        recheck_cursor: value.recheck_cursor,
    }
}
fn mms_backfill_scan_plan_view(value: MmsBackfillScanPlan) -> NativeMmsBackfillScanPlan {
    NativeMmsBackfillScanPlan {
        phase: mms_backfill_phase_view(value.phase),
        source_generation: value.source_generation,
        subscription_id: value.subscription_id,
        cursor: value.cursor,
        provider_rescan_token: value.provider_rescan_token,
        live_gap_token: value.live_gap_token,
        descending: value.descending,
        history_floor: value.history_floor,
        history_upper_bound: value.history_upper_bound,
        history_complete: value.history_complete,
        paused: value.paused,
        pause: value.pause.map(mms_backfill_pause_view),
        budget: value.budget as u64,
    }
}
fn mms_preview_state(value: NativeMmsPreviewState) -> MmsPreviewState {
    match value {
        NativeMmsPreviewState::Pending => MmsPreviewState::Pending,
        NativeMmsPreviewState::Deferred => MmsPreviewState::Deferred,
        NativeMmsPreviewState::PermanentlyUnavailable => MmsPreviewState::PermanentlyUnavailable,
        NativeMmsPreviewState::Ready => MmsPreviewState::Ready,
    }
}
fn mms_preview_state_view(value: MmsPreviewState) -> NativeMmsPreviewState {
    match value {
        MmsPreviewState::Pending => NativeMmsPreviewState::Pending,
        MmsPreviewState::Deferred => NativeMmsPreviewState::Deferred,
        MmsPreviewState::PermanentlyUnavailable => NativeMmsPreviewState::PermanentlyUnavailable,
        MmsPreviewState::Ready => NativeMmsPreviewState::Ready,
    }
}
fn mms_quarantine_view(
    value: MmsProviderIdentityQuarantine,
) -> NativeMmsProviderIdentityQuarantine {
    NativeMmsProviderIdentityQuarantine {
        source: NativeMmsSource {
            source_generation: value.source.source_generation,
            subscription_id: value.source.subscription_id,
            provider_message_id: value.source.provider_message_id,
            provider_thread_id: value.source.provider_thread_id,
        },
        incoming: value.direction == peppy_client_core::Direction::Incoming,
        reason: value.reason,
    }
}
fn mms_begin_outcome_view(value: MmsBeginOutcome) -> NativeMmsBeginOutcome {
    match value {
        MmsBeginOutcome::Acquired(acquisition) => NativeMmsBeginOutcome::Acquired {
            acquisition: Box::new(mms_acquisition_view(acquisition)),
        },
        MmsBeginOutcome::Quarantined(quarantine) => NativeMmsBeginOutcome::Quarantined {
            quarantine: mms_quarantine_view(quarantine),
        },
    }
}
fn mms_backfill_recheck_request_view(
    value: MmsBackfillRecheckRequest,
) -> NativeMmsBackfillRecheckRequest {
    NativeMmsBackfillRecheckRequest {
        acquisition_id: value.acquisition_id,
        provider_message_id: value.provider_message_id,
        direction: mms_backfill_direction_view(value.direction),
        state: mms_state_view(value.state),
    }
}
fn mms_backfill_recheck_view(value: MmsBackfillRecheck) -> NativeMmsBackfillRecheck {
    NativeMmsBackfillRecheck {
        requests: value
            .requests
            .into_iter()
            .map(mms_backfill_recheck_request_view)
            .collect(),
        cursor: value.cursor,
        budget: value.budget as u64,
        continuation_due: value.continuation_due,
    }
}
fn mms_acquisition_view(item: peppy_client_core::MmsAcquisition) -> NativeMmsAcquisition {
    NativeMmsAcquisition {
        acquisition_id: item.acquisition_id,
        conversation_id: item.conversation_id.to_string(),
        input: mms_input_view(item.input),
        state: mms_state_view(item.state),
        reason: item.reason,
        attachment_ids: item
            .attachment_ids
            .into_iter()
            .map(|id| id.to_string())
            .collect(),
    }
}

#[uniffi::export]
pub fn open_native_client(
    config: NativeOpenConfig,
) -> Result<Arc<NativeClient>, MobileBindingsError> {
    let database_key = Zeroizing::new(config.database_key);
    let vault_id = VaultId(
        uuid::Uuid::parse_str(&config.vault_id).map_err(|_| MobileBindingsError::InvalidRequest)?,
    );
    let device_id = DeviceId(
        uuid::Uuid::parse_str(&config.device_id)
            .map_err(|_| MobileBindingsError::InvalidRequest)?,
    );
    let key = DatabaseKey::new(&database_key)?;
    drop(database_key);
    let client = Client::open(
        ClientConfig {
            database_path: config.database_path.into(),
            vault_id,
            device_id,
        },
        key,
    )?;
    Ok(Arc::new(NativeClient {
        client: Mutex::new(Some(client)),
    }))
}

/// Creates a new vault key profile and encrypted check header from a passphrase.
/// Hosts use this material to initialize a vault before opening a native client.
#[uniffi::export]
pub fn create_vault_material(
    vault_id: String,
    passphrase: String,
) -> Result<NativeVaultMaterial, MobileBindingsError> {
    let vault =
        uuid::Uuid::parse_str(&vault_id).map_err(|_| MobileBindingsError::InvalidRequest)?;
    let profile = KeyProfile::new(vault, 1).map_err(|_| MobileBindingsError::Crypto)?;
    let root = peppy_crypto::derive_root_key(&passphrase, &profile)
        .map_err(|_| MobileBindingsError::Crypto)?;
    let header = peppy_crypto::create_vault_check_header(&root, profile.clone())
        .map_err(|_| MobileBindingsError::Crypto)?;
    Ok(NativeVaultMaterial {
        profile_json: serde_json::to_string(&profile).map_err(|_| MobileBindingsError::Database)?,
        header_json: serde_json::to_string(&header).map_err(|_| MobileBindingsError::Database)?,
    })
}

#[uniffi::export]
impl NativeClient {
    /// Closes this handle to new operations: every later call returns `Closed`.
    /// Operations admitted before `dispose` keep their own core handle and run
    /// to completion; the underlying store closes once the last one finishes.
    pub fn dispose(&self) -> Result<(), MobileBindingsError> {
        let mut guard = self
            .client
            .lock()
            .map_err(|_| MobileBindingsError::Database)?;
        if guard.take().is_none() {
            return Err(MobileBindingsError::Closed);
        }
        Ok(())
    }

    pub fn configure_attachment_retention_protocol(
        &self,
        enabled: bool,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            client.configure_attachment_retention_protocol(enabled)
        })
    }

    pub fn attachment_retention_protocol_enabled(&self) -> Result<bool, MobileBindingsError> {
        with_client(&self.client, Client::attachment_retention_protocol_enabled)
    }

    pub fn attachment_upload_retention(
        &self,
        attachment_id: String,
    ) -> Result<NativeAttachmentUploadRetention, MobileBindingsError> {
        let attachment_id = parse_id(&attachment_id)?;
        with_client(&self.client, |client| {
            client.attachment_upload_retention(attachment_id)
        })
        .map(|value| NativeAttachmentUploadRetention {
            retention_class: match value.retention_class {
                AttachmentRetentionClass::Protected => NativeAttachmentRetentionClass::Protected,
                AttachmentRetentionClass::MessageMedia => {
                    NativeAttachmentRetentionClass::MessageMedia
                }
            },
            reference_tracking: value.reference_tracking,
        })
    }

    /// Persists a protected use before the host publishes dependent attachment work.
    pub fn begin_attachment_retention_use(
        &self,
        attachment_id: String,
        kind: NativeAttachmentUseKind,
    ) -> Result<NativePendingAttachmentRetentionOperation, MobileBindingsError> {
        let attachment_id = parse_id(&attachment_id)?;
        with_client(&self.client, |client| {
            client.begin_attachment_retention_use(attachment_id, attachment_use_kind(kind))
        })
        .map(retention_operation_view)
    }

    /// Durably prepares bounded register/release work. Hosts checkpoint before HTTP and must
    /// discard responses from an older open/restore generation before applying them.
    pub fn prepare_attachment_retention_operations(
        &self,
        limit: u64,
    ) -> Result<Vec<NativePendingAttachmentRetentionOperation>, MobileBindingsError> {
        let limit = usize::try_from(limit).map_err(|_| MobileBindingsError::InvalidRequest)?;
        with_client(&self.client, |client| {
            client.prepare_attachment_retention_operations(limit)
        })
        .map(|items| items.into_iter().map(retention_operation_view).collect())
    }

    pub fn attachment_retention_preparation_pending(&self) -> Result<bool, MobileBindingsError> {
        with_client(
            &self.client,
            Client::attachment_retention_preparation_pending,
        )
    }

    pub fn pending_attachment_retention_operations(
        &self,
    ) -> Result<Vec<NativePendingAttachmentRetentionOperation>, MobileBindingsError> {
        with_client(
            &self.client,
            Client::pending_attachment_retention_operations,
        )
        .map(|items| items.into_iter().map(retention_operation_view).collect())
    }

    pub fn request_attachment_retention_release(
        &self,
        use_id: String,
    ) -> Result<NativePendingAttachmentRetentionOperation, MobileBindingsError> {
        let use_id =
            uuid::Uuid::parse_str(&use_id).map_err(|_| MobileBindingsError::InvalidRequest)?;
        with_client(&self.client, |client| {
            client.request_attachment_retention_release(use_id)
        })
        .map(retention_operation_view)
    }

    /// Stores a canonical transport response only when all immutable identity fields match.
    pub fn apply_attachment_retention_response(
        &self,
        response: NativeAttachmentUseResponse,
    ) -> Result<(), MobileBindingsError> {
        let response = AttachmentUseResponse {
            use_id: uuid::Uuid::parse_str(&response.use_id)
                .map_err(|_| MobileBindingsError::InvalidRequest)?,
            attachment_id: parse_id(&response.attachment_id)?,
            device_id: DeviceId(
                uuid::Uuid::parse_str(&response.device_id)
                    .map_err(|_| MobileBindingsError::InvalidRequest)?,
            ),
            kind: attachment_use_kind(response.kind),
            state: match response.state {
                NativeAttachmentUseState::Registered => AttachmentUseState::Registered,
                NativeAttachmentUseState::Released => AttachmentUseState::Released,
            },
        };
        with_client(&self.client, |client| {
            client.apply_attachment_retention_response(&response)
        })
    }

    pub fn report_attachment_removed_by_storage_policy(
        &self,
        attachment_id: String,
    ) -> Result<(), MobileBindingsError> {
        let attachment_id = parse_id(&attachment_id)?;
        with_client(&self.client, |client| {
            client.report_attachment_removed_by_storage_policy(attachment_id)
        })
    }

    pub fn attachment_retention_state(
        &self,
        attachment_id: String,
    ) -> Result<NativeAttachmentRetentionState, MobileBindingsError> {
        let attachment_id = parse_id(&attachment_id)?;
        with_client(&self.client, |client| {
            client.attachment_retention_state(attachment_id)
        })
        .map(retention_state_view)
    }

    pub fn mark_attachment_retention_reconciled(&self) -> Result<(), MobileBindingsError> {
        with_client(&self.client, Client::mark_attachment_retention_reconciled)
    }

    pub fn invalidate_attachment_retention_reconciliation(
        &self,
    ) -> Result<(), MobileBindingsError> {
        with_client(
            &self.client,
            Client::invalidate_attachment_retention_reconciliation,
        )
    }

    pub fn attachment_retention_ready(&self) -> Result<bool, MobileBindingsError> {
        with_client(&self.client, Client::attachment_retention_ready)
    }

    pub fn unlock(
        &self,
        profile_json: String,
        header_json: String,
        passphrase: String,
    ) -> Result<(), MobileBindingsError> {
        let profile: KeyProfile =
            serde_json::from_str(&profile_json).map_err(|_| MobileBindingsError::InvalidProfile)?;
        let header: VaultCheckHeader =
            serde_json::from_str(&header_json).map_err(|_| MobileBindingsError::InvalidProfile)?;
        with_client(&self.client, |client| {
            client.unlock(&profile, &header, &passphrase)
        })
    }

    /// Enables memory-only live typing from host-attested roster and executor facts.
    ///
    /// Call this off the UI thread. Hosts must serialize later outcome publication by generation,
    /// session token/revision, per-conversation sequence, then deadline before any display or
    /// Google effect.
    pub fn enable_live_typing(
        &self,
        context: typing::NativeLiveEnableContext,
        clock: typing::NativeLiveClock,
    ) -> Result<u64, typing::NativeLiveTypingError> {
        let context = typing::enable_context(context)?;
        let clock = typing::clock(clock)?;
        typing::with_live_client(&self.client, |client| {
            client
                .enable_live_typing(context, clock)
                .map_err(typing::live_error)
        })
        .map(|generation| generation.0)
    }

    /// Retires the current memory-only live typing incarnation. Call this off the UI thread.
    pub fn disable_live_typing(&self) -> Result<(), typing::NativeLiveTypingError> {
        typing::with_live_client(&self.client, |client| {
            client
                .disable_live_typing()
                .map_err(|_| typing::NativeLiveTypingError::InvalidContext)
        })
    }

    /// Separately controls whether this enabled incarnation seals outbound typing frames.
    /// Call this off the UI thread.
    pub fn set_typing_sharing(&self, enabled: bool) -> Result<(), typing::NativeLiveTypingError> {
        typing::with_live_client(&self.client, |client| {
            client
                .set_typing_sharing(enabled)
                .map_err(typing::live_error)
        })
    }

    /// Seals a canonical protocol frame for the private live transport. Call this off the UI
    /// thread.
    pub fn seal_typing_signal_v2(
        &self,
        conversation_id: String,
        gateway_device_id: String,
        origin: typing::NativeTypingOrigin,
        participant: Option<String>,
        state: typing::NativeTypingState,
        clock: typing::NativeLiveClock,
    ) -> Result<Option<typing::NativeLiveOutbound>, typing::NativeLiveTypingError> {
        let conversation_id = typing::parse_conversation_id(&conversation_id)?;
        let gateway_device_id = typing::parse_device_id(&gateway_device_id)?;
        let clock = typing::clock(clock)?;
        typing::with_live_client(&self.client, |client| {
            client
                .seal_typing_signal_v2(
                    conversation_id,
                    gateway_device_id,
                    typing::origin(origin),
                    participant,
                    typing::state(state),
                    clock,
                )
                .map_err(typing::live_error)
        })
        .and_then(typing::outbound_view)
    }

    /// Opens a canonical private live transport frame and returns only sanitized host metadata.
    ///
    /// Call this off the UI thread. Before any display or Google effect, hosts must serialize
    /// outcome publication by generation, session token/revision, per-conversation sequence,
    /// then deadline.
    pub fn open_typing_signal_v2(
        &self,
        frame_json: String,
        clock: typing::NativeLiveClock,
    ) -> Result<typing::NativeLiveOutcome, typing::NativeLiveTypingError> {
        let clock = typing::clock(clock)?;
        typing::with_live_client(&self.client, |client| {
            client
                .open_typing_signal_v2_json(&frame_json, clock)
                .map_err(typing::live_error)
        })
        .and_then(typing::outcome_view)
    }

    /// Returns every live typing drop and refusal counter, zeros included, in code order.
    ///
    /// Counters are content-free and cumulative for the life of this client. Call this off the UI
    /// thread.
    pub fn live_typing_counters(
        &self,
    ) -> Result<Vec<typing::NativeLiveTypingCount>, typing::NativeLiveTypingError> {
        typing::with_live_client(&self.client, |client| {
            client
                .live_typing_counters()
                .map_err(|_| typing::NativeLiveTypingError::InvalidContext)
        })
        .map(typing::counter_view)
    }

    pub fn gateway_settings(&self) -> Result<NativeGatewaySettings, MobileBindingsError> {
        with_client(&self.client, Client::gateway_settings).map(gateway_settings_view)
    }

    pub fn set_gateway_settings(
        &self,
        settings: NativeGatewaySettings,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            client.set_gateway_settings(gateway_settings(settings))
        })
    }

    /// Returns the host-neutral support matrix. iOS carrier and notification-listener
    /// claims remain unavailable even when a host reports a SIM or permission.
    pub fn gateway_capabilities(
        &self,
        platform: NativeGatewayPlatform,
        facts: NativeGatewayHostFacts,
    ) -> Result<NativeGatewayCapabilities, MobileBindingsError> {
        let capabilities =
            Client::gateway_capabilities(gateway_platform(platform), gateway_facts(facts));
        Ok(NativeGatewayCapabilities {
            notification_mirroring_supported: capabilities.notification_mirroring_supported,
            sms_sync_supported: capabilities.sms_sync_supported,
            mms_sync_supported: capabilities.mms_sync_supported,
            rcs_supported: capabilities.rcs_supported,
            phone_read_supported: capabilities.phone_read_supported,
            notification_mark_read_supported: capabilities.notification_mark_read_supported,
        })
    }

    /// Evaluates durable settings against transient native facts without storing them.
    pub fn gateway_policy_decision(
        &self,
        platform: NativeGatewayPlatform,
        facts: NativeGatewayHostFacts,
    ) -> Result<NativeGatewayPolicyDecision, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.gateway_policy_decision(gateway_platform(platform), gateway_facts(facts))
        })
        .map(|decision| NativeGatewayPolicyDecision {
            capture_notification: decision.capture_notification,
            capture_sms: decision.capture_sms,
            capture_mms: decision.capture_mms,
            transfer_media: decision.transfer_media,
            rcs_supported: decision.rcs_supported,
            apply_phone_read: decision.apply_phone_read,
            ingest_phone_read: decision.ingest_phone_read,
            apply_notification_mark_read: decision.apply_notification_mark_read,
        })
    }

    /// Publishes this phone's notification dismissal availability when it changed or a computer
    /// has new dismissals to hear about. Android only; returns whether a status event was queued.
    pub fn publish_notification_dismissal_status(
        &self,
        platform: NativeGatewayPlatform,
        facts: NativeGatewayHostFacts,
        now_ms: i64,
    ) -> Result<bool, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.publish_notification_dismissal_status(
                gateway_platform(platform),
                gateway_facts(facts),
                now_ms,
            )
        })
    }

    /// Returns whether this gateway's current RCS link satisfies the core's
    /// capability gate. This is a display capability, not a permit or transport
    /// authority.
    pub fn rcs_gateway_supported(
        &self,
        gateway_device_id: String,
        now_ms: i64,
    ) -> Result<bool, MobileBindingsError> {
        let gateway_device_id = parse_id(&gateway_device_id)?;
        with_client(&self.client, |client| {
            client.rcs_gateway_supported(gateway_device_id, now_ms)
        })
    }

    /// Returns sanitized link state for native display. `current` means fresh
    /// evidence only; it does not authorize a transport effect.
    pub fn rcs_link_status(
        &self,
        gateway_device_id: String,
        now_ms: i64,
    ) -> Result<Option<NativeRcsLinkStatus>, MobileBindingsError> {
        let gateway_device_id = parse_id(&gateway_device_id)?;
        with_client(&self.client, |client| {
            client.rcs_link_status(gateway_device_id, now_ms)
        })
        .map(|status| status.map(rcs_status::link_status_view))
    }

    /// Records the local Google Messages lifecycle and publishes its content-free status.
    pub fn record_rcs_link_lifecycle(
        &self,
        state: rcs_status::NativeRcsLinkState,
        availability: bool,
        health: bool,
        phone_responsive: bool,
        observed_at_ms: i64,
        now_ms: i64,
    ) -> Result<(), MobileBindingsError> {
        let state = match state {
            rcs_status::NativeRcsLinkState::Linked => peppy_client_core::RcsCapabilityState::Linked,
            rcs_status::NativeRcsLinkState::Unlinked => {
                peppy_client_core::RcsCapabilityState::Unlinked
            }
            rcs_status::NativeRcsLinkState::NeedsRelink => {
                peppy_client_core::RcsCapabilityState::NeedsRelink
            }
            rcs_status::NativeRcsLinkState::SignedOut => {
                peppy_client_core::RcsCapabilityState::SignedOut
            }
            rcs_status::NativeRcsLinkState::Unavailable => {
                peppy_client_core::RcsCapabilityState::Unavailable
            }
        };
        with_client(&self.client, |client| {
            client.record_rcs_link_lifecycle(
                state,
                availability,
                health,
                phone_responsive,
                observed_at_ms,
                now_ms,
            )
        })
    }

    /// Returns sanitized per-conversation capability state. Core maps stale,
    /// future, unavailable, and unlinked evidence to `Unknown`; this method is
    /// never a permit or send authority.
    pub fn rcs_eligibility_projection(
        &self,
        conversation_id: String,
        gateway_device_id: String,
        now_ms: i64,
    ) -> Result<Option<NativeRcsEligibilityProjection>, MobileBindingsError> {
        let conversation_id = parse_id(&conversation_id)?;
        let gateway_device_id = parse_id(&gateway_device_id)?;
        with_client(&self.client, |client| {
            client.rcs_eligibility_projection(conversation_id, gateway_device_id, now_ms)
        })
        .map(|projection| projection.map(rcs_status::eligibility_view))
    }

    /// Android-only local admission: provider UUIDs stay local while core maps
    /// them to the protocol's decimal control generation.
    pub fn publish_message_history_capture_source(
        &self,
        facts: NativeMessageHistorySourceFacts,
    ) -> Result<String, MobileBindingsError> {
        let input = serde_json::json!({
            "providerGeneration": facts.provider_generation,
            "sms": facts.sms,
            "mms": facts.mms,
            "permission": facts.permission,
            "policy": facts.policy,
            "forceRepublish": facts.force_republish,
        });
        with_client(&self.client, |client| {
            client.publish_message_history_capture_source(&input.to_string())
        })
    }

    pub fn pending_message_history_capture_requests(
        &self,
        provider_generation: String,
    ) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.pending_message_history_capture_requests(&provider_generation)
        })
    }

    pub fn begin_message_history_capture(
        &self,
        provider_generation: String,
        transport: String,
    ) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.begin_message_history_capture(&provider_generation, &transport)
        })
    }

    pub fn finish_message_history_capture(
        &self,
        input: String,
    ) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.finish_message_history_capture(&input)
        })
    }

    pub fn drain_message_history_capture_results(
        &self,
        provider_generation: String,
    ) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.drain_message_history_capture_results(&provider_generation)
        })
    }

    /// Explicit manual epoch cutover. Native hosts call this only after a
    /// successful passphrase/header `unlock` of the newer profile; never after
    /// credential import or native-key-cache restoration. Repeating the active
    /// epoch is an idempotent no-op. Higher epochs remain subject to C's
    /// verified-and-unlocked requirement.
    pub fn activate_verified_epoch(&self, epoch: u32) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            if client.key_status()?.active_epoch == Some(epoch) {
                client.confirm_active_epoch(epoch)
            } else {
                client.activate_epoch(epoch)
            }
        })
    }

    /// Records the shared profile's epoch floor and fingerprint from a v2 credential. Native hosts
    /// call this on credential import before the first unlock. The floor only moves up, and at the
    /// same floor the fingerprint must not change.
    pub fn set_epoch_anchor(
        &self,
        floor: u32,
        fingerprint: String,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            client.set_epoch_anchor(floor, &fingerprint)
        })
    }

    pub fn capture_incoming(
        &self,
        sms: NativeIncomingSms,
    ) -> Result<NativeCaptured, MobileBindingsError> {
        let sms = incoming_sms(sms)?;
        with_client(&self.client, |client| client.capture_incoming(sms)).map(
            |Captured {
                 message_id,
                 conversation_id,
                 duplicate,
             }| NativeCaptured {
                message_id: message_id.to_string(),
                conversation_id: conversation_id.to_string(),
                duplicate,
            },
        )
    }

    /// Timestamp-aware `SMS_RECEIVED` capture. `sms.provider_message_id` carries the broadcast
    /// identity; `smsc_at_ms` is the carrier timestamp (provider `date_sent`) kept as
    /// reconciliation evidence, and `received_at_ms` is the local receipt time users see. A
    /// provider row captured first for the same message is reused, never duplicated.
    pub fn capture_incoming_timed(
        &self,
        sms: NativeIncomingSms,
        smsc_at_ms: Option<i64>,
        received_at_ms: Option<i64>,
    ) -> Result<NativeCaptured, MobileBindingsError> {
        let sms = incoming_sms(sms)?;
        with_client(&self.client, |client| {
            client.capture_incoming_broadcast(sms, smsc_at_ms, received_at_ms)
        })
        .map(|captured| NativeCaptured {
            message_id: captured.message_id.to_string(),
            conversation_id: captured.conversation_id.to_string(),
            duplicate: captured.duplicate,
        })
    }
    pub fn begin_sms_provider_acquisition(
        &self,
        input: NativeSmsProviderAcquisitionInput,
    ) -> Result<NativeSmsAcquisition, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.begin_sms_acquisition(sms_input(input))
        })
        .map(sms_acquisition_view)
    }
    pub fn complete_sms_acquisition(
        &self,
        id: String,
    ) -> Result<NativeCaptured, MobileBindingsError> {
        with_client(&self.client, |client| client.complete_sms_acquisition(&id)).map(|captured| {
            NativeCaptured {
                message_id: captured.message_id.to_string(),
                conversation_id: captured.conversation_id.to_string(),
                duplicate: captured.duplicate,
            }
        })
    }
    pub fn sms_acquisitions_after(
        &self,
        after_id: Option<String>,
        limit: u64,
    ) -> Result<Vec<NativeSmsAcquisition>, MobileBindingsError> {
        let limit = usize::try_from(limit).map_err(|_| MobileBindingsError::InvalidRequest)?;
        with_client(&self.client, |client| {
            client.sms_acquisitions_after(after_id.as_deref(), limit)
        })
        .map(|items| items.into_iter().map(sms_acquisition_view).collect())
    }
    pub fn set_sms_acquisition_state(
        &self,
        id: String,
        state: NativeSmsAcquisitionState,
        reason: Option<String>,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            client.set_sms_acquisition_state(&id, sms_state(state), reason.as_deref())
        })
    }
    pub fn sms_scan_status(
        &self,
        source_generation: String,
        subscription_id: String,
        imported: bool,
    ) -> Result<NativeSmsScanStatus, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.sms_scan_status(&source_generation, &subscription_id, imported)
        })
        .map(|status| NativeSmsScanStatus {
            checkpoint: status.checkpoint,
            history_complete: status.history_complete,
            paused: status.paused,
            reason: status.reason,
        })
    }
    pub fn set_sms_scan_checkpoint(
        &self,
        source_generation: String,
        subscription_id: String,
        imported: bool,
        provider_message_id: String,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            client.set_sms_scan_checkpoint(
                &source_generation,
                &subscription_id,
                imported,
                &provider_message_id,
            )
        })
    }
    pub fn plan_sms_scans(
        &self,
        source_generation: String,
        provider_scope: String,
        observed_high_water: String,
    ) -> Result<Vec<NativeSmsScanPlan>, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.plan_sms_scans(&source_generation, &provider_scope, &observed_high_water)
        })
        .map(|plans| plans.into_iter().map(sms_scan_plan_view).collect())
    }
    /// Additive adaptive history API. Hosts pass current OS facts; the core persists only
    /// cursor/seed progress, never network or charging state.
    pub fn plan_sms_scans_with_history_conditions(
        &self,
        source_generation: String,
        provider_scope: String,
        observed_high_water: String,
        conditions: NativeHistoryImportConditions,
    ) -> Result<Vec<NativeSmsScanPlan>, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.plan_sms_scans_with_history_conditions(
                &source_generation,
                &provider_scope,
                &observed_high_water,
                HistoryImportConditions {
                    unmetered_network: conditions.unmetered_network,
                    charging: conditions.charging,
                },
            )
        })
        .map(|plans| plans.into_iter().map(sms_scan_plan_view).collect())
    }
    pub fn open_history_import_gate(&self, reason: String) -> Result<bool, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.open_history_import_gate(&reason)
        })
    }
    pub fn history_import_gate_open(&self) -> Result<bool, MobileBindingsError> {
        with_client(&self.client, Client::history_import_gate_open)
    }
    pub fn plan_sms_reconciliation(
        &self,
        source_generation: String,
        provider_scope: String,
        observed_high_water: String,
        live_anchor_fingerprint: Option<String>,
    ) -> Result<Option<NativeSmsReconciliationPlan>, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.plan_sms_reconciliation(
                &source_generation,
                &provider_scope,
                &observed_high_water,
                live_anchor_fingerprint.as_deref(),
            )
        })
        .map(|plan| plan.map(sms_reconciliation_plan_view))
    }
    pub fn complete_sms_reconciliation(
        &self,
        source_generation: String,
        provider_scope: String,
        upper_bound: String,
        cursor: Option<String>,
        exhausted: bool,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            client.complete_sms_reconciliation(
                &source_generation,
                &provider_scope,
                &upper_bound,
                cursor.as_deref(),
                exhausted,
            )
        })
    }
    pub fn commit_sms_live_gap_page(
        &self,
        source_generation: String,
        provider_scope: String,
        token: String,
        expected_cursor: Option<String>,
        last_durable_id: Option<String>,
        exhausted: bool,
    ) -> Result<bool, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.commit_sms_live_gap_page(
                &source_generation,
                &provider_scope,
                &token,
                expected_cursor.as_deref(),
                last_durable_id.as_deref(),
                exhausted,
            )
        })
    }
    pub fn set_sms_pending_recheck_cursor(
        &self,
        source_generation: String,
        provider_scope: String,
        imported: bool,
        acquisition_id: Option<String>,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            client.set_sms_pending_recheck_cursor(
                &source_generation,
                &provider_scope,
                imported,
                acquisition_id.as_deref(),
            )
        })
    }
    pub fn ack_sms_scan_exhausted(
        &self,
        source_generation: String,
        provider_scope: String,
        imported: bool,
        frozen_upper_bound: String,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            client.ack_sms_scan_exhausted(
                &source_generation,
                &provider_scope,
                imported,
                &frozen_upper_bound,
            )
        })
    }
    pub fn set_sms_provider_error(
        &self,
        source_generation: String,
        provider_scope: String,
        provider_error: bool,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            client.set_sms_provider_error(&source_generation, &provider_scope, provider_error)
        })
    }
    pub fn sms_history_status(
        &self,
        source_generation: String,
        provider_scope: String,
    ) -> Result<NativeSmsHistoryStatus, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.sms_history_status(&source_generation, &provider_scope)
        })
        .map(sms_history_status_view)
    }

    pub fn begin_mms_acquisition(
        &self,
        input: NativeMmsAcquisitionInput,
    ) -> Result<NativeMmsAcquisition, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.begin_mms_acquisition(mms_input(input))
        })
        .map(mms_acquisition_view)
    }
    pub fn begin_mms_acquisition_outcome(
        &self,
        input: NativeMmsAcquisitionInput,
    ) -> Result<NativeMmsBeginOutcome, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.begin_mms_acquisition_outcome(mms_input(input))
        })
        .map(mms_begin_outcome_view)
    }
    pub fn mms_content_version(&self) -> u32 {
        peppy_client_core::MMS_CONTENT_VERSION
    }
    pub fn mms_acquisitions(
        &self,
        limit: u64,
    ) -> Result<Vec<NativeMmsAcquisition>, MobileBindingsError> {
        let limit = usize::try_from(limit).map_err(|_| MobileBindingsError::InvalidRequest)?;
        with_client(&self.client, |client| client.mms_acquisitions(limit))
            .map(|items| items.into_iter().map(mms_acquisition_view).collect())
    }
    pub fn set_mms_acquisition_state(
        &self,
        id: String,
        state: NativeMmsAcquisitionState,
        reason: Option<String>,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            client.set_mms_acquisition_state(&id, mms_state(state), reason.as_deref())
        })
    }
    pub fn set_mms_acquisition_part(
        &self,
        id: String,
        provider_part_id: String,
        attachment_id: String,
    ) -> Result<(), MobileBindingsError> {
        let attachment_id = parse_id(&attachment_id)?;
        with_client(&self.client, |client| {
            client.set_mms_acquisition_part(&id, &provider_part_id, attachment_id)
        })
    }
    pub fn mms_acquisition_parts(
        &self,
        id: String,
    ) -> Result<Vec<NativeMmsAcquisitionPart>, MobileBindingsError> {
        with_client(&self.client, |client| client.mms_acquisition_parts(&id)).map(|parts| {
            parts
                .into_iter()
                .map(|part| NativeMmsAcquisitionPart {
                    provider_part_id: part.provider_part_id,
                    attachment_id: part.attachment_id.to_string(),
                    width: part.width,
                    height: part.height,
                    duration_ms: part.duration_ms,
                    thumbnail_attachment_id: part.thumbnail_attachment_id.map(|id| id.to_string()),
                    preview_state: mms_preview_state_view(part.preview_state),
                    metadata_recorded: part.metadata_recorded,
                })
                .collect()
        })
    }
    pub fn set_mms_acquisition_part_metadata(
        &self,
        id: String,
        provider_part_id: String,
        width: Option<u32>,
        height: Option<u32>,
        duration_ms: Option<u64>,
        thumbnail_attachment_id: Option<String>,
    ) -> Result<(), MobileBindingsError> {
        let thumbnail_attachment_id = thumbnail_attachment_id
            .as_deref()
            .map(parse_id)
            .transpose()?;
        with_client(&self.client, |client| {
            client.set_mms_acquisition_part_metadata(
                &id,
                &provider_part_id,
                width,
                height,
                duration_ms,
                thumbnail_attachment_id,
            )
        })
    }
    pub fn set_mms_acquisition_part_preview_state(
        &self,
        id: String,
        provider_part_id: String,
        state: NativeMmsPreviewState,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            client.set_mms_acquisition_part_preview_state(
                &id,
                &provider_part_id,
                mms_preview_state(state),
            )
        })
    }
    pub fn complete_mms_acquisition(
        &self,
        id: String,
    ) -> Result<NativeCaptured, MobileBindingsError> {
        with_client(&self.client, |client| client.complete_mms_acquisition(&id)).map(|captured| {
            NativeCaptured {
                message_id: captured.message_id.to_string(),
                conversation_id: captured.conversation_id.to_string(),
                duplicate: captured.duplicate,
            }
        })
    }
    pub fn mms_scan_checkpoint(
        &self,
        source_generation: String,
        subscription_id: String,
        imported: bool,
    ) -> Result<Option<String>, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.mms_scan_checkpoint(&source_generation, &subscription_id, imported)
        })
    }
    pub fn migrate_mms_backfill_state(
        &self,
        generation: String,
        scope: String,
        legacy: NativeMmsLegacyBackfillState,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            client.migrate_mms_backfill_state(
                &generation,
                &scope,
                MmsLegacyBackfillState {
                    history_baseline: legacy.history_baseline,
                    import_history: legacy.import_history,
                    recheck_cursor: legacy.recheck_cursor,
                },
            )
        })
    }
    pub fn plan_mms_backfill_scans(
        &self,
        generation: String,
        scope: String,
        observed_max_id: String,
    ) -> Result<Vec<NativeMmsBackfillScanPlan>, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.plan_mms_backfill_scans(&generation, &scope, &observed_max_id)
        })
        .map(|plans| plans.into_iter().map(mms_backfill_scan_plan_view).collect())
    }
    pub fn request_mms_provider_rescan(
        &self,
        generation: String,
        scope: String,
        observed_max_id: String,
    ) -> Result<bool, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.request_mms_provider_rescan(&generation, &scope, &observed_max_id)
        })
    }
    pub fn commit_mms_provider_rescan_page(
        &self,
        generation: String,
        scope: String,
        token: String,
        expected_cursor: Option<String>,
        last_durable_id: Option<String>,
        exhausted: bool,
    ) -> Result<bool, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.commit_mms_provider_rescan_page(
                &generation,
                &scope,
                &token,
                expected_cursor.as_deref(),
                last_durable_id.as_deref(),
                exhausted,
            )
        })
    }
    pub fn commit_mms_live_gap_page(
        &self,
        generation: String,
        scope: String,
        token: String,
        expected_cursor: Option<String>,
        last_durable_id: Option<String>,
        exhausted: bool,
    ) -> Result<bool, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.commit_mms_live_gap_page(
                &generation,
                &scope,
                &token,
                expected_cursor.as_deref(),
                last_durable_id.as_deref(),
                exhausted,
            )
        })
    }
    pub fn advance_mms_backfill_page(
        &self,
        generation: String,
        scope: String,
        phase: NativeMmsBackfillPhase,
        provider_id: String,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            client.advance_mms_backfill_page(
                &generation,
                &scope,
                mms_backfill_phase(phase),
                &provider_id,
            )
        })
    }
    pub fn finish_mms_backfill_phase(
        &self,
        generation: String,
        scope: String,
        phase: NativeMmsBackfillPhase,
        bound: String,
        exhausted: bool,
    ) -> Result<bool, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.finish_mms_backfill_phase(
                &generation,
                &scope,
                mms_backfill_phase(phase),
                &bound,
                exhausted,
            )
        })
    }
    pub fn mms_backfill_recheck_requests(
        &self,
        generation: String,
        scope: String,
    ) -> Result<NativeMmsBackfillRecheck, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.mms_backfill_recheck_requests(&generation, &scope)
        })
        .map(mms_backfill_recheck_view)
    }
    pub fn mms_backfill_due_rechecks(
        &self,
        generation: String,
        scope: String,
        now_ms: i64,
        conditions: NativeMmsBackfillRecheckConditions,
    ) -> Result<NativeMmsBackfillRecheck, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.mms_backfill_due_rechecks(
                &generation,
                &scope,
                now_ms,
                mms_backfill_recheck_conditions(conditions),
            )
        })
        .map(mms_backfill_recheck_view)
    }
    pub fn record_mms_backfill_recheck_outcome(
        &self,
        acquisition_id: String,
        now_ms: i64,
        outcome: NativeMmsBackfillRecheckOutcome,
        conditions: NativeMmsBackfillRecheckConditions,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            client.record_mms_backfill_recheck_outcome(
                &acquisition_id,
                now_ms,
                mms_backfill_recheck_outcome(outcome),
                mms_backfill_recheck_conditions(conditions),
            )
        })
    }
    pub fn request_mms_recheck(
        &self,
        generation: String,
        scope: String,
        limit: u64,
    ) -> Result<u64, MobileBindingsError> {
        let limit = usize::try_from(limit).map_err(|_| MobileBindingsError::InvalidRequest)?;
        with_client(&self.client, |client| {
            client.request_mms_recheck(&generation, &scope, limit)
        })
        .and_then(|count| u64::try_from(count).map_err(|_| MobileBindingsError::InvalidRequest))
    }
    pub fn mms_backfill_status(
        &self,
        generation: String,
        scope: String,
    ) -> Result<NativeMmsBackfillStatus, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.mms_backfill_status(&generation, &scope)
        })
        .map(mms_backfill_status_view)
    }
    pub fn pause_mms_backfill_for_local_capacity(
        &self,
        generation: String,
        scope: String,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            client.pause_mms_backfill_for_local_capacity(&generation, &scope)
        })
    }
    pub fn report_mms_backfill_vault_quota_exceeded(
        &self,
        generation: String,
        scope: String,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            client.report_mms_backfill_vault_quota_exceeded(&generation, &scope)
        })
    }
    pub fn report_mms_backfill_remote_capacity(
        &self,
        generation: String,
        scope: String,
        has_capacity: bool,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            client.report_mms_backfill_remote_capacity(&generation, &scope, has_capacity)
        })
    }
    pub fn set_mms_scan_checkpoint(
        &self,
        source_generation: String,
        subscription_id: String,
        imported: bool,
        provider_message_id: String,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            client.set_mms_scan_checkpoint(
                &source_generation,
                &subscription_id,
                imported,
                &provider_message_id,
            )
        })
    }
    pub fn mms_pending_media_bytes(&self) -> Result<u64, MobileBindingsError> {
        with_client(&self.client, Client::mms_pending_media_bytes)
    }
    /// Supplies transient Android network facts for deferred gateway MMS media selection.
    pub fn enable_deferred_gateway_media(
        &self,
        wifi_connected: bool,
        media_wifi_only: bool,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            client.enable_deferred_gateway_media(wifi_connected, media_wifi_only)
        })
    }

    pub fn record_gateway_media_failure(
        &self,
        attachment_id: String,
        reason: String,
    ) -> Result<bool, MobileBindingsError> {
        let id = parse_id(&attachment_id)?;
        with_client(&self.client, |client| {
            client.record_gateway_media_failure(id, &reason)
        })
    }

    pub fn record_recovery_snapshot_capacity(
        &self,
        high_water_cursor: String,
        record_count: u64,
    ) -> Result<(), MobileBindingsError> {
        let cursor = parse_cursor(high_water_cursor)?;
        with_client(&self.client, |client| {
            client.record_recovery_snapshot_capacity(cursor, record_count)
        })
    }

    /// Records the server watermark after each replay page has been ingested.
    pub fn observe_server_high_water(
        &self,
        high_water_cursor: String,
    ) -> Result<(), MobileBindingsError> {
        let cursor = parse_cursor(high_water_cursor)?;
        with_client(&self.client, |client| {
            client.observe_server_high_water(cursor)?;
            client.observe_replay_head(cursor)
        })
    }

    pub fn initial_replay_caught_up(&self) -> Result<bool, MobileBindingsError> {
        with_client(&self.client, Client::initial_replay_caught_up)
    }

    /// Call after unlock and before choosing or minting a native contact book.
    pub fn register_device_hint(
        &self,
        platform: String,
        hint: Vec<u8>,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            client.register_device_hint(&platform, &hint)
        })
    }

    /// Call when the host cannot read or create its reinstall-stable hint.
    pub fn register_no_device_hint(&self) -> Result<(), MobileBindingsError> {
        with_client(&self.client, Client::register_no_device_hint)
    }

    /// Retires the books this phone superseded after taking over its previous enrollment's book.
    /// Call once per contacts pass, before `contact_book_selection`. Returns core's JSON result.
    pub fn retire_superseded_contact_books(&self) -> Result<String, MobileBindingsError> {
        with_client(&self.client, Client::retire_superseded_contact_books)
    }

    pub fn contact_book_selection(
        &self,
    ) -> Result<NativeContactBookSelection, MobileBindingsError> {
        with_client(&self.client, Client::contact_book_selection).map(|selection| match selection {
            ContactBookSelection::Inherited {
                book_id,
                retire_book_ids,
            } => NativeContactBookSelection::Inherited {
                book_id,
                retire_book_ids,
            },
            ContactBookSelection::Owned { book_id } => {
                NativeContactBookSelection::Owned { book_id }
            }
            ContactBookSelection::Wait => NativeContactBookSelection::Wait,
            ContactBookSelection::Mint => NativeContactBookSelection::Mint,
        })
    }
    /// Returns the core-filtered upload set for this Android gateway pass.
    pub fn pending_gateway_media_uploads(
        &self,
    ) -> Result<Vec<NativeCipherObject>, MobileBindingsError> {
        with_client(&self.client, Client::pending_gateway_media_uploads)
            .map(|items| items.into_iter().map(cipher_view).collect())
    }

    pub fn pending_gateway_media_downloads(
        &self,
    ) -> Result<Vec<NativeCipherObject>, MobileBindingsError> {
        with_client(&self.client, Client::pending_gateway_media_downloads)
            .map(|objects| objects.into_iter().map(cipher_view).collect())
    }
    /// Deletes only durable-finalized Android gateway MMS capture copies in a bounded batch.
    pub fn cleanup_uploaded_gateway_mms_ciphertext(
        &self,
        limit: u32,
    ) -> Result<NativeGatewayMmsCleanup, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.cleanup_uploaded_gateway_mms_ciphertext(limit)
        })
        .map(gateway_mms_cleanup_view)
    }
    pub fn set_mms_own_address(
        &self,
        subscription_id: String,
        address: String,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            client.set_mms_own_address(&subscription_id, &address)
        })
    }
    pub fn mms_own_address(
        &self,
        subscription_id: String,
    ) -> Result<Option<String>, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.mms_own_address(&subscription_id)
        })
    }
    pub fn mms_reply_context(
        &self,
        conversation_id: String,
    ) -> Result<NativeMmsReplyContext, MobileBindingsError> {
        let conversation_id = parse_id(&conversation_id)?;
        with_client(&self.client, |client| {
            client.mms_reply_context(conversation_id)
        })
        .map(|context| NativeMmsReplyContext {
            recipients: context.recipients,
            blocked_reason: None,
            subject: context.subject,
        })
    }

    pub fn notification_source_device_id(&self) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| {
            // The core config identity is intentionally not otherwise exposed; this is a stable
            // non-secret source identity needed by the Android listener.
            client.notification_source_device_id()
        })
    }

    /// Contact DTOs are Rust-owned JSON schemas; native hosts must not maintain a parallel wire model.
    pub fn capture_contact_book(&self, input_json: String) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.capture_contact_book(&input_json)
        })
    }
    pub fn capture_platform_contacts_json(
        &self,
        input_json: String,
    ) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.capture_platform_contacts_json(&input_json)
        })
    }
    pub fn contact_scan_state_json(
        &self,
        input_json: String,
    ) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.contact_scan_state_json(&input_json)
        })
    }
    pub fn contact_apply_evidence_json(
        &self,
        input_json: String,
    ) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.contact_apply_evidence_json(&input_json)
        })
    }
    pub fn contact_source_context_json(
        &self,
        input_json: String,
    ) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.contact_source_context_json(&input_json)
        })
    }
    pub fn begin_contact_scan(&self, input_json: String) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.begin_contact_scan(&input_json)
        })
    }
    pub fn observe_contact_scan(&self, input_json: String) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.observe_contact_scan(&input_json)
        })
    }
    pub fn finish_contact_scan(&self, input_json: String) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.finish_contact_scan(&input_json)
        })
    }
    pub fn request_contact_sync(&self, input_json: String) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.request_contact_sync(&input_json)
        })
    }
    pub fn contact_sync_request_status(
        &self,
        input_json: String,
    ) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.contact_sync_request_status(&input_json)
        })
    }
    pub fn pending_contact_sync_scans(
        &self,
        input_json: String,
    ) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.pending_contact_sync_scans(&input_json)
        })
    }
    pub fn report_contact_sync_blocked(
        &self,
        input_json: String,
    ) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.report_contact_sync_blocked(&input_json)
        })
    }
    pub fn set_contact_scan_request_capability(
        &self,
        input_json: String,
    ) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.set_contact_scan_request_capability(&input_json)
        })
    }
    pub fn contact_book_view(&self, input_json: String) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| client.contact_book_view(&input_json))
    }
    pub fn request_contact_edit(&self, input_json: String) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.request_contact_edit(&input_json)
        })
    }
    pub fn next_contact_apply_permit(
        &self,
        input_json: String,
    ) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.next_contact_apply_permit(&input_json)
        })
    }
    pub fn reconcile_contact_apply(
        &self,
        input_json: String,
    ) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.reconcile_contact_apply(&input_json)
        })
    }
    pub fn forget_contact_book(&self, input_json: String) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.forget_contact_book(&input_json)
        })
    }

    // Contact query methods (Lane B4)
    pub fn list_contact_books_json(&self) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| client.list_contact_books_json())
    }

    pub fn contact_settings_json(&self, input: String) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| client.contact_settings_json(&input))
    }

    pub fn list_contact_requests_json(&self, input: String) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.list_contact_requests_json(&input)
        })
    }

    pub fn contact_approval_json(&self, input: String) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| client.contact_approval_json(&input))
    }

    pub fn list_restorable_contacts_json(
        &self,
        input: String,
    ) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.list_restorable_contacts_json(&input)
        })
    }

    pub fn restore_contact_json(&self, input: String) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| client.restore_contact_json(&input))
    }

    pub fn prepare_contact_photo(
        &self,
        path: String,
    ) -> Result<NativeAttachmentInfo, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.prepare_contact_photo(std::path::Path::new(&path))
        })
        .map(attachment_view)
    }

    /// Contact photo work queue JSON (uploads with `reference_tracking`, reference
    /// registrations to POST before publishing, reclaim candidates).
    pub fn contact_photo_transfer_state_json(&self) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.contact_photo_transfer_state_json()
        })
    }

    pub fn acknowledge_contact_photo_reference_json(
        &self,
        input_json: String,
    ) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.acknowledge_contact_photo_reference_json(&input_json)
        })
    }

    pub fn acknowledge_contact_photo_reclaim_json(
        &self,
        input_json: String,
    ) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.acknowledge_contact_photo_reclaim_json(&input_json)
        })
    }

    pub fn capture_notification(
        &self,
        input: NativeNotificationCapture,
    ) -> Result<NativeNotificationCaptureOutcome, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.capture_notification(NotificationCapture {
                notification_key: input.notification_key,
                instance: input.instance,
                package_name: input.package_name,
                app_name: input.app_name,
                title: input.title,
                text: input.text,
                category: input.category,
                posted_at: input.posted_at,
                dismissible: input.dismissible,
                app_icon_png_base64: input.app_icon_png_base64,
                mark_read_supported: input.mark_read_supported,
            })
        })
        .map(|outcome| match outcome {
            NotificationCaptureOutcome::Captured => NativeNotificationCaptureOutcome::Captured,
            NotificationCaptureOutcome::Duplicate => NativeNotificationCaptureOutcome::Duplicate,
            NotificationCaptureOutcome::FilteredOut => {
                NativeNotificationCaptureOutcome::FilteredOut
            }
            NotificationCaptureOutcome::DroppedLocked => {
                NativeNotificationCaptureOutcome::DroppedLocked
            }
        })
    }
    /// Returns true when a removal envelope was enqueued.
    pub fn remove_notification(
        &self,
        notification_key: String,
        instance: String,
    ) -> Result<bool, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.remove_notification(&notification_key, &instance)
        })
    }
    /// Returns true when a removal envelope was enqueued.
    pub fn remove_notification_if_current_instance(
        &self,
        notification_key: String,
        instance: String,
    ) -> Result<bool, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.remove_notification_if_current_instance(&notification_key, &instance)
        })
    }
    pub fn notification_snapshot(&self) -> Result<NativeNotificationSnapshot, MobileBindingsError> {
        with_client(&self.client, Client::notification_snapshot).map(notification_snapshot_view)
    }
    pub fn set_app_muted(
        &self,
        source_device_id: String,
        package_name: String,
        app_name: String,
        muted: bool,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |c| {
            c.set_app_muted(&source_device_id, &package_name, &app_name, muted)
        })
    }
    pub fn dismiss_notification(
        &self,
        target: NativeNotificationTarget,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |c| {
            c.dismiss_notification(notification_target(target))
        })
    }
    pub fn mark_notifications_seen(
        &self,
        targets: Vec<NativeNotificationTarget>,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |c| {
            c.mark_notifications_seen(targets.into_iter().map(notification_target).collect())
        })
    }
    pub fn pending_notification_dismissals(
        &self,
        limit: u64,
    ) -> Result<Vec<NativeNotificationDismissal>, MobileBindingsError> {
        let limit = usize::try_from(limit).map_err(|_| MobileBindingsError::InvalidRequest)?;
        with_client(&self.client, |c| c.pending_notification_dismissals(limit)).map(|items| {
            items
                .into_iter()
                .map(|d| NativeNotificationDismissal {
                    id: d.id,
                    target: notification_target_view(d.target),
                    instance: d.instance,
                })
                .collect()
        })
    }
    pub fn complete_notification_dismissal(&self, id: String) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |c| c.complete_notification_dismissal(&id))
    }
    pub fn pending_notification_mark_reads(
        &self,
        now_ms: i64,
        limit: u64,
    ) -> Result<Vec<NativeNotificationMarkRead>, MobileBindingsError> {
        let limit = usize::try_from(limit).map_err(|_| MobileBindingsError::InvalidRequest)?;
        with_client(&self.client, |c| {
            c.pending_notification_mark_reads(now_ms, limit)
        })
        .map(|items| {
            items
                .into_iter()
                .map(|r| NativeNotificationMarkRead {
                    id: r.id,
                    target: notification_target_view(r.target),
                    instance: r.instance,
                })
                .collect()
        })
    }
    /// Consumes the one-use permit right before the OS action; never retry after `true`.
    pub fn begin_notification_mark_read(
        &self,
        id: String,
        now_ms: i64,
    ) -> Result<bool, MobileBindingsError> {
        with_client(&self.client, |c| {
            c.begin_notification_mark_read(&id, now_ms)
        })
    }

    pub fn pending_phone_read_effects(
        &self,
        now_ms: i64,
        limit: u32,
    ) -> Result<Vec<NativePhoneReadEffect>, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.pending_phone_read_effects(now_ms, limit)
        })
        .map(|effects| {
            effects
                .into_iter()
                .map(|effect| NativePhoneReadEffect {
                    message_id: effect.message_id.to_string(),
                    row: provider_row_ref_view(effect.row),
                })
                .collect()
        })
    }

    pub fn phone_read_candidates(
        &self,
        transport: NativePhoneReadTransport,
        source_generation: String,
        after_order: i64,
        limit: u32,
    ) -> Result<Vec<NativePhoneReadCandidate>, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.phone_read_candidates(
                phone_read_transport(transport),
                &source_generation,
                after_order,
                limit,
            )
        })
        .map(|candidates| {
            candidates
                .into_iter()
                .map(phone_read_candidate_view)
                .collect()
        })
    }

    pub fn apply_phone_reads(
        &self,
        candidates: Vec<NativePhoneReadCandidate>,
    ) -> Result<u32, MobileBindingsError> {
        let candidates = candidates
            .into_iter()
            .map(phone_read_candidate)
            .collect::<Result<Vec<_>, _>>()?;
        with_client(&self.client, |client| client.apply_phone_reads(&candidates))
    }

    pub fn complete_phone_read_effects(
        &self,
        message_ids: Vec<String>,
    ) -> Result<(), MobileBindingsError> {
        let message_ids = message_ids
            .iter()
            .map(|id| MessageId::from_str(id).map_err(|_| MobileBindingsError::InvalidRequest))
            .collect::<Result<Vec<_>, _>>()?;
        with_client(&self.client, |client| {
            client.complete_phone_read_effects(&message_ids)
        })
    }

    pub fn sms_provider_rows_seen(
        &self,
        rows: Vec<NativeProviderRowRef>,
    ) -> Result<bool, MobileBindingsError> {
        let rows = rows.into_iter().map(provider_row_ref).collect::<Vec<_>>();
        with_client(&self.client, |client| client.sms_provider_rows_seen(&rows))
    }

    pub fn consume_phone_read_effects(
        &self,
        message_ids: Vec<String>,
        rows: Vec<NativeProviderRowRef>,
        now_ms: i64,
    ) -> Result<u32, MobileBindingsError> {
        let message_ids = message_ids
            .iter()
            .map(|id| MessageId::from_str(id).map_err(|_| MobileBindingsError::InvalidRequest))
            .collect::<Result<Vec<_>, _>>()?;
        let rows = rows.into_iter().map(provider_row_ref).collect::<Vec<_>>();
        with_client(&self.client, |client| {
            client.consume_phone_read_effects(&message_ids, &rows, now_ms)
        })
    }

    pub fn list_conversations(&self) -> Result<Vec<NativeConversation>, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.list_conversations().and_then(|items| {
                items
                    .into_iter()
                    .map(|item| rcs_receive::conversation_view(client, item))
                    .collect()
            })
        })
    }

    pub fn publish_sender_blocklist(
        &self,
        numbers: Option<Vec<String>>,
        can_unblock: bool,
    ) -> Result<bool, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.publish_sender_blocklist(numbers, can_unblock)
        })
    }

    pub fn reconcile_provider_archive(
        &self,
        archived_thread_ids: Vec<String>,
    ) -> Result<u32, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.reconcile_provider_archive(archived_thread_ids)
        })
    }

    pub fn pending_sender_unblocks(
        &self,
    ) -> Result<Vec<NativeSenderUnblockWork>, MobileBindingsError> {
        with_client(&self.client, Client::pending_sender_unblocks).map(|items| {
            items
                .into_iter()
                .map(|item| NativeSenderUnblockWork {
                    request_id: item.request_id,
                    numbers: item.numbers,
                })
                .collect()
        })
    }

    pub fn begin_sender_unblock(&self, request_id: String) -> Result<bool, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.begin_sender_unblock(&request_id)
        })
    }

    pub fn interrupted_sender_unblocks(
        &self,
    ) -> Result<Vec<NativeSenderUnblockWork>, MobileBindingsError> {
        with_client(&self.client, Client::interrupted_sender_unblocks).map(|items| {
            items
                .into_iter()
                .map(|item| NativeSenderUnblockWork {
                    request_id: item.request_id,
                    numbers: item.numbers,
                })
                .collect()
        })
    }

    pub fn complete_sender_unblock(
        &self,
        request_id: String,
        outcome: NativeSenderUnblockOutcome,
    ) -> Result<(), MobileBindingsError> {
        let outcome = match outcome {
            NativeSenderUnblockOutcome::Unblocked => SenderUnblockOutcome::Unblocked,
            NativeSenderUnblockOutcome::NotBlocked => SenderUnblockOutcome::NotBlocked,
            NativeSenderUnblockOutcome::NotAllowed => SenderUnblockOutcome::NotAllowed,
            NativeSenderUnblockOutcome::Failed => SenderUnblockOutcome::Failed,
        };
        with_client(&self.client, |client| {
            client.complete_sender_unblock(&request_id, outcome)
        })
    }

    pub fn set_conversation_pinned(
        &self,
        conversation_id: String,
        pinned: bool,
    ) -> Result<(), MobileBindingsError> {
        let conversation_id = parse_id(&conversation_id)?;
        with_client(&self.client, |client| {
            client.set_conversation_pinned(conversation_id, pinned)
        })
    }

    pub fn messages(
        &self,
        conversation_id: String,
    ) -> Result<Vec<NativeMessage>, MobileBindingsError> {
        let conversation_id = parse_id(&conversation_id)?;
        with_client(&self.client, |client| {
            client.messages(conversation_id).and_then(|items| {
                items
                    .into_iter()
                    .map(|item| rcs_receive::message_view(client, item))
                    .collect()
            })
        })
    }

    pub fn mark_seen(&self, message_id: String) -> Result<bool, MobileBindingsError> {
        let message_id = parse_id(&message_id)?;
        with_client(&self.client, |client| client.mark_seen(message_id))
    }

    pub fn pending_outbox_json(&self) -> Result<Vec<String>, MobileBindingsError> {
        with_client(&self.client, Client::pending_outbox).and_then(|items| {
            items
                .into_iter()
                .map(|item| serde_json::to_string(&item).map_err(|_| MobileBindingsError::Database))
                .collect()
        })
    }

    /// Bounded opaque outbox retrieval for native upload workers, capped at 500.
    ///
    /// Each non-zero call first makes bounded sealing progress: if the active
    /// epoch is unlocked, the core seals at most `min(limit, MAX_SEAL_BATCH)`
    /// of the oldest unsealed rows (captures beyond what unlock/import sealed
    /// implicitly). While locked, sealing is a no-op and already-sealed rows
    /// are still returned. No epoch is activated and nothing touches the
    /// network. It then returns at most `limit` of the oldest sealed,
    /// unacknowledged envelopes, preserving canonical ordering and
    /// byte-identical retries. Repeated calls (acking between them) therefore
    /// eventually expose every sealable row. `limit == 0` returns empty and
    /// seals nothing.
    pub fn pending_outbox_json_batch(
        &self,
        limit: u64,
    ) -> Result<Vec<String>, MobileBindingsError> {
        let limit =
            usize::try_from(limit.min(500)).map_err(|_| MobileBindingsError::InvalidRequest)?;
        if limit == 0 {
            return Ok(Vec::new());
        }
        with_client(&self.client, |client| {
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .and_then(|duration| i64::try_from(duration.as_millis()).ok());
            if let Some(now_ms) = now_ms {
                client.expire_rcs_media_confirmations_at(now_ms)?;
            }
            client.seal_pending_batch(limit.min(MAX_SEAL_BATCH))?;
            client.pending_outbox_batch(limit)
        })
        .and_then(|items| {
            items
                .into_iter()
                .map(|item| serde_json::to_string(&item).map_err(|_| MobileBindingsError::Database))
                .collect()
        })
    }

    pub fn ack_outbox(&self, envelope_id: String) -> Result<(), MobileBindingsError> {
        let envelope_id = parse_id(&envelope_id)?;
        with_client(&self.client, |client| client.ack_outbox(envelope_id))
    }

    /// Journals opaque server envelope JSON. Native code owns the transport and cursor progression.
    pub fn ingest_raw(
        &self,
        envelope_json: Vec<u8>,
        cursor: String,
    ) -> Result<NativeIngestResult, MobileBindingsError> {
        let cursor = parse_cursor(cursor)?;
        with_client(&self.client, |client| {
            client.ingest_raw(&envelope_json, cursor)
        })
        .map(|result| match result {
            peppy_client_core::IngestResult::Journaled => NativeIngestResult {
                state: NativeIngestState::Journaled,
                quarantine_reason: None,
            },
            peppy_client_core::IngestResult::Duplicate => NativeIngestResult {
                state: NativeIngestState::Duplicate,
                quarantine_reason: None,
            },
            peppy_client_core::IngestResult::Quarantined(reason) => NativeIngestResult {
                state: NativeIngestState::Quarantined,
                quarantine_reason: Some(quarantine_reason_name(reason).to_owned()),
            },
        })
    }

    pub fn receive_cursor(&self) -> Result<String, MobileBindingsError> {
        with_client(&self.client, Client::receive_cursor).map(|cursor| cursor.0.to_string())
    }

    pub fn apply_pending(&self, limit: u64) -> Result<NativeApplyReport, MobileBindingsError> {
        let limit = usize::try_from(limit).map_err(|_| MobileBindingsError::InvalidRequest)?;
        with_client(&self.client, |client| client.apply_pending(limit)).map(|report| {
            NativeApplyReport {
                applied: report.applied as u64,
                quarantined: report.quarantined as u64,
                waiting_for_keys: report.waiting_for_keys as u64,
                drained: report.drained as u64,
                snapshot_remaining: report.snapshot_remaining,
                superseded: report.superseded as u64,
            }
        })
    }

    pub fn begin_snapshot(
        &self,
        high_water: String,
        record_count: u64,
        purpose: NativeSnapshotPurpose,
    ) -> Result<NativeSnapshotProgress, MobileBindingsError> {
        let high_water = parse_cursor(high_water)?;
        let purpose = match purpose {
            NativeSnapshotPurpose::Resync => peppy_client_core::SnapshotPurpose::Resync,
            NativeSnapshotPurpose::Restore => peppy_client_core::SnapshotPurpose::Restore,
        };
        with_client(&self.client, |client| {
            client.begin_snapshot(high_water, record_count, purpose)
        })
        .map(snapshot_progress_view)
    }

    pub fn begin_snapshot_with_compaction(
        &self,
        high_water: String,
        record_count: u64,
        purpose: NativeSnapshotPurpose,
        server_compaction_generation: Option<String>,
    ) -> Result<NativeSnapshotProgress, MobileBindingsError> {
        let high_water = parse_cursor(high_water)?;
        let server_compaction_generation = server_compaction_generation
            .map(|value| parse_canonical_u64(&value))
            .transpose()?;
        let purpose = match purpose {
            NativeSnapshotPurpose::Resync => peppy_client_core::SnapshotPurpose::Resync,
            NativeSnapshotPurpose::Restore => peppy_client_core::SnapshotPurpose::Restore,
        };
        with_client(&self.client, |client| {
            client.begin_snapshot_with_compaction(
                high_water,
                record_count,
                purpose,
                server_compaction_generation,
            )
        })
        .map(snapshot_progress_view)
    }

    pub fn begin_snapshot_with_manifest(
        &self,
        high_water: String,
        record_count: u64,
        server_compaction_generation: Option<String>,
    ) -> Result<NativeSnapshotProgress, MobileBindingsError> {
        let high_water = parse_cursor(high_water)?;
        let server_compaction_generation = server_compaction_generation
            .map(|value| parse_canonical_u64(&value))
            .transpose()?;
        with_client(&self.client, |client| {
            client.begin_snapshot_with_manifest(
                high_water,
                record_count,
                server_compaction_generation,
            )
        })
        .map(snapshot_progress_view)
    }

    pub fn set_server_compaction_supported(
        &self,
        supported: bool,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            client.set_server_compaction_supported(supported)
        })
    }

    pub fn set_server_origin_tags_supported(
        &self,
        supported: bool,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            client.set_server_origin_tags_supported(supported)
        })
    }

    /// Records `/v1/snapshot` `compaction_supported` and `compaction_active`, runs one bounded
    /// frontier backfill step and returns the contact sync readiness JSON.
    pub fn set_server_compaction_state(
        &self,
        supported: bool,
        active: bool,
    ) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.set_server_compaction_state(supported, active)
        })
    }

    /// Contact sync readiness JSON (`state`: server_unsupported | needs_unlock |
    /// backfill_pending | ready). Contact producers fail closed unless `ready`.
    pub fn contact_sync_readiness_json(&self) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| client.contact_sync_readiness_json())
    }

    /// One bounded compaction frontier backfill step (readiness JSON plus `processed`).
    pub fn compaction_backfill_step_json(&self, limit: u32) -> Result<String, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.compaction_backfill_step_json(limit)
        })
    }

    pub fn server_compaction_supported(&self) -> Result<bool, MobileBindingsError> {
        with_client(&self.client, Client::server_compaction_supported)
    }

    /// True after a schema upgrade or `request_contact_repair` until a compaction snapshot
    /// promotes. While true, hosts fetch one fenced snapshot (`begin_snapshot_with_compaction`)
    /// instead of republishing owned contacts.
    pub fn contact_repair_required(&self) -> Result<bool, MobileBindingsError> {
        with_client(&self.client, Client::contact_repair_required)
    }

    /// Latches a local projection repair (e.g. after an integrity warning). Does not clear
    /// visible state; the next promoted compaction snapshot replaces it.
    pub fn request_contact_repair(&self) -> Result<(), MobileBindingsError> {
        with_client(&self.client, Client::request_contact_repair)
    }

    pub fn snapshot_projection_status(
        &self,
    ) -> Result<Option<NativeSnapshotProjectionStatus>, MobileBindingsError> {
        use peppy_client_core::SnapshotProjectionState as S;
        with_client(&self.client, Client::snapshot_projection_status).map(|status| {
            status.map(|status| NativeSnapshotProjectionStatus {
                generation: status.generation,
                high_water: status.high_water.0.to_string(),
                state: match status.state {
                    S::Draining => NativeSnapshotProjectionState::Draining,
                    S::Staging => NativeSnapshotProjectionState::Staging,
                    S::Promoted => NativeSnapshotProjectionState::Promoted,
                    S::Failed => NativeSnapshotProjectionState::Failed,
                },
                reason: status.reason,
            })
        })
    }

    pub fn snapshot_progress(&self) -> Result<Option<NativeSnapshotProgress>, MobileBindingsError> {
        with_client(&self.client, Client::snapshot_progress)
            .map(|progress| progress.map(snapshot_progress_view))
    }

    pub fn append_snapshot_raw_page(
        &self,
        generation: u64,
        records: Vec<NativeRawSnapshotRecord>,
    ) -> Result<NativeSnapshotProgress, MobileBindingsError> {
        let records = records
            .into_iter()
            .map(|record| {
                Ok(peppy_client_core::RawSnapshotRecord {
                    cursor: parse_cursor(record.cursor)?,
                    envelope_json: record.envelope_json,
                })
            })
            .collect::<Result<Vec<_>, MobileBindingsError>>()?;
        with_client(&self.client, |client| {
            client.append_snapshot_raw_page(generation, &records)
        })
        .map(snapshot_progress_view)
    }

    pub fn append_snapshot_manifest(
        &self,
        generation: u64,
        entries: Vec<NativeSnapshotManifestEntry>,
    ) -> Result<NativeSnapshotManifestProgress, MobileBindingsError> {
        let entries = entries
            .into_iter()
            .map(|entry| {
                let digest = hex_digest(&entry.digest)?;
                if entry.flags & !0b11 != 0 {
                    return Err(MobileBindingsError::InvalidRequest);
                }
                Ok(peppy_client_core::SnapshotManifestEntry {
                    cursor: parse_cursor(entry.cursor)?,
                    digest,
                    has_compaction: entry.flags & 1 != 0,
                    has_origin_tag: entry.flags & 2 != 0,
                })
            })
            .collect::<Result<Vec<_>, MobileBindingsError>>()?;
        with_client(&self.client, |client| {
            client.append_snapshot_manifest(generation, &entries)
        })
        .map(|result| NativeSnapshotManifestProgress {
            progress: snapshot_progress_view(result.progress),
            missing: result.missing,
        })
    }

    /// Publishes only. Host work loops must drain with `apply_pending` until
    /// `NativeApplyReport.snapshot_remaining` is zero.
    pub fn finish_snapshot(
        &self,
        generation: u64,
    ) -> Result<NativeSnapshotReport, MobileBindingsError> {
        with_client(&self.client, |client| client.finish_snapshot(generation)).map(|report| {
            NativeSnapshotReport {
                journaled: report.journaled as u64,
                duplicate: report.duplicate as u64,
                quarantined: report.quarantined as u64,
                receive_cursor: report.receive_cursor.to_string(),
            }
        })
    }

    pub fn pending_commands(&self) -> Result<Vec<NativeCarrierCommand>, MobileBindingsError> {
        with_client(&self.client, Client::pending_commands).map(|commands| {
            commands
                .into_iter()
                .map(
                    |ReceivedCommand {
                         command_id,
                         subscription_id,
                         message,
                     }| NativeCarrierCommand {
                        command_id: command_id.to_string(),
                        subscription_id,
                        message: payload_view(message),
                    },
                )
                .collect()
        })
    }

    /// Lets an SMS-only adapter reject an immutable pending MMS command before
    /// requesting a carrier permit. It exposes no attachment metadata or keys.
    pub fn pending_command_attachment_count(
        &self,
        command_id: String,
    ) -> Result<u64, MobileBindingsError> {
        let command_id = parse_id(&command_id)?;
        with_client(&self.client, |client| {
            client.pending_command_attachment_count(command_id)
        })?
        .ok_or(MobileBindingsError::NotFound)
    }

    /// A carrier API may be invoked only when this returns NativePermitState::Permit.
    pub fn begin_send_attempt(
        &self,
        command_id: String,
    ) -> Result<NativePermit, MobileBindingsError> {
        let command_id = parse_id(&command_id)?;
        with_client(&self.client, |client| client.begin_send_attempt(command_id)).map(permit_view)
    }

    /// The body the carrier permit would carry right now, read without recording anything. A host
    /// divides or fits this body before `begin_send_attempt`, then sends only when the permit's
    /// body equals it.
    pub fn carrier_send_body(&self, command_id: String) -> Result<String, MobileBindingsError> {
        let command_id = parse_id(&command_id)?;
        with_client(&self.client, |client| client.carrier_send_body(command_id))
    }

    pub fn message_send_cancellation(
        &self,
        message_id: String,
    ) -> Result<NativeSendCancellationView, MobileBindingsError> {
        let message_id = parse_id(&message_id)?;
        with_client(&self.client, |client| {
            client.message_send_cancellation(message_id)
        })
        .map(send_cancellation_view)
    }

    pub fn request_send_cancellation(
        &self,
        message_id: String,
    ) -> Result<NativeSendCancellationView, MobileBindingsError> {
        let message_id = parse_id(&message_id)?;
        with_client(&self.client, |client| {
            client.request_send_cancellation(message_id)
        })
        .map(send_cancellation_view)
    }

    pub fn publish_send_cancellation_capability(
        &self,
        supported: bool,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            client.publish_send_cancellation_capability(supported)
        })
    }

    pub fn publish_reaction_capability(&self, supported: bool) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            client.publish_reaction_capability(supported)
        })
    }

    pub fn publish_group_member_change_capability(
        &self,
        supported: bool,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            client.publish_group_member_change_capability(supported)
        })
    }

    pub fn pending_group_member_change_jobs(
        &self,
    ) -> Result<Vec<NativeGroupMemberChangeJob>, MobileBindingsError> {
        with_client(&self.client, Client::pending_group_member_change_jobs).map(|jobs| {
            jobs.into_iter()
                .map(native_group_member_change_job)
                .collect()
        })
    }

    pub fn begin_group_member_change_attempt(
        &self,
        request_id: String,
    ) -> Result<NativeGroupMemberChangeAttemptDecision, MobileBindingsError> {
        let request_id = parse_id(&request_id)?;
        with_client(&self.client, |client| {
            client.begin_group_member_change_attempt(request_id)
        })
        .map(|decision| match decision {
            peppy_client_core::GroupMemberChangeAttemptDecision::Proceed(job) => {
                NativeGroupMemberChangeAttemptDecision::Proceed {
                    job: native_group_member_change_job(job),
                }
            }
            peppy_client_core::GroupMemberChangeAttemptDecision::Refused(reason) => {
                NativeGroupMemberChangeAttemptDecision::Refused {
                    reason: native_group_member_change_refusal(reason),
                }
            }
            peppy_client_core::GroupMemberChangeAttemptDecision::NotPending => {
                NativeGroupMemberChangeAttemptDecision::NotPending
            }
        })
    }

    pub fn record_group_member_change_outcome(
        &self,
        request_id: String,
        outcome: NativeGroupMemberChangeOutcome,
        reason: Option<NativeGroupMemberChangeRefusal>,
    ) -> Result<(), MobileBindingsError> {
        let request_id = parse_id(&request_id)?;
        let outcome = match outcome {
            NativeGroupMemberChangeOutcome::Done => {
                peppy_client_core::GroupMemberChangeOutcome::Done
            }
            NativeGroupMemberChangeOutcome::NotDone => {
                peppy_client_core::GroupMemberChangeOutcome::NotDone
            }
            NativeGroupMemberChangeOutcome::Unknown => {
                peppy_client_core::GroupMemberChangeOutcome::Unknown
            }
        };
        with_client(&self.client, |client| {
            client.record_group_member_change_outcome(
                request_id,
                outcome,
                reason.map(group_member_change_refusal),
            )
        })
    }

    pub fn begin_group_member_change_refresh(&self) -> Result<u64, MobileBindingsError> {
        with_client(&self.client, Client::begin_group_member_change_refresh)
    }

    pub fn release_group_member_change_fences(
        &self,
        refresh_marker: u64,
        snapshot_token: String,
    ) -> Result<u32, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.release_group_member_change_fences(refresh_marker, &snapshot_token)
        })
    }

    pub fn pending_reaction_jobs(&self) -> Result<Vec<NativeReactionJob>, MobileBindingsError> {
        with_client(&self.client, Client::pending_reaction_jobs).map(|jobs| {
            jobs.into_iter()
                .map(|job| NativeReactionJob {
                    request_id: job.request_id.to_string(),
                    message_id: job.message_id.to_string(),
                    conversation_id: job.conversation_id.to_string(),
                    emoji: job.emoji,
                })
                .collect()
        })
    }

    pub fn begin_reaction_attempt(
        &self,
        request_id: String,
    ) -> Result<NativeReactionAttemptDecision, MobileBindingsError> {
        let request_id = parse_id::<ReactionRequestId>(&request_id)?;
        with_client(&self.client, |client| {
            client.begin_reaction_attempt(request_id)
        })
        .map(native_reaction_attempt_decision)
    }

    pub fn record_reaction_outcome(
        &self,
        request_id: String,
        outcome: NativeReactionOutcome,
        reason: Option<NativeReactionRefusal>,
    ) -> Result<(), MobileBindingsError> {
        let request_id = parse_id::<ReactionRequestId>(&request_id)?;
        let outcome = match outcome {
            NativeReactionOutcome::Sent => ReactionResultState::Sent,
            NativeReactionOutcome::Unknown => ReactionResultState::Unknown,
            NativeReactionOutcome::NotSent => ReactionResultState::NotSent {
                reason: reaction_refusal(reason.ok_or(MobileBindingsError::InvalidRequest)?),
            },
        };
        with_client(&self.client, |client| {
            client.record_reaction_outcome(request_id, outcome)
        })
    }

    /// Publishes this gateway's reaction set for one RCS message when it changed. Returns whether
    /// a `MessageReactions` event was published.
    pub fn ingest_rcs_message_reactions(
        &self,
        google_conversation_id: String,
        google_message_id: String,
        reactions: Vec<NativeRcsReactionEntry>,
        observed_at_ms: i64,
    ) -> Result<bool, MobileBindingsError> {
        let entries = reactions
            .into_iter()
            .map(|entry| RcsReactionEntry {
                emoji: entry.emoji,
                is_self: entry.is_self,
                addresses: entry.addresses,
                unresolved_actors: entry.unresolved_actors,
            })
            .collect();
        with_client(&self.client, |client| {
            client.ingest_rcs_message_reactions(
                &google_conversation_id,
                &google_message_id,
                entries,
                observed_at_ms,
            )
        })
    }

    pub fn process_pending_send_cancellations(&self) -> Result<bool, MobileBindingsError> {
        with_client(&self.client, Client::process_pending_send_cancellations)
    }

    /// Retires commands a snapshot swallowed as history on this gateway. Returns how many.
    pub fn retire_swallowed_commands(&self) -> Result<u32, MobileBindingsError> {
        with_client(&self.client, Client::retire_swallowed_commands)
    }

    pub fn retire_unattempted_commands_from_producers(
        &self,
        producers: Vec<String>,
    ) -> Result<u32, MobileBindingsError> {
        let ids = producers
            .iter()
            .map(|producer| parse_id(producer))
            .collect::<Result<Vec<_>, _>>()?;
        with_client(&self.client, |client| {
            client.retire_unattempted_commands_from_producers(&ids)
        })
    }

    /// Whether the last retirement stopped at a bound, so a later pass should retire again.
    pub fn swallowed_retirement_more_remains(&self) -> Result<bool, MobileBindingsError> {
        with_client(&self.client, Client::swallowed_retirement_more_remains)
    }

    pub fn record_send_result(
        &self,
        command_id: String,
        result: NativeSendResult,
    ) -> Result<String, MobileBindingsError> {
        let command_id = parse_id(&command_id)?;
        with_client(&self.client, |client| {
            client.record_send_result(command_id, send_result(result))
        })
        .map(|state| send_state_name(state).to_owned())
    }

    /// Sensitive bytes for Android Keystore/iOS Keychain/native secure storage only.
    /// This API is deliberately not represented in a view record.
    pub fn export_native_key_cache_for_native_storage(
        &self,
        epoch: u32,
    ) -> Result<Vec<u8>, MobileBindingsError> {
        with_client(&self.client, |client| client.export_native_key_cache(epoch))
            .map(|cache| cache.native_storage_bytes().to_vec())
    }

    /// Imports the opaque bytes previously retrieved from native secure storage.
    pub fn import_native_key_cache_from_native_storage(
        &self,
        bytes: Vec<u8>,
    ) -> Result<(), MobileBindingsError> {
        let cache = NativeKeyCache::from_native_storage(bytes);
        with_client(&self.client, |client| {
            client.import_native_key_cache(&cache)
        })
    }

    pub fn create_compose_draft(
        &self,
        conversation_id: Option<String>,
    ) -> Result<NativeComposeDraft, MobileBindingsError> {
        let conversation_id = conversation_id.as_deref().map(parse_id).transpose()?;
        with_client(&self.client, |client| {
            client.create_compose_draft(conversation_id)
        })
        .and_then(draft_view)
    }

    pub fn compose_drafts(&self) -> Result<Vec<NativeComposeDraft>, MobileBindingsError> {
        with_client(&self.client, Client::compose_drafts)
            .and_then(|drafts| drafts.into_iter().map(draft_view).collect())
    }

    pub fn save_compose_draft(
        &self,
        draft_id: String,
        expected_revision: u64,
        update: NativeComposeDraftUpdate,
    ) -> Result<NativeComposeDraft, MobileBindingsError> {
        let draft_id = parse_id(&draft_id)?;
        let update = draft_update(update)?;
        with_client(&self.client, |client| {
            client.save_compose_draft(draft_id, expected_revision, update)
        })
        .and_then(draft_view)
    }

    pub fn send_compose_draft(
        &self,
        draft_id: String,
        expected_revision: u64,
    ) -> Result<NativeQueuedSend, MobileBindingsError> {
        let draft_id = parse_id(&draft_id)?;
        with_client(&self.client, |client| {
            client.send_compose_draft(draft_id, expected_revision)
        })
        .map(|queued| NativeQueuedSend {
            message_id: queued.message_id.to_string(),
            command_id: queued.command_id.to_string(),
            envelope_id: queued.envelope_id.to_string(),
        })
    }

    pub fn send_compose_draft_checked_transport(
        &self,
        draft_id: String,
        expected_revision: u64,
        expected_transport: String,
    ) -> Result<NativeQueuedSend, MobileBindingsError> {
        let draft_id = parse_id(&draft_id)?;
        let expected_transport = match expected_transport.as_str() {
            "sms" => Transport::Sms,
            "mms" => Transport::Mms,
            "rcs" => Transport::Rcs,
            _ => return Err(MobileBindingsError::InvalidRequest),
        };
        with_client(&self.client, |client| {
            client.send_compose_draft_checked_transport(
                draft_id,
                expected_revision,
                expected_transport,
            )
        })
        .map(|queued| NativeQueuedSend {
            message_id: queued.message_id.to_string(),
            command_id: queued.command_id.to_string(),
            envelope_id: queued.envelope_id.to_string(),
        })
    }

    pub fn prepare_attachment(
        &self,
        source_path: String,
        media_type: String,
        display_name: String,
    ) -> Result<NativeAttachmentInfo, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.prepare_attachment(
                std::path::Path::new(&source_path),
                &media_type,
                &display_name,
            )
        })
        .map(attachment_view)
    }

    pub fn attachment_info(
        &self,
        attachment_id: String,
    ) -> Result<NativeAttachmentInfo, MobileBindingsError> {
        let attachment_id = parse_id(&attachment_id)?;
        with_client(&self.client, |client| client.attachment_info(attachment_id))
            .map(attachment_view)
    }
    pub fn discard_unreferenced_attachment(
        &self,
        attachment_id: String,
    ) -> Result<bool, MobileBindingsError> {
        let attachment_id = parse_id(&attachment_id)?;
        with_client(&self.client, |client| {
            client.discard_unreferenced_attachment(attachment_id)
        })
    }

    pub fn pending_uploads(&self) -> Result<Vec<NativeCipherObject>, MobileBindingsError> {
        with_client(&self.client, Client::pending_uploads)
            .map(|items| items.into_iter().map(cipher_view).collect())
    }

    pub fn pending_downloads(&self) -> Result<Vec<NativeCipherObject>, MobileBindingsError> {
        with_client(&self.client, Client::pending_downloads)
            .map(|items| items.into_iter().map(cipher_view).collect())
    }

    pub fn request_attachment_download(
        &self,
        attachment_id: String,
    ) -> Result<(), MobileBindingsError> {
        let attachment_id = parse_id(&attachment_id)?;
        with_client(&self.client, |client| {
            client.request_attachment_download(attachment_id)
        })
    }

    pub fn evict_attachment_ciphertext(
        &self,
        attachment_id: String,
    ) -> Result<bool, MobileBindingsError> {
        let attachment_id = parse_id(&attachment_id)?;
        with_client(&self.client, |client| {
            client.evict_attachment_ciphertext(attachment_id)
        })
    }

    /// Native-only verified cipher path for upload; never expose it to web content.
    pub fn native_cipher_file_for_upload(
        &self,
        attachment_id: String,
    ) -> Result<String, MobileBindingsError> {
        let attachment_id = parse_id(&attachment_id)?;
        with_client(&self.client, |client| {
            client.native_cipher_file(attachment_id)
        })
        .map(|path| path.to_string_lossy().into_owned())
    }

    pub fn mark_attachment_uploaded(
        &self,
        attachment_id: String,
        remote_object_id: String,
    ) -> Result<(), MobileBindingsError> {
        let attachment_id = parse_id(&attachment_id)?;
        with_client(&self.client, |client| {
            client.mark_attachment_uploaded(attachment_id, &remote_object_id)
        })
    }

    pub fn install_downloaded_attachment(
        &self,
        attachment_id: String,
        downloaded_path: String,
    ) -> Result<(), MobileBindingsError> {
        let attachment_id = parse_id(&attachment_id)?;
        with_client(&self.client, |client| {
            client.install_downloaded_attachment(
                attachment_id,
                std::path::Path::new(&downloaded_path),
            )
        })
    }

    pub fn open_native_plaintext_file(
        &self,
        attachment_id: String,
    ) -> Result<Arc<NativePlaintextHandle>, MobileBindingsError> {
        let attachment_id = parse_id(&attachment_id)?;
        with_client(&self.client, |client| {
            client.open_native_plaintext(attachment_id)
        })
        .map(|file| {
            Arc::new(NativePlaintextHandle {
                file: Mutex::new(Some(file)),
            })
        })
    }
}

#[uniffi::export]
impl NativePlaintextHandle {
    /// Native-only temporary plaintext path. Deleted on dispose/drop, not secure-erased.
    pub fn native_plaintext_path(&self) -> Result<String, MobileBindingsError> {
        let file = self.file.lock().map_err(|_| MobileBindingsError::Storage)?;
        file.as_ref()
            .map(|file| file.path().to_string_lossy().into_owned())
            .ok_or(MobileBindingsError::Closed)
    }
    pub fn dispose(&self) -> Result<(), MobileBindingsError> {
        let mut file = self.file.lock().map_err(|_| MobileBindingsError::Storage)?;
        if file.take().is_none() {
            return Err(MobileBindingsError::Closed);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peppy_client_core::SendRefusalReason;

    #[test]
    fn native_open_rejects_invalid_ids_and_key_length() {
        let valid = uuid::Uuid::new_v4().to_string();
        let config =
            |vault_id: String, device_id: String, database_key: Vec<u8>| NativeOpenConfig {
                database_path: "unused.db".into(),
                vault_id,
                device_id,
                database_key,
            };
        assert!(matches!(
            open_native_client(config("bad".into(), valid.clone(), vec![7; 32])),
            Err(MobileBindingsError::InvalidRequest)
        ));
        assert!(matches!(
            open_native_client(config(valid.clone(), "bad".into(), vec![7; 32])),
            Err(MobileBindingsError::InvalidRequest)
        ));
        assert!(matches!(
            open_native_client(config(valid.clone(), valid, vec![7; 31])),
            Err(MobileBindingsError::InvalidDatabaseKey)
        ));
    }

    /// Seeded network conversations never reach the mobile lists or history. Mobile exports no
    /// search method; the core still indexes the seeded message, so the seed is searchable and the
    /// absence from mobile is not an empty fixture.
    #[test]
    fn network_conversations_stay_out_of_mobile_lists_history_and_search() {
        use peppy_client_core::networks::payload::{
            NetworkConversation, NetworkConversationKind, NetworkDirection, NetworkMessage,
            NetworkPlaceholder, network_conversation_id, network_message_id,
        };
        use peppy_client_core::{LocalSearchRequest, NetworkSeed, SearchKind};

        let path = std::env::temp_dir().join(format!("network-mobile-{}.db", uuid::Uuid::new_v4()));
        let vault = uuid::Uuid::new_v4();
        let client = open_at(&path, &vault.to_string(), &uuid::Uuid::new_v4().to_string());
        let profile = KeyProfile::new(vault, 1).unwrap();
        let header = peppy_crypto::create_vault_check_header(
            &peppy_crypto::derive_root_key("passphrase", &profile).unwrap(),
            profile.clone(),
        )
        .unwrap();
        with_client(&client.client, |core| {
            core.unlock(&profile, &header, "passphrase")
        })
        .unwrap();
        let carrier = client
            .capture_incoming(NativeIncomingSms {
                conversation_id: None,
                sender_address: "+15550004444".into(),
                body: "carrier body".into(),
                provider_message_id: Some("carrier-mobile".into()),
                imported: false,
            })
            .unwrap();

        let conversation = NetworkConversation {
            conversation_id: network_conversation_id("whatsapp", "acct-1", "chat-1"),
            network: "whatsapp".into(),
            account_id: "acct-1".into(),
            remote_ref: "chat-1".into(),
            kind: NetworkConversationKind::Direct,
            title: "Alice".into(),
            participants: Vec::new(),
            ephemeral_timer_s: None,
            updated_at_ms: 20,
        };
        let message = NetworkMessage {
            message_id: network_message_id("whatsapp", "acct-1", "chat-1", "m1"),
            conversation_id: conversation.conversation_id,
            conversation_ref: "chat-1".into(),
            network: "whatsapp".into(),
            account_id: "acct-1".into(),
            remote_id: "m1".into(),
            request_id: None,
            direction: NetworkDirection::Incoming,
            sender_ref: "alice".into(),
            sender_name: Some("Alice".into()),
            body: "network lamp body".into(),
            reply_to_remote_id: None,
            sent_at_ms: 10,
            attachments: Vec::new(),
            placeholder: NetworkPlaceholder::None,
            imported: false,
        };
        let network_id = conversation.conversation_id.to_string();
        with_client(&client.client, |core| {
            let mut seed = NetworkSeed::register(core, DeviceId::new(), vec!["whatsapp".into()])?;
            seed.conversation(conversation.clone())?;
            seed.message(message.clone())
        })
        .unwrap();

        let listed: Vec<String> = client
            .list_conversations()
            .unwrap()
            .into_iter()
            .map(|item| item.conversation_id)
            .collect();
        assert_eq!(listed, vec![carrier.conversation_id.clone()]);
        assert!(client.messages(network_id.clone()).unwrap().is_empty());
        assert_eq!(
            client
                .messages(carrier.conversation_id.clone())
                .unwrap()
                .len(),
            1
        );

        let hits = with_client(&client.client, |core| {
            core.search_local(LocalSearchRequest {
                query: "lamp".into(),
                kind: Some(SearchKind::Message),
                cursor: None,
                limit: None,
            })
        })
        .unwrap();
        assert!(
            hits.items.iter().any(|hit| matches!(
                hit,
                peppy_client_core::LocalSearchHit::Message { conversation_id, .. }
                    if conversation_id == &network_id
            )),
            "the seeded message must be searchable in the core"
        );
    }

    #[test]
    fn manifest_binding_validates_flags_and_maps_begin_and_progress() {
        let path =
            std::env::temp_dir().join(format!("manifest-binding-{}.db", uuid::Uuid::new_v4()));
        let vault = uuid::Uuid::new_v4().to_string();
        let device = uuid::Uuid::new_v4().to_string();
        let client = open_at(&path, &vault, &device);
        // Captured rows are sealed (and so listed as outbox envelopes) only once the vault is unlocked.
        let profile = KeyProfile::new(uuid::Uuid::parse_str(&vault).unwrap(), 1).unwrap();
        let header = peppy_crypto::create_vault_check_header(
            &peppy_crypto::derive_root_key("passphrase", &profile).unwrap(),
            profile.clone(),
        )
        .unwrap();
        with_client(&client.client, |core| {
            core.unlock(&profile, &header, "passphrase")
        })
        .unwrap();
        client
            .capture_incoming(NativeIncomingSms {
                conversation_id: None,
                sender_address: "+15550003333".into(),
                body: "held record".into(),
                provider_message_id: Some("held-1".into()),
                imported: false,
            })
            .unwrap();
        let envelope =
            with_client(&client.client, |core| Ok(core.pending_outbox()?.remove(0))).unwrap();
        with_client(&client.client, |core| {
            core.ingest(&envelope, peppy_client_core::Cursor(1))
                .map(|_| ())
        })
        .unwrap();
        let digest: String = envelope
            .wire_digest()
            .unwrap()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let entry = |flags: u8, digest: String| NativeSnapshotManifestEntry {
            cursor: "1".into(),
            digest,
            flags,
        };
        // An unflagged entry for a held plain record verifies through the binding.
        let progress = client
            .begin_snapshot_with_manifest("1".into(), 1, None)
            .unwrap();
        assert!(progress.manifest);
        let page = client
            .append_snapshot_manifest(progress.generation, vec![entry(0, digest.clone())])
            .unwrap();
        assert_eq!(page.missing, 0);
        // Each header flag reaches the core: a flagged entry never verifies, so it is missing.
        for flags in [1u8, 2] {
            let progress = client
                .begin_snapshot_with_manifest("1".into(), 1, None)
                .unwrap();
            let page = client
                .append_snapshot_manifest(progress.generation, vec![entry(flags, digest.clone())])
                .unwrap();
            assert_eq!(page.missing, 1, "flags {flags} must reach the core");
        }
        // Only 0..=3 are valid; 4 is rejected before the core sees it.
        let progress = client
            .begin_snapshot_with_manifest("1".into(), 1, None)
            .unwrap();
        assert!(matches!(
            client.append_snapshot_manifest(progress.generation, vec![entry(4, digest.clone())]),
            Err(MobileBindingsError::InvalidRequest)
        ));
        assert!(matches!(
            client.append_snapshot_manifest(progress.generation, vec![entry(0, "AA".repeat(32))]),
            Err(MobileBindingsError::InvalidRequest)
        ));
        assert!(matches!(
            client.begin_snapshot_with_manifest("1000001".into(), 1_000_001, None),
            Err(MobileBindingsError::SnapshotTooLarge)
        ));
        assert!(
            !client
                .begin_snapshot("1".into(), 1, NativeSnapshotPurpose::Resync)
                .unwrap()
                .manifest
        );
        drop(client);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn manifest_hex_digest_rejects_noncanonical_input() {
        assert_eq!(hex_digest(&"00".repeat(32)).unwrap(), [0; 32]);
        assert!(matches!(
            hex_digest(&"AA".repeat(32)),
            Err(MobileBindingsError::InvalidRequest)
        ));
        assert!(matches!(
            hex_digest("0"),
            Err(MobileBindingsError::InvalidRequest)
        ));
        assert!(matches!(
            hex_digest(&"gg".repeat(32)),
            Err(MobileBindingsError::InvalidRequest)
        ));
    }

    #[test]
    fn permit_view_keeps_new_blocks_non_authorising() {
        let blocked_states = [
            (
                PermitBlock::RouteUnavailable,
                NativePermitState::RouteUnavailable,
            ),
            (PermitBlock::UnknownRoute, NativePermitState::UnknownRoute),
            (
                PermitBlock::MappingUnproven,
                NativePermitState::MappingUnproven,
            ),
            (
                PermitBlock::CarrierOnlyProofUnavailable,
                NativePermitState::CarrierOnlyProofUnavailable,
            ),
            (
                PermitBlock::CancellationRequested,
                NativePermitState::CancellationRequested,
            ),
            (PermitBlock::RuleHeld, NativePermitState::RuleHeld),
            (
                PermitBlock::GroupRefused(SendRefusalReason::UpdateRequired),
                NativePermitState::GroupUpdateRequired,
            ),
            (
                PermitBlock::GroupRefused(SendRefusalReason::Withdrawn),
                NativePermitState::GroupWithdrawn,
            ),
        ];

        for (block, expected_state) in blocked_states {
            let permit = permit_view(PermitDecision::Blocked(block));
            assert_eq!(permit.state, expected_state);
            assert_eq!(permit.command, None);
            assert_eq!(permit.existing_send_state, None);
        }
    }

    #[test]
    fn already_attempted_core_error_is_a_conflict_without_authority() {
        assert!(matches!(
            MobileBindingsError::from(CoreError::AlreadyAttempted(SendState::AttemptRecorded)),
            MobileBindingsError::Conflict,
        ));

        let permit = permit_view(PermitDecision::AlreadyAttempted(SendState::AttemptRecorded));
        assert_eq!(permit.state, NativePermitState::AlreadyAttempted);
        assert_eq!(permit.command, None);
        assert_eq!(
            permit.existing_send_state.as_deref(),
            Some("AttemptRecorded")
        );
    }

    /// Removes a temporary database, its SQLite sidecars and its `.media` root when the test ends,
    /// including after a failed assertion. Declare it before any client that opens the database.
    struct TempDatabase(std::path::PathBuf);

    impl TempDatabase {
        fn new(file_name: String) -> Self {
            Self(std::env::temp_dir().join(file_name))
        }
    }

    impl std::ops::Deref for TempDatabase {
        type Target = std::path::Path;

        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    impl AsRef<std::path::Path> for TempDatabase {
        fn as_ref(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for TempDatabase {
        fn drop(&mut self) {
            for suffix in ["", "-wal", "-shm"] {
                let mut name = self.0.clone().into_os_string();
                name.push(suffix);
                let _ = std::fs::remove_file(std::path::PathBuf::from(name));
            }
            let mut media = self.0.clone().into_os_string();
            media.push(".media");
            let _ = std::fs::remove_dir_all(std::path::PathBuf::from(media));
        }
    }

    /// Removes a temporary directory tree when the test ends, including after a failed assertion.
    struct TempRoot(std::path::PathBuf);

    impl TempRoot {
        fn new(name: String) -> Self {
            Self(std::env::temp_dir().join(name))
        }
    }

    impl std::ops::Deref for TempRoot {
        type Target = std::path::Path;

        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    impl AsRef<std::path::Path> for TempRoot {
        fn as_ref(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn native_retention_response_validates_full_identity() {
        let path = TempDatabase::new(format!(
            "peppy-mobile-retention-{}.db",
            uuid::Uuid::new_v4()
        ));
        let device_id = uuid::Uuid::new_v4().to_string();
        let client = open_native_client(NativeOpenConfig {
            database_path: path.to_string_lossy().into_owned(),
            vault_id: uuid::Uuid::new_v4().to_string(),
            device_id: device_id.clone(),
            database_key: vec![6; 32],
        })
        .unwrap();
        assert!(!client.attachment_retention_protocol_enabled().unwrap());
        client
            .configure_attachment_retention_protocol(true)
            .unwrap();
        assert!(client.attachment_retention_protocol_enabled().unwrap());
        assert!(!client.attachment_retention_preparation_pending().unwrap());
        let pending = client
            .begin_attachment_retention_use(
                uuid::Uuid::new_v4().to_string(),
                NativeAttachmentUseKind::PendingSend,
            )
            .unwrap();
        assert_eq!(pending.device_id, device_id);
        assert!(client.attachment_retention_preparation_pending().unwrap());
        assert_eq!(
            client.prepare_attachment_retention_operations(10).unwrap(),
            vec![pending.clone()]
        );
        assert!(
            client
                .apply_attachment_retention_response(NativeAttachmentUseResponse {
                    use_id: pending.use_id.clone(),
                    attachment_id: pending.attachment_id.clone(),
                    device_id: uuid::Uuid::new_v4().to_string(),
                    kind: pending.kind,
                    state: NativeAttachmentUseState::Registered,
                })
                .is_err()
        );
        client
            .apply_attachment_retention_response(NativeAttachmentUseResponse {
                use_id: pending.use_id,
                attachment_id: pending.attachment_id,
                device_id,
                kind: pending.kind,
                state: NativeAttachmentUseState::Registered,
            })
            .unwrap();
        assert!(
            client
                .pending_attachment_retention_operations()
                .unwrap()
                .is_empty()
        );
        assert!(
            client
                .prepare_attachment_retention_operations(10)
                .unwrap()
                .is_empty()
        );
        assert!(!client.attachment_retention_preparation_pending().unwrap());
    }

    #[test]
    fn native_transport_strings_match_carrier_dispatch_contract() {
        assert_eq!(transport_name(Transport::Sms), "sms");
        assert_eq!(transport_name(Transport::Mms), "mms");
        assert_eq!(transport_name(Transport::Rcs), "rcs");
    }
    #[test]
    fn mms_own_address_forwards_to_core() {
        let path = TempDatabase::new(format!("peppy-mobile-mms-own-{}.db", uuid::Uuid::new_v4()));
        let client = open_native_client(NativeOpenConfig {
            database_path: path.to_string_lossy().into_owned(),
            vault_id: uuid::Uuid::new_v4().to_string(),
            device_id: uuid::Uuid::new_v4().to_string(),
            database_key: vec![7; 32],
        })
        .unwrap();
        assert_eq!(client.mms_own_address("sim-1".into()).unwrap(), None);
        client
            .set_mms_own_address("sim-1".into(), "+15555550100".into())
            .unwrap();
        assert_eq!(
            client.mms_own_address("sim-1".into()).unwrap(),
            Some("+15555550100".to_string())
        );
    }
    #[test]
    fn contact_repair_and_projection_status_forward_to_core() {
        let path = TempDatabase::new(format!("peppy-mobile-repair-{}.db", uuid::Uuid::new_v4()));
        let client = open_native_client(NativeOpenConfig {
            database_path: path.to_string_lossy().into_owned(),
            vault_id: uuid::Uuid::new_v4().to_string(),
            device_id: uuid::Uuid::new_v4().to_string(),
            database_key: vec![9; 32],
        })
        .unwrap();
        assert!(!client.contact_repair_required().unwrap());
        client.request_contact_repair().unwrap();
        assert!(client.contact_repair_required().unwrap());
        assert_eq!(client.snapshot_projection_status().unwrap(), None);
        // A zero-record compaction snapshot promotes and clears the latch.
        let progress = client
            .begin_snapshot_with_compaction(
                "0".into(),
                0,
                NativeSnapshotPurpose::Resync,
                Some("3".into()),
            )
            .unwrap();
        client.finish_snapshot(progress.generation).unwrap();
        client.apply_pending(100).unwrap();
        let status = client.snapshot_projection_status().unwrap().unwrap();
        assert_eq!(status.state, NativeSnapshotProjectionState::Promoted);
        assert_eq!(status.reason, None);
        assert!(!client.contact_repair_required().unwrap());
    }

    fn rcs_client() -> (TempDatabase, Arc<NativeClient>, String) {
        let path = TempDatabase::new(format!("peppy-mobile-rcs-{}.db", uuid::Uuid::new_v4()));
        let vault_id = uuid::Uuid::new_v4().to_string();
        let gateway_device_id = uuid::Uuid::new_v4().to_string();
        let material = create_vault_material(vault_id.clone(), "test passphrase".into()).unwrap();
        let client = open_native_client(NativeOpenConfig {
            database_path: path.to_string_lossy().into_owned(),
            vault_id,
            device_id: gateway_device_id.clone(),
            database_key: vec![10; 32],
        })
        .unwrap();
        client
            .unlock(
                material.profile_json,
                material.header_json,
                "test passphrase".into(),
            )
            .unwrap();
        (path, client, gateway_device_id)
    }

    fn rcs_status(
        gateway_device_id: peppy_client_core::DeviceId,
        state: peppy_client_core::RcsCapabilityState,
        revision: u64,
        observed_at_ms: i64,
    ) -> peppy_client_core::RcsLinkStatusEvent {
        peppy_client_core::RcsLinkStatusEvent {
            gateway_device_id,
            state,
            availability: state == peppy_client_core::RcsCapabilityState::Linked,
            health: state == peppy_client_core::RcsCapabilityState::Linked,
            phone_responsive: state == peppy_client_core::RcsCapabilityState::Linked,
            observed_at_ms,
            capability_revision: revision,
            feature_bits: 7,
            linked_since_ms: (state == peppy_client_core::RcsCapabilityState::Linked)
                .then_some(observed_at_ms),
        }
    }

    fn rcs_eligibility(
        gateway_device_id: peppy_client_core::DeviceId,
        conversation_id: peppy_client_core::ConversationId,
        revision: u64,
        observed_at_ms: i64,
    ) -> peppy_client_core::RcsEligibilityProjection {
        peppy_client_core::RcsEligibilityProjection {
            conversation_id,
            eligibility: peppy_client_core::RcsEligibility::Eligible,
            feature_bits: 3,
            mapping_revision: revision,
            observed_at_ms,
            gateway_device_id,
        }
    }

    fn publish_rcs(
        client: &NativeClient,
        status: &peppy_client_core::RcsLinkStatusEvent,
        eligibility: &[peppy_client_core::RcsEligibilityProjection],
        now_ms: i64,
    ) {
        client
            .client
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .publish_rcs_capability(status, eligibility, now_ms)
            .unwrap();
    }

    #[test]
    fn rcs_read_methods_report_missing_invalid_and_closed_without_authority() {
        let (_path, client, gateway_device_id) = rcs_client();
        let conversation_id = uuid::Uuid::new_v4().to_string();

        assert_eq!(
            client
                .rcs_link_status(gateway_device_id.clone(), 1_000)
                .unwrap(),
            None
        );
        assert_eq!(
            client
                .rcs_eligibility_projection(conversation_id, gateway_device_id.clone(), 1_000)
                .unwrap(),
            None
        );
        assert!(
            !client
                .rcs_gateway_supported(gateway_device_id.clone(), 1_000)
                .unwrap()
        );
        assert!(matches!(
            client.rcs_link_status("not-a-uuid".into(), 1_000),
            Err(MobileBindingsError::InvalidRequest)
        ));

        client.dispose().unwrap();
        assert!(matches!(
            client.rcs_gateway_supported(gateway_device_id, 1_000),
            Err(MobileBindingsError::Closed)
        ));
    }

    #[test]
    fn rcs_read_methods_preserve_fresh_status_and_suppress_unavailable_or_unlinked_eligibility() {
        let (_path, client, gateway_device_id) = rcs_client();
        let gateway = parse_id::<peppy_client_core::DeviceId>(&gateway_device_id).unwrap();
        let conversation = peppy_client_core::ConversationId::new();
        let linked = rcs_status(
            gateway,
            peppy_client_core::RcsCapabilityState::Linked,
            1,
            1_000,
        );
        let eligibility = rcs_eligibility(gateway, conversation, 1, 1_000);
        publish_rcs(&client, &linked, std::slice::from_ref(&eligibility), 1_000);

        let status = client
            .rcs_link_status(gateway_device_id.clone(), 1_001)
            .unwrap()
            .unwrap();
        assert_eq!(status.state, NativeRcsLinkState::Linked);
        assert!(status.current);
        assert!(status.availability);
        assert!(status.health);
        assert!(status.phone_responsive);
        assert_eq!(status.observed_at_ms, 1_000);
        assert_eq!(status.capability_revision, 1);
        assert_eq!(status.feature_bits, 7);
        assert!(
            client
                .rcs_gateway_supported(gateway_device_id.clone(), 1_001)
                .unwrap()
        );
        assert_eq!(
            client
                .rcs_eligibility_projection(
                    conversation.to_string(),
                    gateway_device_id.clone(),
                    1_001,
                )
                .unwrap()
                .unwrap()
                .eligibility,
            NativeRcsEligibility::Eligible
        );

        let unavailable = rcs_status(
            gateway,
            peppy_client_core::RcsCapabilityState::Unavailable,
            2,
            1_002,
        );
        publish_rcs(&client, &unavailable, &[], 1_002);
        let status = client
            .rcs_link_status(gateway_device_id.clone(), 1_002)
            .unwrap()
            .unwrap();
        assert_eq!(status.state, NativeRcsLinkState::Unavailable);
        assert!(status.current);
        assert!(
            !client
                .rcs_gateway_supported(gateway_device_id.clone(), 1_002)
                .unwrap()
        );
        assert_eq!(
            client
                .rcs_eligibility_projection(
                    conversation.to_string(),
                    gateway_device_id.clone(),
                    1_002,
                )
                .unwrap()
                .unwrap()
                .eligibility,
            NativeRcsEligibility::Unknown
        );

        let unlinked = rcs_status(
            gateway,
            peppy_client_core::RcsCapabilityState::Unlinked,
            3,
            1_003,
        );
        publish_rcs(&client, &unlinked, &[], 1_003);
        let status = client
            .rcs_link_status(gateway_device_id.clone(), 1_003)
            .unwrap()
            .unwrap();
        assert_eq!(status.state, NativeRcsLinkState::Unlinked);
        assert!(status.current);
        assert_eq!(
            client
                .rcs_eligibility_projection(conversation.to_string(), gateway_device_id, 1_003)
                .unwrap()
                .unwrap()
                .eligibility,
            NativeRcsEligibility::Unknown
        );
    }

    #[test]
    fn rcs_read_methods_mark_stale_gateway_status_and_future_evidence_not_current() {
        let (_path, client, gateway_device_id) = rcs_client();
        let gateway = parse_id::<peppy_client_core::DeviceId>(&gateway_device_id).unwrap();
        let conversation = peppy_client_core::ConversationId::new();
        let linked = rcs_status(
            gateway,
            peppy_client_core::RcsCapabilityState::Linked,
            1,
            1_000,
        );
        let eligibility = rcs_eligibility(gateway, conversation, 1, 1_000);
        publish_rcs(&client, &linked, std::slice::from_ref(&eligibility), 1_000);

        let mut refreshed = rcs_status(
            gateway,
            peppy_client_core::RcsCapabilityState::Linked,
            2,
            1_000 + peppy_client_core::RCS_CAPABILITY_STALE_MS,
        );
        refreshed.linked_since_ms = Some(1_000);
        publish_rcs(&client, &refreshed, &[], refreshed.observed_at_ms);
        assert_eq!(
            client
                .rcs_eligibility_projection(
                    conversation.to_string(),
                    gateway_device_id.clone(),
                    refreshed.observed_at_ms,
                )
                .unwrap()
                .unwrap()
                .eligibility,
            NativeRcsEligibility::Eligible
        );

        let stale_now = refreshed.observed_at_ms + peppy_client_core::RCS_CAPABILITY_STALE_MS + 1;
        assert!(
            !client
                .rcs_link_status(gateway_device_id.clone(), stale_now)
                .unwrap()
                .unwrap()
                .current
        );
        assert_eq!(
            client
                .rcs_eligibility_projection(
                    conversation.to_string(),
                    gateway_device_id.clone(),
                    stale_now,
                )
                .unwrap()
                .unwrap()
                .eligibility,
            NativeRcsEligibility::Unknown
        );

        let future = rcs_status(
            gateway,
            peppy_client_core::RcsCapabilityState::Linked,
            3,
            2_000,
        );
        let future_eligibility = rcs_eligibility(gateway, conversation, 3, 2_000);
        publish_rcs(
            &client,
            &future,
            std::slice::from_ref(&future_eligibility),
            2_000,
        );
        assert!(
            !client
                .rcs_link_status(gateway_device_id.clone(), 1_999)
                .unwrap()
                .unwrap()
                .current
        );
        assert_eq!(
            client
                .rcs_eligibility_projection(conversation.to_string(), gateway_device_id, 1_999)
                .unwrap()
                .unwrap()
                .eligibility,
            NativeRcsEligibility::Unknown
        );
    }

    #[test]
    fn rcs_status_expiry_boundary_matches_core_freshness() {
        let (_path, client, gateway_device_id) = rcs_client();
        let gateway = parse_id::<peppy_client_core::DeviceId>(&gateway_device_id).unwrap();
        let linked = rcs_status(
            gateway,
            peppy_client_core::RcsCapabilityState::Linked,
            1,
            1_000,
        );
        publish_rcs(&client, &linked, &[], 1_000);

        let status = client
            .rcs_link_status(gateway_device_id.clone(), 1_000)
            .unwrap()
            .unwrap();
        let deadline = status.expires_at_ms.unwrap();
        assert_eq!(
            deadline,
            1_000 + peppy_client_core::RCS_CAPABILITY_STALE_MS + 1
        );
        let current_at = |now_ms| {
            client
                .rcs_link_status(gateway_device_id.clone(), now_ms)
                .unwrap()
                .unwrap()
                .current
        };
        assert!(current_at(deadline - 1));
        assert!(!current_at(deadline));
    }

    #[test]
    fn contact_sync_request_methods_forward_json_to_core() {
        let vault_id = uuid::Uuid::new_v4().to_string();
        let material = create_vault_material(vault_id.clone(), "test passphrase".into()).unwrap();
        let path = TempDatabase::new(format!(
            "peppy-mobile-contact-sync-{}.db",
            uuid::Uuid::new_v4()
        ));
        let client = open_native_client(NativeOpenConfig {
            database_path: path.to_string_lossy().into_owned(),
            vault_id,
            device_id: uuid::Uuid::new_v4().to_string(),
            database_key: vec![9; 32],
        })
        .unwrap();
        client
            .unlock(
                material.profile_json,
                material.header_json,
                "test passphrase".into(),
            )
            .unwrap();

        for result in [
            client.request_contact_sync("{".into()),
            client.contact_sync_request_status("{".into()),
            client.pending_contact_sync_scans("{".into()),
            client.report_contact_sync_blocked("{".into()),
            client.set_contact_scan_request_capability("{".into()),
        ] {
            assert!(matches!(result, Err(MobileBindingsError::InvalidRequest)));
        }

        client.dispose().unwrap();
    }

    #[test]
    fn send_and_quarantine_names_keep_native_contract_strings() {
        let send_states = [
            (SendState::QueuedLocal, "QueuedLocal"),
            (SendState::AcceptedServer, "AcceptedServer"),
            (SendState::PersistedGateway, "PersistedGateway"),
            (SendState::AttemptRecorded, "AttemptRecorded"),
            (SendState::SubmittedToOs, "SubmittedToOs"),
            (SendState::Sent, "Sent"),
            (SendState::Delivered, "Delivered"),
            (SendState::FailedBeforeSubmission, "FailedBeforeSubmission"),
            (SendState::FailedConfirmed, "FailedConfirmed"),
            (SendState::OutcomeUnknown, "OutcomeUnknown"),
        ];
        for (state, name) in send_states {
            assert_eq!(send_state_name(state), name);
        }
        let reasons = [
            (QuarantineReason::MalformedEnvelope, "MalformedEnvelope"),
            (QuarantineReason::WrongVault, "WrongVault"),
            (QuarantineReason::EnvelopeConflict, "EnvelopeConflict"),
            (QuarantineReason::ProfileMismatch, "ProfileMismatch"),
            (
                QuarantineReason::AuthenticationFailed,
                "AuthenticationFailed",
            ),
            (QuarantineReason::InvalidPayload, "InvalidPayload"),
            (QuarantineReason::PayloadConflict, "PayloadConflict"),
        ];
        for (reason, name) in reasons {
            assert_eq!(quarantine_reason_name(reason), name);
        }
    }

    #[test]
    fn cursor_inputs_reject_noncanonical_values_and_accept_canonical_zero() {
        let path = TempDatabase::new(format!("peppy-mobile-cursor-{}.db", uuid::Uuid::new_v4()));
        let client = open_native_client(NativeOpenConfig {
            database_path: path.to_string_lossy().into_owned(),
            vault_id: uuid::Uuid::new_v4().to_string(),
            device_id: uuid::Uuid::new_v4().to_string(),
            database_key: vec![5; 32],
        })
        .unwrap();
        // Same canonical parser as the other cursor-bearing native entry points.
        for bad in ["+1", "01", "", "18446744073709551616"] {
            assert!(
                matches!(
                    client.begin_snapshot(bad.into(), 0, NativeSnapshotPurpose::Resync),
                    Err(MobileBindingsError::InvalidRequest)
                ),
                "begin_snapshot accepted {bad:?}"
            );
            assert!(
                matches!(
                    client.ingest_raw(Vec::new(), bad.into()),
                    Err(MobileBindingsError::InvalidRequest)
                ),
                "ingest_raw accepted {bad:?}"
            );
        }
        assert!(
            client
                .begin_snapshot("0".into(), 0, NativeSnapshotPurpose::Resync)
                .is_ok()
        );
    }

    #[test]
    fn closed_handle_is_typed() {
        let path = TempDatabase::new(format!("peppy-mobile-{}.db", uuid::Uuid::new_v4()));
        let client = open_native_client(NativeOpenConfig {
            database_path: path.to_string_lossy().into_owned(),
            vault_id: uuid::Uuid::new_v4().to_string(),
            device_id: uuid::Uuid::new_v4().to_string(),
            database_key: vec![7; 32],
        })
        .unwrap();
        client.dispose().unwrap();
        assert!(matches!(
            client.list_conversations(),
            Err(MobileBindingsError::Closed)
        ));
    }

    #[test]
    fn conversation_pinning_projects_state_and_validates_requests() {
        let path = std::env::temp_dir().join(format!(
            "peppy-mobile-conversation-pinning-{}.db",
            uuid::Uuid::new_v4()
        ));
        let vault_id = uuid::Uuid::new_v4().to_string();
        let client = open_native_client(NativeOpenConfig {
            database_path: path.to_string_lossy().into_owned(),
            vault_id: vault_id.clone(),
            device_id: uuid::Uuid::new_v4().to_string(),
            database_key: vec![7; 32],
        })
        .unwrap();

        let captured = client
            .capture_incoming(NativeIncomingSms {
                conversation_id: None,
                sender_address: "+15555550100".into(),
                body: "pin this conversation".into(),
                provider_message_id: Some("conversation-pinning-1".into()),
                imported: false,
            })
            .unwrap();
        let conversation_id = captured.conversation_id;

        assert!(!client.list_conversations().unwrap()[0].pinned);
        assert!(matches!(
            client.set_conversation_pinned("not-a-conversation-id".into(), true),
            Err(MobileBindingsError::InvalidRequest)
        ));
        assert!(matches!(
            client.set_conversation_pinned(conversation_id.clone(), true),
            Err(MobileBindingsError::KeysUnavailable)
        ));

        let material = create_vault_material(vault_id, "test passphrase".into()).unwrap();
        client
            .unlock(
                material.profile_json,
                material.header_json,
                "test passphrase".into(),
            )
            .unwrap();
        client
            .set_conversation_pinned(conversation_id.clone(), true)
            .unwrap();
        assert_eq!(
            client.list_conversations().unwrap()[0],
            NativeConversation {
                conversation_id,
                unread_count: 1,
                pinned: true,
                rcs_encryption: None,
                rcs_history_gap: false,
            }
        );

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn sender_blocklist_gateway_methods_forward_to_core() {
        let path = TempDatabase::new(format!(
            "peppy-mobile-sender-blocklist-{}.db",
            uuid::Uuid::new_v4()
        ));
        let vault_id = uuid::Uuid::new_v4().to_string();
        let material = create_vault_material(vault_id.clone(), "test passphrase".into()).unwrap();
        let client = open_native_client(NativeOpenConfig {
            database_path: path.to_string_lossy().into_owned(),
            vault_id,
            device_id: uuid::Uuid::new_v4().to_string(),
            database_key: vec![7; 32],
        })
        .unwrap();
        client
            .unlock(
                material.profile_json,
                material.header_json,
                "test passphrase".into(),
            )
            .unwrap();

        assert!(
            client
                .publish_sender_blocklist(Some(vec!["+15555550100".into()]), true)
                .unwrap()
        );
        assert!(
            !client
                .publish_sender_blocklist(Some(vec!["+15555550100".into()]), true)
                .unwrap()
        );
        assert_eq!(client.reconcile_provider_archive(Vec::new()).unwrap(), 0);
        assert!(client.pending_sender_unblocks().unwrap().is_empty());
        assert!(client.interrupted_sender_unblocks().unwrap().is_empty());
    }

    #[test]
    fn notification_dismissal_status_publish_forwards_to_core() {
        let path = TempDatabase::new(format!(
            "peppy-mobile-dismissal-status-{}.db",
            uuid::Uuid::new_v4()
        ));
        let vault_id = uuid::Uuid::new_v4().to_string();
        let material = create_vault_material(vault_id.clone(), "test passphrase".into()).unwrap();
        let client = open_native_client(NativeOpenConfig {
            database_path: path.to_string_lossy().into_owned(),
            vault_id,
            device_id: uuid::Uuid::new_v4().to_string(),
            database_key: vec![7; 32],
        })
        .unwrap();
        client
            .unlock(
                material.profile_json,
                material.header_json,
                "test passphrase".into(),
            )
            .unwrap();
        let facts = NativeGatewayHostFacts {
            wifi_connected: true,
            notification_listener_available: true,
            sms_available: true,
            notification_is_silent: false,
            phone_read_available: true,
            notification_mark_read_available: true,
        };

        // No prior status and no computer dismissals: nothing to publish on either platform.
        assert!(
            !client
                .publish_notification_dismissal_status(
                    NativeGatewayPlatform::Android,
                    facts.clone(),
                    1_000,
                )
                .unwrap()
        );
        assert!(
            !client
                .publish_notification_dismissal_status(NativeGatewayPlatform::Ios, facts, 1_000)
                .unwrap()
        );
    }

    #[test]
    fn admitted_operation_does_not_block_capture_and_survives_dispose() {
        use std::sync::mpsc;
        use std::time::Duration;

        let vault_id = uuid::Uuid::new_v4().to_string();
        let material = create_vault_material(vault_id.clone(), "test passphrase".into()).unwrap();
        let path = TempDatabase::new(format!("peppy-mobile-lifetime-{}.db", uuid::Uuid::new_v4()));
        let native = open_native_client(NativeOpenConfig {
            database_path: path.to_string_lossy().into_owned(),
            vault_id,
            device_id: uuid::Uuid::new_v4().to_string(),
            database_key: vec![5; 32],
        })
        .unwrap();
        native
            .unlock(
                material.profile_json,
                material.header_json,
                "test passphrase".into(),
            )
            .unwrap();

        // The paused operation blocks on `release_rx`. Dropping `release_tx`
        // (including during a failed-assertion unwind) also releases it, so a
        // regression fails via the bounded wait below instead of deadlocking.
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let paused = {
            let native = Arc::clone(&native);
            std::thread::spawn(move || {
                with_client(&native.client, |client| {
                    entered_tx.send(()).unwrap();
                    let _ = release_rx.recv();
                    client.list_conversations()
                })
            })
        };
        entered_rx.recv().expect("operation was admitted");

        let (done_tx, done_rx) = mpsc::channel();
        let concurrent = {
            let native = Arc::clone(&native);
            std::thread::spawn(move || {
                let captured = native.capture_incoming(NativeIncomingSms {
                    conversation_id: None,
                    sender_address: "+15550001111".into(),
                    body: "captured while another operation is admitted".into(),
                    provider_message_id: Some("lifetime-capture-1".into()),
                    imported: false,
                });
                let cursor = native.receive_cursor();
                let _ = done_tx.send((captured, cursor));
            })
        };
        let (captured, cursor) = done_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("capture/status must not wait for an admitted operation");
        concurrent.join().unwrap();
        let captured = captured.unwrap();
        assert!(!captured.duplicate);
        assert_eq!(cursor.unwrap(), "0");

        native.dispose().unwrap();
        assert!(matches!(
            native.receive_cursor(),
            Err(MobileBindingsError::Closed)
        ));
        assert!(matches!(
            native.capture_incoming(NativeIncomingSms {
                conversation_id: None,
                sender_address: "+15550001111".into(),
                body: "after dispose".into(),
                provider_message_id: Some("lifetime-capture-2".into()),
                imported: false,
            }),
            Err(MobileBindingsError::Closed)
        ));
        assert!(matches!(native.dispose(), Err(MobileBindingsError::Closed)));

        release_tx.send(()).unwrap();
        let conversations = paused.join().unwrap().unwrap();
        assert!(
            conversations
                .iter()
                .any(|item| item.conversation_id.to_string() == captured.conversation_id)
        );
    }

    fn provider_inbox_row(
        id: &str,
        address: &str,
        body: &str,
        date: i64,
        date_sent: i64,
    ) -> NativeSmsProviderAcquisitionInput {
        NativeSmsProviderAcquisitionInput {
            source: NativeSmsSource {
                source_generation: "install".into(),
                subscription_id: "sim-1".into(),
                provider_message_id: id.into(),
                provider_thread_id: Some("3".into()),
                broadcast_id: None,
            },
            incoming: true,
            sender_address: Some(address.into()),
            recipients: vec![],
            body: body.into(),
            imported: false,
            sent_at_ms: Some(date),
            date_sent_ms: Some(date_sent),
            creator: Some("com.google.android.apps.messaging".into()),
            provider_read: None,
            source_row_fingerprint: format!("fp-{id}-{date}"),
        }
    }

    #[test]
    fn receiver_broadcast_then_provider_row_is_one_message() {
        let path = TempDatabase::new(format!("peppy-sms-c2-{}.db", uuid::Uuid::new_v4()));
        let native = open_at(
            &path,
            &uuid::Uuid::new_v4().to_string(),
            &uuid::Uuid::new_v4().to_string(),
        );
        // Exactly what IncomingCapture.handle sends: no provider source, the SMSC timestamp.
        let smsc = 1_790_879_048_000;
        let broadcast_id = "broadcast:c2".to_string();
        let broadcast = native
            .capture_incoming_timed(
                NativeIncomingSms {
                    conversation_id: None,
                    sender_address: "+15557654321".into(),
                    body: "see you soon".into(),
                    provider_message_id: Some(broadcast_id.clone()),
                    imported: false,
                },
                Some(smsc),
                Some(smsc - 3_600_000 + 400),
            )
            .unwrap();
        // The default SMS app then writes the inbox row: local receipt `date`, SMSC `date_sent`.
        let row = native
            .begin_sms_provider_acquisition(provider_inbox_row(
                "1",
                "+15557654321",
                "see you soon",
                smsc - 3_600_000 + 413,
                smsc,
            ))
            .unwrap();
        let provider = native.complete_sms_acquisition(row.acquisition_id).unwrap();
        assert_eq!(provider.message_id, broadcast.message_id);
        let messages = native.messages(broadcast.conversation_id.clone()).unwrap();
        assert_eq!(messages.len(), 1);
        // The user sees the local receipt time, not the skewed SMSC time.
        assert_eq!(messages[0].sent_at_ms, Some(smsc - 3_600_000 + 400));
    }

    #[test]
    fn provider_row_then_receiver_broadcast_and_redelivery_are_one_message() {
        let path = TempDatabase::new(format!("peppy-sms-c2b-{}.db", uuid::Uuid::new_v4()));
        let native = open_at(
            &path,
            &uuid::Uuid::new_v4().to_string(),
            &uuid::Uuid::new_v4().to_string(),
        );
        let smsc = 1_790_879_048_000;
        let row = native
            .begin_sms_provider_acquisition(provider_inbox_row(
                "8",
                "+1 (415) 555-2671",
                "ok",
                smsc + 900,
                smsc,
            ))
            .unwrap();
        let provider = native.complete_sms_acquisition(row.acquisition_id).unwrap();
        let broadcast = || NativeIncomingSms {
            conversation_id: None,
            sender_address: "+14155552671".into(),
            body: "ok".into(),
            provider_message_id: Some("broadcast:c2b".into()),
            imported: false,
        };
        let first = native
            .capture_incoming_timed(broadcast(), Some(smsc), Some(smsc + 950))
            .unwrap();
        let redelivered = native
            .capture_incoming_timed(broadcast(), Some(smsc), Some(smsc + 2_000))
            .unwrap();
        assert!(first.duplicate && redelivered.duplicate);
        assert_eq!(first.message_id, provider.message_id);
        assert_eq!(redelivered.message_id, provider.message_id);

        // A genuinely repeated identical text is a second broadcast and a second provider row.
        let again = native
            .capture_incoming_timed(
                NativeIncomingSms {
                    provider_message_id: Some("broadcast:c2b-2".into()),
                    ..broadcast()
                },
                Some(smsc + 60_000),
                Some(smsc + 60_500),
            )
            .unwrap();
        assert!(!again.duplicate);
        let second_row = native
            .begin_sms_provider_acquisition(provider_inbox_row(
                "9",
                "+14155552671",
                "ok",
                smsc + 60_400,
                smsc + 60_000,
            ))
            .unwrap();
        let second = native
            .complete_sms_acquisition(second_row.acquisition_id)
            .unwrap();
        assert_eq!(second.message_id, again.message_id);
        assert_eq!(native.messages(provider.conversation_id).unwrap().len(), 2);
    }

    #[test]
    fn retire_producers_rejects_invalid_ids() {
        let path = TempDatabase::new(format!("peppy-retire-{}.db", uuid::Uuid::new_v4()));
        let native = open_at(
            &path,
            &uuid::Uuid::new_v4().to_string(),
            &uuid::Uuid::new_v4().to_string(),
        );
        assert!(matches!(
            native.retire_unattempted_commands_from_producers(vec![
                uuid::Uuid::new_v4().to_string(),
                "invalid".into()
            ]),
            Err(MobileBindingsError::InvalidRequest)
        ));
    }

    #[test]
    fn gateway_send_and_its_provider_row_are_one_message_through_the_bridge() {
        let vault_id = uuid::Uuid::new_v4().to_string();
        let gateway_id = uuid::Uuid::new_v4().to_string();
        let root = TempRoot::new(format!("peppy-sms-c1-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let material = create_vault_material(vault_id.clone(), "test passphrase".into()).unwrap();
        let desktop = open_at(
            &root.join("desktop.db"),
            &vault_id,
            &uuid::Uuid::new_v4().to_string(),
        );
        let gateway = open_at(&root.join("gateway.db"), &vault_id, &gateway_id);
        for client in [&desktop, &gateway] {
            client
                .unlock(
                    material.profile_json.clone(),
                    material.header_json.clone(),
                    "test passphrase".into(),
                )
                .unwrap();
        }
        settle_setup_capability(&desktop, &material.profile_json, "test passphrase");
        let draft = desktop.create_compose_draft(None).unwrap();
        let route =
            serde_json::json!({"gateway_device_id": gateway_id, "subscription_id": "sim-1"})
                .to_string();
        let saved = desktop
            .save_compose_draft(
                draft.draft_id,
                draft.revision,
                NativeComposeDraftUpdate {
                    text: "running late".into(),
                    recipients: vec!["+15551234567".into()],
                    attachment_ids: vec![],
                    route_json: Some(route),
                },
            )
            .unwrap();
        let queued = desktop
            .send_compose_draft(saved.draft_id, saved.revision)
            .unwrap();
        let _ = desktop.pending_outbox_json_batch(10).unwrap();
        let wire = desktop.pending_outbox_json().unwrap().pop().unwrap();
        desktop.ack_outbox(queued.envelope_id).unwrap();
        gateway.ingest_raw(wire.into_bytes(), "1".into()).unwrap();
        gateway.apply_pending(1).unwrap();
        let command = gateway.pending_commands().unwrap().pop().unwrap();
        let permit = gateway
            .begin_send_attempt(command.command_id.clone())
            .unwrap();
        assert_eq!(permit.state, NativePermitState::Permit);
        let sent_message = permit.command.unwrap().message;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        // The platform-written row: Peppy creator, `date` at submission, `date_sent=0`.
        let row = gateway
            .begin_sms_provider_acquisition(NativeSmsProviderAcquisitionInput {
                source: NativeSmsSource {
                    source_generation: "install".into(),
                    subscription_id: "sim-1".into(),
                    provider_message_id: "2".into(),
                    provider_thread_id: Some("4".into()),
                    broadcast_id: None,
                },
                incoming: false,
                sender_address: None,
                recipients: vec!["+15551234567".into()],
                body: "running late".into(),
                imported: false,
                sent_at_ms: Some(now + 250),
                date_sent_ms: Some(0),
                creator: Some("dev.peppy.mobile".into()),
                provider_read: None,
                source_row_fingerprint: "fp-2".into(),
            })
            .unwrap();
        assert_eq!(row.state, NativeSmsAcquisitionState::Complete);
        let captured = gateway
            .complete_sms_acquisition(row.acquisition_id)
            .unwrap();
        assert!(captured.duplicate);
        assert_eq!(captured.message_id, sent_message.message_id);
        assert_eq!(
            gateway
                .messages(sent_message.conversation_id)
                .unwrap()
                .len(),
            1
        );
    }

    fn open_at(path: &std::path::Path, vault_id: &str, device_id: &str) -> Arc<NativeClient> {
        open_native_client(NativeOpenConfig {
            database_path: path.to_string_lossy().into_owned(),
            vault_id: vault_id.into(),
            device_id: device_id.into(),
            database_key: vec![9; 32],
        })
        .unwrap()
    }

    /// Opens a SQLCipher client and captures `count` distinct SMS while locked.
    fn locked_client_with_captures(
        path: &std::path::Path,
        vault_id: &str,
        device_id: &str,
        count: usize,
    ) -> Arc<NativeClient> {
        let client = open_at(path, vault_id, device_id);
        for index in 0..count {
            let captured = client
                .capture_incoming(NativeIncomingSms {
                    conversation_id: None,
                    sender_address: "+15550002222".into(),
                    body: format!("locked capture {index}"),
                    provider_message_id: Some(format!("locked-{index}")),
                    imported: false,
                })
                .unwrap();
            assert!(!captured.duplicate);
        }
        client
    }

    fn envelope_id(wire: &str) -> String {
        serde_json::from_str::<serde_json::Value>(wire).unwrap()["envelope_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    /// Acknowledges only this device's setup capability envelope (`network_records_capability`,
    /// published by unlock) for fixtures whose subject is not device negotiation. Identity is the
    /// authenticated kind of the sealed envelope decrypted with the fixture profile.
    fn settle_setup_capability(client: &NativeClient, profile_json: &str, passphrase: &str) {
        use peppy_crypto::{
            EncryptedEnvelope, KeyProfile, KeyPurpose, decrypt, derive_purpose_key, derive_root_key,
        };

        let profile: KeyProfile = serde_json::from_str(profile_json).unwrap();
        let root = derive_root_key(passphrase, &profile).unwrap();
        let event = derive_purpose_key(&root, &profile, KeyPurpose::Event).unwrap();
        let command = derive_purpose_key(&root, &profile, KeyPurpose::Command).unwrap();
        with_client(&client.client, |core| {
            let setup: Vec<_> = core
                .pending_outbox()?
                .into_iter()
                .filter(|envelope| {
                    if envelope.key_epoch != profile.key_epoch
                        || envelope.vault_id.0 != profile.vault_id
                    {
                        return false;
                    }
                    let key = match envelope.purpose {
                        peppy_client_core::EnvelopePurpose::Event => &event,
                        peppy_client_core::EnvelopePurpose::Command => &command,
                    };
                    let (nonce, ciphertext) = envelope.ciphertext.split_at(24);
                    let encrypted = EncryptedEnvelope {
                        nonce: nonce.try_into().unwrap(),
                        ciphertext: ciphertext.to_vec(),
                    };
                    let Ok(plaintext) = decrypt(key, &envelope.aad_bytes().unwrap(), &encrypted)
                    else {
                        return false;
                    };
                    serde_json::from_slice::<serde_json::Value>(&plaintext)
                        .is_ok_and(|value| value["kind"] == "network_records_capability")
                })
                .collect();
            assert!(
                setup.len() <= 1,
                "expected at most one setup capability envelope: {setup:?}"
            );
            for envelope in setup {
                core.ack_outbox(envelope.envelope_id)?;
            }
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn bounded_outbox_batch_seals_captures_beyond_implicit_unlock_batch() {
        const CAPTURES: usize = MAX_SEAL_BATCH + 44;
        const LIMIT: u64 = 20;
        let vault_id = uuid::Uuid::new_v4().to_string();
        let root = TempRoot::new(format!("peppy-mobile-seal-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let material = create_vault_material(vault_id.clone(), "test passphrase".into()).unwrap();
        let unlock = |client: &NativeClient| {
            client
                .unlock(
                    material.profile_json.clone(),
                    material.header_json.clone(),
                    "test passphrase".into(),
                )
                .unwrap();
        };

        // Locked with nothing sealed: the batch is empty and sealing is a no-op.
        let draining = locked_client_with_captures(
            &root.join("drain.db"),
            &vault_id,
            &uuid::Uuid::new_v4().to_string(),
            CAPTURES,
        );
        assert!(draining.pending_outbox_json_batch(500).unwrap().is_empty());

        // One unlock seals only the implicit batch; limit 0 stays a no-op.
        unlock(&draining);
        assert_eq!(
            draining.pending_outbox_json().unwrap().len(),
            MAX_SEAL_BATCH
        );
        assert!(draining.pending_outbox_json_batch(0).unwrap().is_empty());
        assert_eq!(
            draining.pending_outbox_json().unwrap().len(),
            MAX_SEAL_BATCH
        );
        // The capability occupies one slot of the implicit batch; the captures are counted below.
        settle_setup_capability(&draining, &material.profile_json, "test passphrase");

        // Repeated bounded batches expose every capture without another unlock.
        let mut seen = std::collections::HashMap::new();
        for _ in 0..(CAPTURES / LIMIT as usize + 10) {
            let batch = draining.pending_outbox_json_batch(LIMIT).unwrap();
            if batch.is_empty() {
                break;
            }
            assert!(batch.len() <= LIMIT as usize);
            assert_eq!(draining.pending_outbox_json_batch(LIMIT).unwrap(), batch);
            for wire in batch {
                let id = envelope_id(&wire);
                draining.ack_outbox(id.clone()).unwrap();
                assert!(seen.insert(id, wire).is_none(), "envelope exposed twice");
            }
        }
        assert_eq!(seen.len(), CAPTURES);
        assert!(draining.pending_outbox_json_batch(500).unwrap().is_empty());
        let distinct_wires: std::collections::HashSet<_> = seen.values().collect();
        assert_eq!(distinct_wires.len(), CAPTURES);

        // Sealed rows remain uploadable from a fresh, still-locked handle,
        // byte-identically, and the locked batch seals nothing further.
        let locked_path = root.join("locked.db");
        let device_id = uuid::Uuid::new_v4().to_string();
        let sealed = locked_client_with_captures(&locked_path, &vault_id, &device_id, CAPTURES);
        unlock(&sealed);
        let before = sealed.pending_outbox_json().unwrap();
        assert_eq!(before.len(), MAX_SEAL_BATCH);
        // Dropping the only handle closes the store, so the reopen has no keys.
        sealed.dispose().unwrap();
        drop(sealed);
        let reopened = open_at(&locked_path, &vault_id, &device_id);
        assert!(reopened.pending_outbox_json_batch(0).unwrap().is_empty());
        let first = reopened.pending_outbox_json_batch(500).unwrap();
        assert_eq!(first, before);
        assert_eq!(reopened.pending_outbox_json_batch(500).unwrap(), before);
        assert_eq!(reopened.pending_outbox_json().unwrap(), before);
    }

    #[test]
    fn set_epoch_anchor_is_monotonic_and_pins_the_fingerprint() {
        let root = TempRoot::new(format!("peppy-epoch-anchor-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let client = open_native_client(NativeOpenConfig {
            database_path: root.join("anchor.db").to_string_lossy().into_owned(),
            vault_id: uuid::Uuid::new_v4().to_string(),
            device_id: uuid::Uuid::new_v4().to_string(),
            database_key: vec![7; 32],
        })
        .unwrap();
        let first = "a".repeat(64);
        let other = "b".repeat(64);

        assert!(matches!(
            client.set_epoch_anchor(0, first.clone()),
            Err(MobileBindingsError::InvalidProfile)
        ));
        client.set_epoch_anchor(2, first.clone()).unwrap();
        assert!(matches!(
            client.set_epoch_anchor(1, first.clone()),
            Err(MobileBindingsError::InvalidProfile)
        ));
        assert!(matches!(
            client.set_epoch_anchor(2, other),
            Err(MobileBindingsError::InvalidProfile)
        ));
        client.set_epoch_anchor(2, first).unwrap();
        client.set_epoch_anchor(3, "c".repeat(64)).unwrap();
    }

    #[test]
    fn pending_command_attachment_count_uses_only_the_selected_eligible_payload() {
        let vault_id = uuid::Uuid::new_v4().to_string();
        let desktop_id = uuid::Uuid::new_v4().to_string();
        let gateway_id = uuid::Uuid::new_v4().to_string();
        let root = TempRoot::new(format!("peppy-native-facade-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let desktop_path = root.join("desktop.db");
        let gateway_path = root.join("gateway.db");
        let material = create_vault_material(vault_id.clone(), "test passphrase".into()).unwrap();
        let open = |path: &std::path::Path, device_id: String| {
            open_native_client(NativeOpenConfig {
                database_path: path.to_string_lossy().into_owned(),
                vault_id: vault_id.clone(),
                device_id,
                database_key: vec![3; 32],
            })
            .unwrap()
        };
        let desktop = open(&desktop_path, desktop_id);
        let gateway = open(&gateway_path, gateway_id.clone());
        for client in [&desktop, &gateway] {
            client
                .unlock(
                    material.profile_json.clone(),
                    material.header_json.clone(),
                    "test passphrase".into(),
                )
                .unwrap();
        }
        settle_setup_capability(&desktop, &material.profile_json, "test passphrase");
        // The already-active verified epoch is an idempotent native cutover;
        // an unverified/unlocked higher epoch is rejected by the shared core.
        desktop.activate_verified_epoch(1).unwrap();
        assert!(matches!(
            desktop.activate_verified_epoch(2),
            Err(MobileBindingsError::InvalidProfile)
        ));

        let captured = gateway
            .capture_incoming(NativeIncomingSms {
                conversation_id: None,
                sender_address: "+15557654321".into(),
                body: "captured through native facade".into(),
                provider_message_id: Some("gateway-capture-1".into()),
                imported: false,
            })
            .unwrap();
        assert!(!captured.duplicate);

        let draft = desktop.create_compose_draft(None).unwrap();
        let route = serde_json::json!({
            "gateway_device_id": gateway_id,
            "subscription_id": "test-sim",
        })
        .to_string();
        let saved = desktop
            .save_compose_draft(
                draft.draft_id,
                draft.revision,
                NativeComposeDraftUpdate {
                    text: "gateway permit smoke".into(),
                    recipients: vec!["+15551234567".into()],
                    attachment_ids: vec![],
                    route_json: Some(route),
                },
            )
            .unwrap();
        let queued = desktop
            .send_compose_draft(saved.draft_id, saved.revision)
            .unwrap();
        assert!(desktop.pending_outbox_json_batch(0).unwrap().is_empty());
        assert_eq!(desktop.pending_outbox_json_batch(10_000).unwrap().len(), 1);
        let wire = desktop.pending_outbox_json().unwrap().pop().unwrap();
        desktop.ack_outbox(queued.envelope_id).unwrap();

        assert_eq!(
            gateway
                .ingest_raw(wire.into_bytes(), "1".into())
                .unwrap()
                .state,
            NativeIngestState::Journaled
        );
        gateway.apply_pending(1).unwrap();
        let command = gateway.pending_commands().unwrap().pop().unwrap();

        // A selected pending command must not decode unrelated ledger payloads.
        // These malformed entries also distinguish a selected-payload error from
        // an ineligible command, which must remain NotFound at the native boundary.
        let malformed_pending = uuid::Uuid::new_v4();
        let malformed_historical = uuid::Uuid::new_v4();
        let connection = rusqlite::Connection::open(&gateway_path).unwrap();
        connection
            .execute_batch(
                "PRAGMA key = \"x'0303030303030303030303030303030303030303030303030303030303030303'\"; \
                 PRAGMA cipher_compatibility = 4; PRAGMA cipher_memory_security = ON; \
                 PRAGMA temp_store = MEMORY; PRAGMA foreign_keys = ON; PRAGMA synchronous = FULL;",
            )
            .unwrap();
        let active_epoch: u32 = connection
            .query_row("SELECT v FROM metadata WHERE k='active_epoch'", [], |row| {
                row.get::<_, String>(0)
            })
            .unwrap()
            .parse()
            .unwrap();
        for (command_id, historical) in [(malformed_pending, false), (malformed_historical, true)] {
            connection
                .execute(
                    "INSERT INTO command_ledger(command_id,key_epoch,subscription_id,payload,historical) VALUES(?,?,?,?,?)",
                    rusqlite::params![
                        command_id.to_string(),
                        active_epoch,
                        "test-sim",
                        "not-json",
                        historical
                    ],
                )
                .unwrap();
        }
        drop(connection);
        assert_eq!(
            gateway
                .pending_command_attachment_count(command.command_id.clone())
                .unwrap(),
            0
        );
        assert!(matches!(
            gateway.pending_command_attachment_count(malformed_pending.to_string()),
            Err(MobileBindingsError::Database)
        ));
        assert!(matches!(
            gateway.pending_command_attachment_count(malformed_historical.to_string()),
            Err(MobileBindingsError::NotFound)
        ));
        assert!(matches!(
            gateway.pending_command_attachment_count(uuid::Uuid::new_v4().to_string()),
            Err(MobileBindingsError::NotFound)
        ));
        assert!(matches!(
            gateway.pending_command_attachment_count("not-a-command-id".into()),
            Err(MobileBindingsError::InvalidRequest)
        ));
        let permit = gateway
            .begin_send_attempt(command.command_id.clone())
            .unwrap();
        assert_eq!(permit.state, NativePermitState::Permit);
        assert!(permit.command.is_some());
        assert_eq!(
            gateway
                .record_send_result(command.command_id.clone(), NativeSendResult::Sent)
                .unwrap(),
            "Sent"
        );
        assert_eq!(
            gateway
                .begin_send_attempt(command.command_id)
                .unwrap()
                .state,
            NativePermitState::AlreadyAttempted
        );
    }

    #[test]
    fn conditional_notification_removal_keeps_a_newer_instance() {
        let vault_id = uuid::Uuid::new_v4().to_string();
        let device_id = uuid::Uuid::new_v4().to_string();
        let root = TempRoot::new(format!(
            "peppy-native-notification-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let material = create_vault_material(vault_id.clone(), "test passphrase".into()).unwrap();
        let client = open_at(&root.join("client.db"), &vault_id, &device_id);
        client
            .unlock(
                material.profile_json,
                material.header_json,
                "test passphrase".into(),
            )
            .unwrap();

        let capture = |instance: &str, posted_at: i64| {
            client.capture_notification(NativeNotificationCapture {
                notification_key: "notification-key".into(),
                instance: instance.into(),
                package_name: "test.package".into(),
                app_name: "Test".into(),
                title: "Title".into(),
                text: "Text".into(),
                category: None,
                posted_at,
                dismissible: true,
                mark_read_supported: false,
                app_icon_png_base64: None,
            })
        };
        assert_eq!(
            capture("instance-a", 1).unwrap(),
            NativeNotificationCaptureOutcome::Captured
        );
        assert_eq!(
            capture("instance-b", 2).unwrap(),
            NativeNotificationCaptureOutcome::Duplicate
        );

        client
            .remove_notification_if_current_instance("notification-key".into(), "instance-a".into())
            .unwrap();

        let notifications = client.notification_snapshot().unwrap().notifications;
        assert_eq!(notifications.len(), 1);
        assert_eq!(notifications[0].target.notification_key, "notification-key");
    }
}

uniffi::setup_scaffolding!();
