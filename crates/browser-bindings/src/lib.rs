//! Narrow, host-neutral JSON boundary for the browser's single Rust core owner.
//!
//! This crate neither fetches nor persists browser data. The SharedWorker supplies a controlled
//! filesystem and must checkpoint it before acknowledging mutating calls.
use compose_commands::compose_failure;
use peppy_client_core::{
    AttachmentId, Client, ClientConfig, ConversationFolder, ConversationId, DatabaseKey, DeviceId,
    DraftId, Error as CoreError, MessageId, NotificationPreferences, VaultId,
};
use peppy_crypto::{KeyProfile, VaultCheckHeader};
use peppy_desktop_api::{
    self as dto, GatewayView,
    compose::{self, ComposeError, DiscardDraftInput, DraftInput},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json, value::RawValue};
use std::{
    collections::{HashMap, HashSet},
    path::{Component, Path, PathBuf},
    str::FromStr,
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

mod identity_session;
pub mod local_identity;
mod newenrollment;
mod origin;
mod parse;

mod attachment_retention;
#[cfg(any(target_os = "emscripten", test))]
mod browser_plugin_archives;
mod compose_commands;
mod contacts;
mod context;
mod conversation;
mod history_search;
mod media;
mod notifications;
mod rcs_receive;
#[cfg(test)]
mod rcs_receive_tests;
mod reactions;
mod search_history;
mod snapshot;
mod sync;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;
mod typing;

const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;
const HISTORY_PAGE_SIZE: usize = 50;

#[derive(Deserialize)]
struct Request<'a> {
    command: String,
    #[serde(default, borrow)]
    args: Option<&'a RawValue>,
}

#[cfg(test)]
struct SecretBytes(Zeroizing<Vec<u8>>);

#[cfg(test)]
impl<'de> Deserialize<'de> for SecretBytes {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Vec::<u8>::deserialize(deserializer).map(|value| Self(Zeroizing::new(value)))
    }
}

struct SecretString(Zeroizing<String>);

impl<'de> Deserialize<'de> for SecretString {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(|value| Self(Zeroizing::new(value)))
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Failure {
    code: &'static str,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    current_revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    conversation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    draft_id: Option<String>,
}

impl Failure {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            current_revision: None,
            conversation_id: None,
            draft_id: None,
        }
    }
}

fn response(value: Result<Value, Failure>) -> String {
    match value {
        Ok(value) => json!({"ok": true, "value": value}),
        Err(error) => json!({"ok": false, "error": error}),
    }
    .to_string()
}

pub(crate) fn invalid() -> Failure {
    Failure::new("invalid-request", "The request is invalid.")
}

/// Whether `conversation_id` names a network conversation, which the browser shows read-only. An
/// id that does not parse names no conversation.
fn is_network_conversation(client: &Client, conversation_id: &str) -> Result<bool, Failure> {
    let Ok(id) = ConversationId::from_str(conversation_id) else {
        return Ok(false);
    };
    client.network_conversation_exists(id).map_err(core)
}

