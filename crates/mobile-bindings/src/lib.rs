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
mod conversions;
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
use conversions::*;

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
pub struct NativeRcsReadEffect {
    pub google_conversation_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum NativeRcsReadAttemptDecision {
    Permit {
        google_conversation_id: String,
        accepted_latest_ids: Vec<String>,
        attempt_token: i64,
    },
    Wait,
    Dropped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeRcsReadOutcome {
    Marked,
    AlreadyRead,
    NotLatest,
    NotLatestFromMe,
    Rejected,
    Busy,
    Unavailable,
    OutcomeUnknown,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeRcsReadMarker {
    pub google_conversation_id: String,
    pub read_through_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeRcsReadMarkerReport {
    pub marked: u32,
    pub more: bool,
    pub accepted: bool,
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

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeReactionJobsReport {
    pub jobs: Vec<NativeReactionJob>,
    pub settled_results: u32,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeGroupNameChangeRefusal {
    Expired,
    GroupUnavailable,
    LinkUnavailable,
    Rejected,
    Busy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeGroupNameChangeOutcome {
    Done,
    NotDone,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeGroupNameChangeJob {
    pub request_id: String,
    pub conversation_id: String,
    pub google_conversation_id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum NativeGroupNameChangeAttemptDecision {
    Proceed {
        job: NativeGroupNameChangeJob,
    },
    Refused {
        reason: NativeGroupNameChangeRefusal,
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
mod draft_sync_error_tests;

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

#[cfg(test)]
mod group_member_change_binding_tests;
#[cfg(test)]
mod group_name_change_binding_tests;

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

    pub fn pending_rcs_read_effects(
        &self,
        now_ms: i64,
        limit: u32,
    ) -> Result<Vec<NativeRcsReadEffect>, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.pending_rcs_read_effects(now_ms, limit)
        })
        .map(|effects| {
            effects
                .into_iter()
                .map(|effect| NativeRcsReadEffect {
                    google_conversation_id: effect.google_conversation_id,
                })
                .collect()
        })
    }

    pub fn begin_rcs_read_attempt(
        &self,
        google_conversation_id: String,
        now_ms: i64,
    ) -> Result<NativeRcsReadAttemptDecision, MobileBindingsError> {
        with_client(&self.client, |client| {
            client.begin_rcs_read_attempt(&google_conversation_id, now_ms)
        })
        .map(native_rcs_read_attempt_decision)
    }

    pub fn finish_rcs_read_attempt(
        &self,
        google_conversation_id: String,
        attempt_token: i64,
        outcome: NativeRcsReadOutcome,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            client.finish_rcs_read_attempt(
                &google_conversation_id,
                attempt_token,
                rcs_read_outcome(outcome),
            )
        })
    }

    pub fn apply_rcs_read_markers(
        &self,
        markers: Vec<NativeRcsReadMarker>,
    ) -> Result<NativeRcsReadMarkerReport, MobileBindingsError> {
        let markers = markers
            .into_iter()
            .map(|marker| peppy_client_core::RcsReadMarker {
                google_conversation_id: marker.google_conversation_id,
                read_through_ms: marker.read_through_ms,
            })
            .collect::<Vec<_>>();
        with_client(&self.client, |client| {
            client.apply_rcs_read_markers(&markers)
        })
        .map(|report| NativeRcsReadMarkerReport {
            marked: report.marked,
            more: report.more,
            accepted: report.accepted,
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

    pub fn set_conversation_nickname(
        &self,
        conversation_id: String,
        nickname: Option<String>,
    ) -> Result<(), MobileBindingsError> {
        let conversation_id = parse_id(&conversation_id)?;
        with_client(&self.client, |client| {
            client.set_conversation_nickname(conversation_id, nickname)
        })
    }

    pub fn publish_group_name_change_capability(
        &self,
        supported: bool,
    ) -> Result<(), MobileBindingsError> {
        with_client(&self.client, |client| {
            client.publish_group_name_change_capability(supported)
        })
    }

    pub fn pending_group_name_change_jobs(
        &self,
    ) -> Result<Vec<NativeGroupNameChangeJob>, MobileBindingsError> {
        with_client(&self.client, Client::pending_group_name_change_jobs)
            .map(|jobs| jobs.into_iter().map(native_group_name_change_job).collect())
    }

    pub fn begin_group_name_change_attempt(
        &self,
        request_id: String,
    ) -> Result<NativeGroupNameChangeAttemptDecision, MobileBindingsError> {
        let request_id = parse_id(&request_id)?;
        with_client(&self.client, |client| {
            client.begin_group_name_change_attempt(request_id)
        })
        .map(|decision| match decision {
            peppy_client_core::GroupNameChangeAttemptDecision::Proceed(job) => {
                NativeGroupNameChangeAttemptDecision::Proceed {
                    job: native_group_name_change_job(job),
                }
            }
            peppy_client_core::GroupNameChangeAttemptDecision::Refused(reason) => {
                NativeGroupNameChangeAttemptDecision::Refused {
                    reason: native_group_name_change_refusal(reason),
                }
            }
            peppy_client_core::GroupNameChangeAttemptDecision::NotPending => {
                NativeGroupNameChangeAttemptDecision::NotPending
            }
        })
    }

    pub fn record_group_name_change_outcome(
        &self,
        request_id: String,
        outcome: NativeGroupNameChangeOutcome,
        reason: Option<NativeGroupNameChangeRefusal>,
    ) -> Result<(), MobileBindingsError> {
        let request_id = parse_id(&request_id)?;
        let outcome = match outcome {
            NativeGroupNameChangeOutcome::Done => peppy_client_core::GroupNameChangeOutcome::Done,
            NativeGroupNameChangeOutcome::NotDone => {
                peppy_client_core::GroupNameChangeOutcome::NotDone
            }
            NativeGroupNameChangeOutcome::Unknown => {
                peppy_client_core::GroupNameChangeOutcome::Unknown
            }
        };
        with_client(&self.client, |client| {
            client.record_group_name_change_outcome(
                request_id,
                outcome,
                reason.map(group_name_change_refusal),
            )
        })
    }

    pub fn settle_interrupted_group_name_change_attempts(&self) -> Result<(), MobileBindingsError> {
        with_client(
            &self.client,
            Client::settle_interrupted_group_name_change_attempts,
        )
    }

    pub fn pending_reaction_jobs_report(
        &self,
    ) -> Result<NativeReactionJobsReport, MobileBindingsError> {
        with_client(&self.client, Client::pending_reaction_jobs_report).map(|report| {
            let jobs = report
                .jobs
                .into_iter()
                .map(|job| NativeReactionJob {
                    request_id: job.request_id.to_string(),
                    message_id: job.message_id.to_string(),
                    conversation_id: job.conversation_id.to_string(),
                    emoji: job.emoji,
                })
                .collect();
            NativeReactionJobsReport {
                jobs,
                settled_results: report.settled_results,
            }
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
mod tests;

uniffi::setup_scaffolding!();