pub(crate) fn unavailable() -> Failure {
    Failure::new("credentials-required", "Open a local vault first.")
}
pub(crate) fn core(error: CoreError) -> Failure {
    match error {
        CoreError::WrongDatabaseKey => Failure::new(
            "database-key-mismatch",
            "The protected database key does not open the local database. Nothing was reset.",
        ),
        CoreError::WrongPassphrase | CoreError::InvalidPassphrase => Failure::new(
            "unlock-failed",
            "The passphrase did not unlock this vault. No local data was changed.",
        ),
        CoreError::IdentityMismatch => Failure::new(
            "credential-mismatch",
            "The local database belongs to a different vault or device. Nothing was reset.",
        ),
        CoreError::KeysUnavailable => Failure::new("locked", "Unlock sync before this operation."),
        CoreError::SnapshotTooLarge => Failure::new(
            "snapshot-too-large",
            "This snapshot exceeds what this build can import.",
        ),
        CoreError::NotFound => {
            Failure::new("not-found", "The requested stored item was not found.")
        }
        CoreError::SendAgainNotAllowed => {
            Failure::new("invalid-request", "This message cannot be sent again.")
        }
        CoreError::AlreadySentAgain => {
            Failure::new("already-sent-again", "This message was already sent again.")
        }
        CoreError::SendAgainAttachmentsUnavailable => Failure::new(
            "attachments-unavailable",
            "The attachments for this message are not available on this device.",
        ),
        CoreError::StaleDraft { current_revision } => Failure {
            code: "stale-draft",
            message: "The draft changed elsewhere.".into(),
            current_revision: Some(current_revision.to_string()),
            conversation_id: None,
            draft_id: None,
        },
        CoreError::DraftClearedBySend { current_revision } => Failure {
            code: "draft-cleared-by-send",
            message: "The draft was cleared by a completed send.".into(),
            current_revision: Some(current_revision.to_string()),
            conversation_id: None,
            draft_id: None,
        },
        CoreError::DraftMoved {
            draft_id,
            conversation_id,
            current_revision,
        } => Failure {
            code: "draft-moved",
            message: "The draft moved to another conversation.".into(),
            current_revision: Some(current_revision.to_string()),
            conversation_id: Some(conversation_id.to_string()),
            draft_id: Some(draft_id.to_string()),
        },
        CoreError::DraftNotDiscardable => Failure::new(
            "draft-not-discardable",
            "Only an empty recipientless draft can be deleted.",
        ),
        CoreError::RecipientlessDraftExists => Failure::new(
            "recipientless-draft-exists",
            "A recipientless draft already exists.",
        ),
        CoreError::DraftMergeOverflow => Failure::new(
            "draft-merge-overflow",
            "Combining these drafts would exceed a compose limit.",
        ),
        CoreError::DraftNotSynced => Failure::new(
            "draft-not-synced",
            "This draft could not be synced. Try sending again.",
        ),
        CoreError::InvalidMedia => Failure::new(
            "attachment-invalid",
            "The attachment could not be verified.",
        ),
        CoreError::AttachmentRemovedByStoragePolicy => Failure::new(
            "attachment-removed-by-storage-policy",
            "The hosted attachment is no longer available.",
        ),
        CoreError::RecoveryPending => Failure::new(
            "update-in-progress",
            "Peppy is updating your messages. Try again when it finishes.",
        ),
        _ => Failure::new("core", "The local core rejected the operation."),
    }
}

/// A single browser-core owner. `root` is selected by the host, never by RPC input.
pub struct BrowserCore {
    root: PathBuf,
    client: Option<Client>,
    device_id: Option<DeviceId>,
    context: HostContext,
    gateways_known: bool,
    trusted_origin: Option<String>,
    identity_session: Option<identity_session::IdentitySession>,
    pending_owner_promotion: Option<identity_session::PendingOwnerPromotion>,
    enrollment: Option<peppy_hosted_client::newenrollment::EnrollmentClient>,
    mcp_enrollment: Option<peppy_hosted_client::newenrollment::EnrollmentClient>,
    prepared_enrollment_identity:
        Option<peppy_hosted_client::newenrollment::NativeEnrollmentIdentity>,
    hosted_provisioning: Option<peppy_hosted_client::HostedProvisioning>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HostContext {
    connection: Option<String>,
    origin: Option<String>,
    device_role: Option<String>,
    #[serde(skip)]
    owner_promotion_supported: bool,
    gateways: Option<Vec<GatewayView>>,
    #[serde(skip)]
    revoked_device_ids: std::collections::HashSet<String>,
    #[serde(skip)]
    rcs_roster_validated: bool,
    /// Non-revoked device ids from the verified roster; set only by the worker context path.
    #[serde(skip)]
    rcs_live_roster: Vec<DeviceId>,
    /// Gateway ids derived only from the verified server context.
    #[serde(skip)]
    verified_gateways: Vec<DeviceId>,
    /// Verified gateways whose presence is online; set only by the worker context path.
    #[serde(skip)]
    verified_online_gateways: Vec<DeviceId>,
    /// Set only by the worker context path; never deserialized from renderer host context.
    #[serde(skip)]
    outbox_rejected: bool,
    #[serde(skip)]
    snapshot_too_large: bool,
    /// Set only by the worker's last committed server pull; never deserialized from renderer context.
    #[serde(skip)]
    sync_current: bool,
}

fn connection_snapshot(context: &HostContext) -> (&'static str, Option<&'static str>) {
    match context.connection.as_deref() {
        Some("connected") if context.snapshot_too_large => {
            ("connected", Some("snapshot-too-large"))
        }
        Some("connected") if context.outbox_rejected => ("connected", Some("outbox-rejected")),
        Some("connected") => ("connected", None),
        Some("offline") => ("offline", Some("offline")),
        Some("revoked") => ("error", Some("revoked")),
        Some("key-mismatch") => ("error", Some("key-mismatch")),
        Some("error") => ("error", None),
        _ => ("offline", Some("connecting")),
    }
}

impl BrowserCore {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            client: None,
            device_id: None,
            context: HostContext::default(),
            gateways_known: false,
            trusted_origin: None,
            identity_session: None,
            pending_owner_promotion: None,
            enrollment: None,
            mcp_enrollment: None,
            prepared_enrollment_identity: None,
            hosted_provisioning: None,
        }
    }

    /// Dispatches one JSON request. Errors are always sanitized envelope values.
    pub fn dispatch(&mut self, request: &str) -> String {
        if request.len() > MAX_REQUEST_BYTES {
            return response(Err(Failure::new(
                "request-too-large",
                "The request is too large.",
            )));
        }
        let request: Request<'_> = match serde_json::from_str(request) {
            Ok(value) => value,
            Err(_) => return response(Err(invalid())),
        };
        response(self.call(&request.command, request.args))
    }

    fn client(&self) -> Result<&Client, Failure> {
        self.client.as_ref().ok_or_else(unavailable)
    }
    fn call(&mut self, command: &str, raw_args: Option<&RawValue>) -> Result<Value, Failure> {
        match command {
            #[cfg(any(target_os = "emscripten", test))]
            "_worker_store_plugin_archive" => self.store_plugin_archive(args_value(raw_args)?),
            #[cfg(any(target_os = "emscripten", test))]
            "_worker_open_plugin_archive" => self.open_plugin_archive(args_value(raw_args)?),
            "_worker_initialize"
            | "_worker_enroll_identity"
            | "_worker_unlock_identity"
            | "_worker_checkpoint_identity"
            | "_worker_identity_metadata"
            | "_worker_transport_token"
            | "_worker_prepare_owner_promotion"
            | "_worker_verify_owner_promotion_response"
            | "_worker_commit_owner_promotion"
            | "_worker_abort_owner_promotion"
            | "_worker_rotate_identity" => {
                self.identity_command(command, raw_args.ok_or_else(invalid)?)
            }
            "_worker_enrollment_generate_secret"
            | "_worker_enrollment_gateway_presence"
            | "_worker_enrollment_new"
            | "_worker_enrollment_new_owner_from_identity"
            | "_worker_enrollment_checkpoint"
            | "_worker_enrollment_create_owner"
            | "_worker_enrollment_parse_vault_invite_link"
            | "_worker_enrollment_begin_vault_request"
            | "_worker_enrollment_accept_vault_request_created"
            | "_worker_enrollment_vault_request_header"
            | "_worker_enrollment_parse_vault_request_status"
            | "_worker_enrollment_create_vault"
            | "_worker_enrollment_clear_vault_request"
            | "_worker_enrollment_pending_vault_request"
            | "_worker_enrollment_manual_challenge"
            | "_worker_enrollment_complete_manual_challenge"
            | "_worker_enrollment_finish_owner"
            | "_worker_enrollment_finish_manual"
            | "_worker_enrollment_create_phone_invitation"
            | "_worker_enrollment_consume_created_phone_invitation"
            | "_worker_enrollment_get_phone_qr"
            | "_worker_enrollment_claim_phone_invitation"
            | "_worker_enrollment_consume_phone_claim"
            | "_worker_enrollment_phone_status"
            | "_worker_enrollment_approve_phone_invitation"
            | "_worker_enrollment_confirm_phone_invitation"
            | "_worker_enrollment_begin_computer_claimant"
            | "_worker_enrollment_computer_status_request"
            | "_worker_enrollment_computer_claimant_view"
            | "_worker_enrollment_computer_awaiting_owner_view"
            | "_worker_enrollment_confirm_computer"
            | "_worker_enrollment_finish_computer"
            | "_worker_enrollment_cancel_computer_claimant"
            | "_worker_mcp_owner_create"
            | "_worker_mcp_owner_created"
            | "_worker_mcp_owner_approve"
            | "_worker_mcp_owner_begin" => {
                self.new_enrollment_command(command, raw_args.ok_or_else(invalid)?)
            }
            "_worker_enrollment_prepare_hosted_owner"
            | "_worker_enrollment_accept_hosted_grant"
            | "_worker_enrollment_finish_hosted_owner" => {
                self.new_enrollment_command(command, raw_args.ok_or_else(invalid)?)
            }
            #[cfg(test)]
            "open" => self.open(args_value(raw_args)?),
            "close" => {
                self.client = None;
                self.device_id = None;
                self.identity_session = None;
                self.pending_owner_promotion = None;
                self.enrollment = None;
                self.mcp_enrollment = None;
                self.hosted_provisioning = None;
                self.context = HostContext::default();
                self.gateways_known = false;
                Ok(json!({}))
            }
            #[cfg(test)]
            "unlock" => self.unlock(args_value(raw_args)?),
            "_worker_apply_server_context" => self.context_command(command, args_value(raw_args)?),
            "set_host_context" => self.set_host_context(args_value(raw_args)?),
            "snapshot" => {
                let mut snapshot = self.snapshot(args_value(raw_args)?)?;
                snapshot["localOwnerMetadataPending"] = json!(
                    self.context.device_role.as_deref() == Some("owner")
                        && self
                            .identity_session
                            .as_ref()
                            .is_some_and(|session| !session.is_owner())
                );
                Ok(snapshot)
            }
            "load_history" => self.load_history(args_value(raw_args)?),
            "search_local" => self.search_local(args_value(raw_args)?),
            "advance_search_index" => self.advance_search_index(args_value(raw_args)?),
            "load_message_window" => self.load_message_window(args_value(raw_args)?),
            "retry_rcs_media_download" => self.retry_rcs_media_download(args_value(raw_args)?),
            "save_draft" => self.save_draft(args_value(raw_args)?),
            "discard_draft" => self.discard_draft(args_value(raw_args)?),
            "begin_compose_intent" => {
                let input = serde_json::from_value(args_value(raw_args)?).map_err(|_| invalid())?;
                let view = compose::begin_compose_intent(self.client()?, &input)
                    .map_err(compose_failure)?;
                serde_json::to_value(view).map_err(|_| core(CoreError::Database))
            }
            "end_compose_intent" => {
                let input: compose::EndComposeIntentInput =
                    serde_json::from_value(args_value(raw_args)?).map_err(|_| invalid())?;
                parse_revision(&input.expected_revision)?;
                let view =
                    compose::end_compose_intent(self.client()?, &input).map_err(compose_failure)?;
                serde_json::to_value(view).map_err(|_| core(CoreError::Database))
            }
            "request_group_member_change" => {
                let input: dto::group_member_change::GroupMemberChangeInput =
                    serde_json::from_value(args_value(raw_args)?).map_err(|_| invalid())?;
                let conversation =
                    ConversationId::from_str(&input.conversation_id).map_err(|_| invalid())?;
                if peppy_client_core::GroupMemberChangeAction::from_wire(&input.action).is_none() {
                    return Err(invalid());
                }
                if !self.member_change_gateway_available(conversation)? {
                    return Ok(json!({"accepted": false, "reason": "group_unavailable"}));
                }
                let view =
                    dto::group_member_change::request_group_member_change(self.client()?, &input)
                        .map_err(compose_failure)?;
                serde_json::to_value(view).map_err(|_| core(CoreError::Database))
            }
            "dismiss_group_member_change" => {
                let args = args_value(raw_args)?;
                let request_id = args
                    .get("requestId")
                    .and_then(Value::as_str)
                    .ok_or_else(invalid)?;
                dto::group_member_change::dismiss_group_member_change(self.client()?, request_id)
                    .map_err(compose_failure)?;
                Ok(json!({}))
            }
            "request_group_name_change" => {
                let input: dto::group_name_change::GroupNameChangeInput =
                    serde_json::from_value(args_value(raw_args)?).map_err(|_| invalid())?;
                let conversation =
                    ConversationId::from_str(&input.conversation_id).map_err(|_| invalid())?;
                if self.name_change_gateway_available(conversation)? == Some(false) {
                    return Ok(json!({"accepted": false, "reason": "link_unavailable"}));
                }
                let view =
                    dto::group_name_change::request_group_name_change(self.client()?, &input)
                        .map_err(compose_failure)?;
                serde_json::to_value(view).map_err(|_| core(CoreError::Database))
            }
            "dismiss_group_name_change" => {
                let args = args_value(raw_args)?;
                let request_id = args
                    .get("requestId")
                    .and_then(Value::as_str)
                    .ok_or_else(invalid)?;
                dto::group_name_change::dismiss_group_name_change(self.client()?, request_id)
                    .map_err(compose_failure)?;
                Ok(json!({}))
            }
            "send_draft" => self.send_draft(args_value(raw_args)?),
            "send_again" => self.send_again(args_value(raw_args)?),
            "resolve_draft_conflict"
            | "acknowledge_draft_notice"
            | "_worker_draft_sync_supported"
            | "_worker_draft_sync_cursor"
            | "_worker_draft_review_scan_candidates"
            | "_worker_draft_finish_review_scan"
            | "_worker_draft_apply_changes"
            | "_worker_draft_bootstrap_required"
            | "_worker_draft_attachment_ids"
            | "_worker_draft_finish_bootstrap"
            | "_worker_draft_pending_uploads"
            | "_worker_draft_pending_pushes"
            | "_worker_draft_mark_push_attempt"
            | "_worker_draft_record_push"
            | "_worker_draft_pending_discards"
            | "_worker_draft_record_discard"
            | "_worker_draft_attachment_transfer_failure"
            | "_worker_draft_attachment_transfer_clear"
            | "_worker_draft_begin_send"
            | "_worker_draft_prepare_send"
            | "_worker_draft_abort_send_intent"
            | "_worker_draft_send_accepted" => {
                self.draft_sync_command(command, args_value(raw_args)?)
            }
            "mark_seen" => self.mark_seen(args_value(raw_args)?),
            "react_to_message" | "dismiss_reaction_request" => {
                self.reactions_command(command, args_value(raw_args)?)
            }
            "unread_message_batches" => self.unread_message_batches(args_value(raw_args)?),
            "mark_read_batch" => self.mark_read_batch(args_value(raw_args)?),
            _ if attachment_retention::handles(command) => {
                self.attachment_retention_command(command, args_value(raw_args)?)
            }
            _ if search_history::handles(command) => {
                self.search_history_command(command, args_value(raw_args)?)
            }
            _ if conversation::handles(command) => {
                self.conversation_command(command, args_value(raw_args)?)
            }
            _ if media::handles(command) => self.media_command(command, args_value(raw_args)?),
            _ if contacts::handles(command) => {
                self.contacts_command(command, args_value(raw_args)?)
            }
            _ if sync::handles(command) => self.sync_command(command, args_value(raw_args)?),
            _ if notifications::handles(command) => {
                self.notifications_command(command, args_value(raw_args)?)
            }
            _ if typing::handles(command) => self.typing_command(command, args_value(raw_args)?),
            _ => Err(unknown_command()),
        }
    }

    #[cfg(test)]
    fn open(&mut self, args: Value) -> Result<Value, Failure> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Open {
            vault_id: String,
            device_id: String,
            database_key: SecretBytes,
            origin: String,
            device_role: String,
        }
        let input: Open = serde_json::from_value(args).map_err(|_| invalid())?;
        if self.client.is_some() {
            return Err(Failure::new(
                "already-open",
                "Close the local vault before opening it again.",
            ));
        }
        let vault = VaultId(Uuid::parse_str(&input.vault_id).map_err(|_| invalid())?);
        let device = DeviceId(Uuid::parse_str(&input.device_id).map_err(|_| invalid())?);
        let origin = canonical_origin(&input.origin)?;
        if !matches!(input.device_role.as_str(), "owner" | "device" | "gateway") {
            return Err(invalid());
        }
        let key = DatabaseKey::new(&input.database_key.0).map_err(core);
        let client = Client::open(
            ClientConfig {
                database_path: self.root.join("client.db"),
                vault_id: vault,
                device_id: device,
            },
            key?,
        )
        .map_err(core)?;
        self.context.origin = Some(origin);
        self.context.device_role = Some(input.device_role);
        self.device_id = Some(device);
        self.client = Some(client);
        Ok(json!({"vaultId": input.vault_id, "deviceId": input.device_id, "locked": true}))
    }

    #[cfg(test)]
    fn unlock(&mut self, args: Value) -> Result<Value, Failure> {
        #[derive(Deserialize)]
        struct Unlock {
            profile: KeyProfile,
            header: VaultCheckHeader,
            passphrase: SecretString,
        }
        let input: Unlock = serde_json::from_value(args).map_err(|_| invalid())?;
        let result = self
            .client()?
            .unlock(&input.profile, &input.header, &input.passphrase.0)
            .map_err(core);
        result.map(|_| json!({}))
    }
    fn set_host_context(&mut self, args: Value) -> Result<Value, Failure> {
        let update: HostContext = serde_json::from_value(args).map_err(|_| invalid())?;
        if let Some(connection) = update.connection {
            if !matches!(
                connection.as_str(),
                "connected" | "offline" | "revoked" | "key-mismatch" | "error"
            ) {
                return Err(invalid());
            }
            self.context.connection = Some(connection);
        }
        if let Some(origin) = update.origin {
            let origin = canonical_origin(&origin)?;
            if self
                .context
                .origin
                .as_deref()
                .is_some_and(|bound| bound != origin)
            {
                return Err(invalid());
            }
            self.context.origin = Some(origin);
        }
        if let Some(role) = update.device_role {
            if !matches!(role.as_str(), "owner" | "device" | "gateway")
                || self
                    .context
                    .device_role
                    .as_deref()
                    .is_some_and(|bound| bound != role)
            {
                return Err(invalid());
            }
            self.context.device_role = Some(role);
        }
        if let Some(gateways) = update.gateways {
            self.context.gateways = Some(gateways);
            self.gateways_known = true;
        }
        Ok(json!({}))
    }

    pub(crate) fn safe_worker_file(&self, name: &str) -> Result<PathBuf, Failure> {
        let path = Path::new(name);
        if path
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
        {
            return Err(invalid());
        }
        let path = self.root.join("worker-input").join(path);
        if !path.is_file() {
            return Err(Failure::new(
                "attachment-local",
                "The selected file could not be read.",
            ));
        }
        Ok(path)
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .unwrap_or(i64::MAX)
}

fn args_value(raw: Option<&RawValue>) -> Result<Value, Failure> {
    raw.map_or(Ok(Value::Null), |raw| {
        serde_json::from_str(raw.get()).map_err(|_| invalid())
    })
}
fn no_args(args: Value) -> Result<(), Failure> {
    match args {
        Value::Null => Ok(()),
        Value::Object(values) if values.is_empty() => Ok(()),
        _ => Err(invalid()),
    }
}
pub(crate) fn attachment_id(args: &Value) -> Result<AttachmentId, Failure> {
    AttachmentId::from_str(
        args.get("id")
            .or_else(|| args.get("attachmentId"))
            .and_then(Value::as_str)
            .ok_or_else(invalid)?,
    )
    .map_err(|_| invalid())
}

fn canonical_origin(input: &str) -> Result<String, Failure> {
    origin::canonical_origin(input).map_err(|_| invalid())
}

fn parse_revision(input: &str) -> Result<u64, Failure> {
    parse::canonical_u64(input)
}

fn unknown_command() -> Failure {
    Failure::new(
        "unknown-command",
        "This command is not available from the browser core.",
    )
}

static CABI_CORE: OnceLock<Mutex<BrowserCore>> = OnceLock::new();

fn cabi_error() -> String {
    response(Err(invalid()))
}

fn poisoned_core() -> String {
    response(Err(Failure::new(
        "core-poisoned",
        "The local core must be reopened from its last checkpoint.",
    )))
}

fn dispatch_to_owner(owner: &Mutex<BrowserCore>, request: &str) -> String {
    owner
        .lock()
        .map_or_else(|_| poisoned_core(), |mut core| core.dispatch(request))
}

/// Allocates a request buffer; release it with `peppy_browser_free_request` using this length.
#[unsafe(no_mangle)]
pub extern "C" fn peppy_browser_alloc(length: usize) -> *mut u8 {
    if length > MAX_REQUEST_BYTES {
        return std::ptr::null_mut();
    }
    let mut bytes = vec![0; length];
    let pointer = bytes.as_mut_ptr();
    std::mem::forget(bytes);
    pointer
}

/// Dispatches one request and returns an owned NUL-terminated UTF-8 response.
///
/// # Safety
/// `request` must point to a readable allocation containing exactly `length` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn peppy_browser_dispatch(request: *const u8, length: usize) -> *mut u8 {
    let result = std::panic::catch_unwind(|| {
        if request.is_null() || length > MAX_REQUEST_BYTES {
            return cabi_error();
        }
        // SAFETY: the C ABI requires a readable `length`-byte request buffer.
        let bytes = unsafe { std::slice::from_raw_parts(request, length) };
        let request = std::str::from_utf8(bytes).unwrap_or("");
        let owner = CABI_CORE.get_or_init(|| Mutex::new(BrowserCore::new(PathBuf::from("/peppy"))));
        dispatch_to_owner(owner, request)
    })
    .unwrap_or_else(|_| poisoned_core());
    std::ffi::CString::new(result)
        .map_or(std::ptr::null_mut(), std::ffi::CString::into_raw)
        .cast()
}

/// Zeroizes and releases a request buffer returned by `peppy_browser_alloc`.
///
/// # Safety
/// `request` must be returned by `peppy_browser_alloc` and `length` must be the allocated size.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn peppy_browser_free_request(request: *mut u8, length: usize) {
    if request.is_null() || length > MAX_REQUEST_BYTES {
        return;
    }
    // SAFETY: allocation and capacity are established by `peppy_browser_alloc`.
    let mut bytes = unsafe { Vec::from_raw_parts(request, length, length) };
    bytes.zeroize();
}

/// Releases a response returned by `peppy_browser_dispatch`.
///
/// # Safety
/// `response` must be a pointer returned by `peppy_browser_dispatch` and not previously freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn peppy_browser_free_response(response: *mut u8) {
    if !response.is_null() {
        // SAFETY: this accepts only the pointer returned by `CString::into_raw`.
        let mut bytes =
            unsafe { std::ffi::CString::from_raw(response.cast()) }.into_bytes_with_nul();
        bytes.zeroize();
    }
}

#[cfg(test)]
mod network_tests;
