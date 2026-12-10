//! Narrow, host-neutral JSON boundary for the browser's single Rust core owner.
//!
//! This crate neither fetches nor persists browser data. The SharedWorker supplies a controlled
//! filesystem and must checkpoint it before acknowledging mutating calls.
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

mod attachment_retention;
#[cfg(any(target_os = "emscripten", test))]
mod browser_plugin_archives;
mod contacts;
mod context;
mod conversation;
mod media;
mod notifications;
mod rcs_receive;
#[cfg(test)]
mod rcs_receive_tests;
mod reactions;
mod search_history;
mod sync;
#[cfg(test)]
mod test_support;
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

fn window_conversation_id(request: &peppy_client_core::MessageWindowRequest) -> &str {
    use peppy_client_core::MessageWindowRequest;
    match request {
        MessageWindowRequest::Around {
            conversation_id, ..
        }
        | MessageWindowRequest::Older {
            conversation_id, ..
        }
        | MessageWindowRequest::Newer {
            conversation_id, ..
        }
        | MessageWindowRequest::Refresh {
            conversation_id, ..
        } => conversation_id,
    }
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

struct SingleConversationResolution {
    active_id: ConversationId,
    view: dto::ConversationView,
    draft: Option<peppy_client_core::ComposeDraft>,
    is_existing: bool,
    redirect: Option<dto::RequestedRedirect>,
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
            "snapshot" => self.snapshot(args_value(raw_args)?),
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
    fn member_change_gateway_available(
        &self,
        conversation: ConversationId,
    ) -> Result<bool, Failure> {
        let owner = self
            .client()?
            .group_member_change_owner(conversation)
            .map_err(core)?;
        Ok(self.context.rcs_roster_validated
            && owner.is_some_and(|owner| self.context.verified_gateways.contains(&owner)))
    }

    #[allow(clippy::too_many_arguments)]
    fn project_carrier_conversation_view(
        &self,
        client: &Client,
        row: peppy_client_core::ConversationProjectionRow,
        draft: Option<(&peppy_client_core::ComposeDraft, bool)>,
        load_messages: bool,
        history_from_message_id: Option<MessageId>,
        bounded_history: bool,
        revoked: &HashSet<String>,
    ) -> Result<dto::ConversationView, Failure> {
        let reaction_gateways = self.context.gateways.as_deref().unwrap_or_default();
        let conversation = &row.summary;
        let draft_ref = draft.map(|(draft, _)| draft);
        let compose_intent = draft.is_some_and(|(_, is_new)| is_new);
        let reactions = peppy_desktop_api::reactions::conversation_reactions(
            conversation,
            reaction_gateways,
            draft_ref.and_then(|draft| draft.route.as_ref()),
        );
        let draft_only = compose_intent && row.latest.is_none();
        let name = row
            .latest
            .as_ref()
            .map(latest_counterpart)
            .or_else(|| draft_ref.map(|draft| draft.recipients.join(", ")))
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "Conversation".into());
        let preview = row
            .latest
            .as_ref()
            .map(|message| {
                if message.body.is_empty() && message.has_attachments {
                    "Attachment".into()
                } else {
                    message.body.clone()
                }
            })
            .unwrap_or_default();
        let (messages, has_older_messages) = if load_messages {
            let (messages, has_more) = load_carrier_history(
                client,
                conversation.conversation_id,
                history_from_message_id,
                bounded_history,
                revoked,
            )?;
            (messages, Some(has_more))
        } else {
            (Vec::new(), None)
        };
        let mut group =
            dto::conversation_group_view(client, conversation.conversation_id).map_err(core)?;
        if let Some(group) = &mut group {
            group.can_change_members = group.can_change_members
                && self.member_change_gateway_available(conversation.conversation_id)?;
        }
        Ok(dto::ConversationView {
            source: None,
            id: conversation.conversation_id.to_string(),
            name,
            preview,
            unread: conversation.unread_count,
            messages,
            has_older_messages,
            participants: row.mms_recipients,
            recipientless_draft: false,
            draft_only,
            compose_intent,
            pinned: conversation.pinned,
            folder: conversation.folder,
            folder_reason: conversation.folder_reason,
            unblock: conversation.unblock,
            can_unblock: conversation.can_unblock,
            rcs_encryption: row
                .rcs_metadata
                .as_ref()
                .and_then(|item| item.rcs_encryption),
            rcs_history_gap: row
                .rcs_metadata
                .as_ref()
                .is_some_and(|item| item.rcs_history_gap),
            group,
            reaction_support: Some(reactions.support),
            reaction_gateway_id: reactions.gateway_id,
        })
    }

    fn resolve_single_conversation(
        &self,
        client: &Client,
        requested_id: ConversationId,
        metadata_only: bool,
        history_from_message_id: Option<MessageId>,
        revoked: &HashSet<String>,
    ) -> Result<SingleConversationResolution, Failure> {
        if let Some(row) = client
            .single_conversation_projection(requested_id)
            .map_err(core)?
        {
            let draft_entry = client
                .compose_draft_for_conversation(requested_id)
                .map_err(core)?;
            let view = self.project_carrier_conversation_view(
                client,
                row,
                draft_entry.as_ref().map(|(draft, is_new)| (draft, *is_new)),
                !metadata_only,
                history_from_message_id,
                true,
                revoked,
            )?;
            return Ok(SingleConversationResolution {
                active_id: requested_id,
                view,
                draft: draft_entry.map(|(draft, _)| draft),
                is_existing: true,
                redirect: None,
            });
        }
        if let Some(mut view) =
            dto::networks::network_conversation(client, requested_id).map_err(core)?
        {
            if !metadata_only {
                populate_active_network_messages(client, requested_id, &mut view)?;
            }
            let draft = client
                .compose_draft_for_conversation(requested_id)
                .map_err(core)?
                .map(|(draft, _)| draft);
            return Ok(SingleConversationResolution {
                active_id: requested_id,
                view,
                draft,
                is_existing: false,
                redirect: None,
            });
        }
        if let Some(target_id) = client.conversation_redirect(requested_id).map_err(core)? {
            let redirect = || {
                Some(dto::RequestedRedirect {
                    from: requested_id.to_string(),
                    to: target_id.to_string(),
                })
            };
            if let Some(row) = client
                .single_conversation_projection(target_id)
                .map_err(core)?
            {
                let draft_entry = client
                    .compose_draft_for_conversation(target_id)
                    .map_err(core)?;
                let view = self.project_carrier_conversation_view(
                    client,
                    row,
                    draft_entry.as_ref().map(|(draft, is_new)| (draft, *is_new)),
                    !metadata_only,
                    history_from_message_id,
                    true,
                    revoked,
                )?;
                return Ok(SingleConversationResolution {
                    active_id: target_id,
                    view,
                    draft: draft_entry.map(|(draft, _)| draft),
                    is_existing: true,
                    redirect: redirect(),
                });
            }
            if let Some(mut view) =
                dto::networks::network_conversation(client, target_id).map_err(core)?
            {
                if !metadata_only {
                    populate_active_network_messages(client, target_id, &mut view)?;
                }
                let draft = client
                    .compose_draft_for_conversation(target_id)
                    .map_err(core)?
                    .map(|(draft, _)| draft);
                return Ok(SingleConversationResolution {
                    active_id: target_id,
                    view,
                    draft,
                    is_existing: false,
                    redirect: redirect(),
                });
            }
            if let Some((draft, _)) = client
                .compose_draft_for_conversation(target_id)
                .map_err(core)?
            {
                let view = draft_only_conversation_view(&draft);
                return Ok(SingleConversationResolution {
                    active_id: target_id,
                    view,
                    draft: Some(draft),
                    is_existing: false,
                    redirect: redirect(),
                });
            }
        }
        if let Some((draft, _)) = client
            .compose_draft_for_conversation(requested_id)
            .map_err(core)?
        {
            let view = draft_only_conversation_view(&draft);
            return Ok(SingleConversationResolution {
                active_id: requested_id,
                view,
                draft: Some(draft),
                is_existing: false,
                redirect: None,
            });
        }
        Err(core(CoreError::NotFound))
    }

    fn snapshot(&self, args: Value) -> Result<Value, Failure> {
        let revoked = self.context.revoked_device_ids.clone();
        let metadata_only = match args.get("metadataOnly") {
            Some(Value::Bool(value)) => *value,
            Some(_) => return Err(invalid()),
            None => false,
        };
        let conversation_only = match args.get("conversationOnly") {
            Some(Value::Bool(value)) => *value,
            Some(_) => return Err(invalid()),
            None => false,
        };
        let client = self.client()?;
        let (views, active, active_is_existing, requested_redirect, active_draft_view) =
            if conversation_only {
                let requested_id = args
                    .get("conversationId")
                    .and_then(Value::as_str)
                    .and_then(|id| ConversationId::from_str(id).ok())
                    .ok_or_else(invalid)?;
                let history_from_message_id = match args.get("historyFromMessageId") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(id)) => {
                        Some(MessageId::from_str(id).map_err(|_| invalid())?)
                    }
                    Some(_) => return Err(invalid()),
                };
                let resolved = self.resolve_single_conversation(
                    client,
                    requested_id,
                    metadata_only,
                    history_from_message_id,
                    &revoked,
                )?;
                let draft_view = resolved
                    .draft
                    .as_ref()
                    .map(|draft| Self::draft_view_with_browser_attachments(client, draft))
                    .transpose()
                    .map_err(core)?;
                (
                    vec![resolved.view],
                    Some(resolved.active_id),
                    resolved.is_existing,
                    resolved.redirect,
                    draft_view,
                )
            } else {
                let explicitly_requested = args.get("conversationId").is_some();
                let requested = args
                    .get("conversationId")
                    .and_then(Value::as_str)
                    .and_then(|id| ConversationId::from_str(id).ok());
                let projections = client.list_conversation_projections().map_err(core)?;
                let drafts = client.compose_drafts().map_err(core)?;
                let new_draft_ids = client.new_compose_draft_ids().map_err(core)?;
                let drafts_by_conversation: HashMap<ConversationId, _> = drafts
                    .iter()
                    .map(|draft| (draft.conversation_id, draft))
                    .collect();
                let conversation_ids: HashSet<_> = projections
                    .iter()
                    .map(|row| row.summary.conversation_id)
                    .collect();
                let network_views = dto::networks::network_conversations(client).map_err(core)?;
                let network_ids: HashSet<_> = network_views
                    .iter()
                    .filter_map(|view| ConversationId::from_str(&view.id).ok())
                    .collect();
                let redirect_target = match requested {
                    Some(id) if !conversation_ids.contains(&id) && !network_ids.contains(&id) => {
                        client.conversation_redirect(id).map_err(core)?
                    }
                    _ => None,
                };
                let redirected = redirect_target.filter(|id| {
                    conversation_ids.contains(id)
                        || network_ids.contains(id)
                        || drafts_by_conversation.contains_key(id)
                });
                let requested_redirect =
                    requested
                        .zip(redirected)
                        .map(|(from, to)| dto::RequestedRedirect {
                            from: from.to_string(),
                            to: to.to_string(),
                        });
                let requested = redirected.or_else(|| {
                    requested.filter(|id| {
                        conversation_ids.contains(id)
                            || network_ids.contains(id)
                            || drafts_by_conversation.contains_key(id)
                    })
                });
                let history_from_message_id = if requested.is_some() {
                    args.get("historyFromMessageId")
                        .and_then(Value::as_str)
                        .map(|id| MessageId::from_str(id).map_err(|_| invalid()))
                        .transpose()?
                } else {
                    None
                };
                let active = if redirect_target.is_some() && redirected.is_none() {
                    requested
                } else {
                    requested
                        .or_else(|| projections.first().map(|row| row.summary.conversation_id))
                        .or_else(|| drafts.first().map(|draft| draft.conversation_id))
                };
                let mut views =
                    Vec::with_capacity(projections.len() + network_views.len() + drafts.len());
                for row in projections {
                    let conversation_id = row.summary.conversation_id;
                    let draft = drafts_by_conversation
                        .get(&conversation_id)
                        .copied()
                        .map(|draft| (draft, new_draft_ids.contains(&draft.draft_id)));
                    let load_messages = !metadata_only && Some(conversation_id) == active;
                    views.push(self.project_carrier_conversation_view(
                        client,
                        row,
                        draft,
                        load_messages,
                        history_from_message_id,
                        false,
                        &revoked,
                    )?);
                }
                // Network conversations are read-only here: rows carry `source`, the active one carries its
                // newest page, and nothing is sent from them (see `send_draft`).
                for mut view in network_views {
                    let conversation_id = ConversationId::from_str(&view.id)
                        .map_err(|_| core(CoreError::Database))?;
                    if !metadata_only && Some(conversation_id) == active {
                        populate_active_network_messages(client, conversation_id, &mut view)?;
                    }
                    views.push(view);
                }
                for draft in drafts
                    .iter()
                    .filter(|draft| !conversation_ids.contains(&draft.conversation_id))
                {
                    views.push(draft_only_conversation_view(draft));
                }
                let active_is_existing = active.is_some_and(|id| conversation_ids.contains(&id))
                    && (!explicitly_requested || requested.is_some());
                let draft_view = active
                    .and_then(|id| drafts_by_conversation.get(&id).copied())
                    .map(|draft| Self::draft_view_with_browser_attachments(client, draft))
                    .transpose()
                    .map_err(core)?;
                (
                    views,
                    active,
                    active_is_existing,
                    requested_redirect,
                    draft_view,
                )
            };
        let keys = client.key_status().map_err(core)?;
        let unlocked = keys
            .active_epoch
            .is_some_and(|epoch| keys.unlocked_epochs.contains(&epoch));
        let (notifications, app_filters, notification_dismissal_blocks) = if conversation_only {
            (Vec::new(), Vec::new(), Vec::new())
        } else {
            let notices = client.notification_snapshot().map_err(core)?;
            (
                notices.notifications,
                notices.app_filters,
                notices
                    .dismissal_blocks
                    .into_iter()
                    .map(dto::NotificationDismissalBlock::from)
                    .collect(),
            )
        };
        let replay_progress = client.replay_progress().map_err(core)?;
        let (connection_state, connection_error_code) = connection_snapshot(&self.context);
        let rcs_status = dto::rcs_status::snapshot_at(
            client,
            self.context.gateways.as_deref().unwrap_or_default(),
            &self.context.revoked_device_ids,
            dto::rcs_status::SnapshotAccess {
                active_conversation: active,
                active_is_existing,
                roster_validated: self.context.rcs_roster_validated,
                unlocked,
                now_ms: now_ms(),
            },
        )
        .map_err(core)?;
        serde_json::to_value(dto::Snapshot {
            version: "1",
            mode: "browser",
            session_scope_id: None,
            connection: dto::Connection {
                state: connection_state,
                origin: self.context.origin.clone(),
                error_code: connection_error_code,
            },
            encryption: dto::Encryption {
                state: if unlocked { "unlocked" } else { "locked" },
                profile_fingerprint: None,
            },
            gateways: self.context.gateways.clone().unwrap_or_default(),
            conversations: views,
            notifications,
            app_filters,
            notification_dismissal_blocks,
            notification_preferences: client
                .notification_preferences()
                .map_err(core)?
                .unwrap_or_default(),
            active_conversation_id: active.map(|id| id.to_string()),
            requested_redirect,
            draft: active_draft_view,
            head: dto::Head {
                enabled: false,
                capability: "unsupported",
                note: Some("Browser window controls are unavailable.".into()),
                pinned_conversation_ids: None,
                panel: None,
            },
            desktop: Some(dto::Desktop {
                tray_available: false,
                start_at_login: false,
                startup_supported: false,
                background: false,
            }),
            device_role: self.context.device_role.clone(),
            pending_count: client.pending_outbox_count().map_err(core)? as u64,
            quarantine_count: client.quarantine_count().map_err(core)? as u64,
            contact_resolution: None,
            contact_name_conflicts: None,
            contact_books: None,
            contacts_pending_count: None,
            contact_sync: None,
            tone_overrides: unlocked
                .then(|| client.conversation_tones().map_err(core))
                .transpose()?,
            sync_progress: Some(dto::SyncProgress {
                phase: if replay_progress.waiting_for_keys > 0 {
                    dto::SyncProgressPhase::WaitingForKeys
                } else {
                    dto::SyncProgressPhase::Current
                },
                received_through: replay_progress.received_through.0.to_string(),
                processed_through: replay_progress.processed_through.0.to_string(),
                target_high_water: None,
                snapshot_received: None,
                snapshot_expected: None,
                snapshot_remaining: None,
                snapshot_total: None,
                update_completed: None,
                update_total: None,
            }),
            rcs_status,
            writes_paused: false,
        })
        .map_err(|_| core(CoreError::Database))
    }

    pub(crate) fn draft_view_with_browser_attachments(
        client: &Client,
        draft: &peppy_client_core::ComposeDraft,
    ) -> Result<dto::DraftView, CoreError> {
        let mut view = dto::draft_view_with_sync(client, draft)?;
        let states: HashMap<_, _> = client
            .draft_attachment_states(draft.draft_id)?
            .into_iter()
            .collect();
        let mut attachment_ids = draft.attachment_ids.clone();
        if let Some(sync) = &view.sync {
            for conflict in &sync.conflicts {
                for id in &conflict.attachment_ids {
                    let id = id.parse().map_err(|_| CoreError::Database)?;
                    if !attachment_ids.contains(&id) {
                        attachment_ids.push(id);
                    }
                }
            }
        }
        view.attachments = Some(
            attachment_ids
                .into_iter()
                .map(|id| {
                    let draft_state = states.get(&id).copied();
                    match client.attachment_info(id) {
                        Ok(info) => {
                            let mut attachment = dto::attachment_view(&info, None, None);
                            attachment.draft_state =
                                draft_state.map(|draft_state| match draft_state {
                                    peppy_client_core::DraftAttachmentState::Saving => {
                                        dto::DraftAttachmentState::Saving
                                    }
                                    peppy_client_core::DraftAttachmentState::Local => {
                                        dto::DraftAttachmentState::Local
                                    }
                                    peppy_client_core::DraftAttachmentState::Waiting => {
                                        dto::DraftAttachmentState::Waiting
                                    }
                                    peppy_client_core::DraftAttachmentState::Uploading => {
                                        dto::DraftAttachmentState::Uploading
                                    }
                                    peppy_client_core::DraftAttachmentState::Uploaded => {
                                        dto::DraftAttachmentState::Uploaded
                                    }
                                    peppy_client_core::DraftAttachmentState::UploadFailed => {
                                        dto::DraftAttachmentState::UploadFailed
                                    }
                                    peppy_client_core::DraftAttachmentState::Downloading => {
                                        dto::DraftAttachmentState::Downloading
                                    }
                                    peppy_client_core::DraftAttachmentState::DownloadFailed => {
                                        dto::DraftAttachmentState::DownloadFailed
                                    }
                                    peppy_client_core::DraftAttachmentState::Unavailable => {
                                        dto::DraftAttachmentState::Unavailable
                                    }
                                });
                            attachment
                        }
                        Err(_)
                            if matches!(
                                draft_state,
                                Some(peppy_client_core::DraftAttachmentState::Saving)
                            ) =>
                        {
                            dto::AttachmentView {
                                id: id.to_string(),
                                name: "Saving image".into(),
                                media_type: "application/octet-stream".into(),
                                byte_size: 0,
                                state: dto::AttachmentStateDto::Uploading,
                                error: None,
                                preview_url: None,
                                transfer: None,
                                retryable: None,
                                media_hold: None,
                                media_meta: None,
                                remote_state: None,
                                local_available: Some(false),
                                draft_state: Some(dto::DraftAttachmentState::Saving),
                                index: None,
                                rcs_state: None,
                                rcs_send_status: None,
                            }
                        }
                        Err(_) => dto::AttachmentView {
                            id: id.to_string(),
                            name: "Image unavailable".into(),
                            media_type: "application/octet-stream".into(),
                            byte_size: 0,
                            state: dto::AttachmentStateDto::Failed,
                            error: None,
                            preview_url: None,
                            transfer: None,
                            retryable: Some(false),
                            media_hold: None,
                            media_meta: None,
                            remote_state: None,
                            local_available: Some(false),
                            draft_state: Some(dto::DraftAttachmentState::Unavailable),
                            index: None,
                            rcs_state: None,
                            rcs_send_status: None,
                        },
                    }
                })
                .collect(),
        );
        Ok(view)
    }
    fn load_history(&self, args: Value) -> Result<Value, Failure> {
        let revoked = self.context.revoked_device_ids.clone();
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct HistoryRequest {
            conversation_id: String,
            before_message_id: String,
        }
        let request: HistoryRequest = serde_json::from_value(args).map_err(|_| invalid())?;
        let conversation =
            ConversationId::from_str(&request.conversation_id).map_err(|_| invalid())?;
        let before = MessageId::from_str(&request.before_message_id).map_err(|_| invalid())?;
        let client = self.client()?;
        if is_network_conversation(client, &request.conversation_id)? {
            let window = dto::networks::network_message_window(
                client,
                peppy_client_core::MessageWindowRequest::Older {
                    conversation_id: request.conversation_id.clone(),
                    message_id: before.to_string(),
                },
            )
            .map_err(core)?;
            return serde_json::to_value(dto::HistoryPage {
                conversation_id: request.conversation_id,
                messages: window.messages,
                has_more: window.has_older,
            })
            .map_err(|_| core(CoreError::Database));
        }
        let page = client
            .messages_page(conversation, Some(before), HISTORY_PAGE_SIZE)
            .map_err(core)?;
        let client = self.client()?;
        let replies = rcs_receive::page_replies(client, &page.messages)?;
        let messages = page
            .messages
            .iter()
            .map(|message| rcs_receive::message_view(client, message, &revoked, &replies))
            .collect::<Result<Vec<_>, _>>()?;
        serde_json::to_value(dto::HistoryPage {
            conversation_id: conversation.to_string(),
            messages,
            has_more: page.has_more,
        })
        .map_err(|_| core(CoreError::Database))
    }
    fn search_local(&self, args: Value) -> Result<Value, Failure> {
        let input: dto::LocalSearchRequestView =
            serde_json::from_value(args).map_err(|_| invalid())?;
        let page = self.client()?.search_local(input.into()).map_err(core)?;
        serde_json::to_value(dto::local_search_page_view(page))
            .map_err(|_| core(CoreError::Database))
    }
    fn advance_search_index(&self, args: Value) -> Result<Value, Failure> {
        let input: dto::AdvanceSearchIndexInputView =
            serde_json::from_value(args).map_err(|_| invalid())?;
        let progress = self
            .client()?
            .advance_search_index(input.budget_rows)
            .map_err(core)?;
        serde_json::to_value(dto::search_index_progress_view(progress))
            .map_err(|_| core(CoreError::Database))
    }
    fn load_message_window(&self, args: Value) -> Result<Value, Failure> {
        let revoked = self.context.revoked_device_ids.clone();
        let input: dto::MessageWindowRequestView =
            serde_json::from_value(args).map_err(|_| invalid())?;
        let client = self.client()?;
        let request: peppy_client_core::MessageWindowRequest = input.into();
        if is_network_conversation(client, window_conversation_id(&request))? {
            return serde_json::to_value(
                dto::networks::network_message_window(client, request).map_err(core)?,
            )
            .map_err(|_| core(CoreError::Database));
        }
        let window = client.load_message_window(request).map_err(core)?;
        let replies = rcs_receive::page_replies(client, &window.messages)?;
        serde_json::to_value(dto::try_message_window_view(window, |message| {
            rcs_receive::message_view(client, &message, &revoked, &replies)
        })?)
        .map_err(|_| core(CoreError::Database))
    }
    fn retry_rcs_media_download(&self, args: Value) -> Result<Value, Failure> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct RetryRcsMediaDownload {
            message_id: String,
            attachment_index: u32,
        }
        let request: RetryRcsMediaDownload = serde_json::from_value(args).map_err(|_| invalid())?;
        let message_id = MessageId::from_str(&request.message_id).map_err(|_| invalid())?;
        self.client()?
            .demand_rcs_media_retry_for_attachment(message_id, request.attachment_index)
            .map_err(core)?;
        Ok(json!({}))
    }
    fn save_draft(&self, args: Value) -> Result<Value, Failure> {
        let input: DraftInput = serde_json::from_value(args).map_err(|_| invalid())?;
        parse_revision(&input.expected_revision)?;
        let client = self.client()?;
        let draft = compose::save_draft(client, &input).map_err(compose_failure)?;
        let draft_id = draft.id.parse().map_err(|_| core(CoreError::Database))?;
        let saved = client
            .compose_draft(draft_id)
            .map_err(core)?
            .ok_or_else(|| core(CoreError::Database))?;
        serde_json::to_value(
            Self::draft_view_with_browser_attachments(client, &saved).map_err(core)?,
        )
        .map_err(|_| core(CoreError::Database))
    }
    fn send_draft(&self, args: Value) -> Result<Value, Failure> {
        let input: DraftInput = serde_json::from_value(args).map_err(|_| invalid())?;
        parse_revision(&input.expected_revision)?;
        let client = self.client()?;
        if is_network_conversation(client, &input.conversation_id)? {
            return Err(Failure::new(
                "network-read-only",
                "Network conversations are read-only in the browser.",
            ));
        }
        let gateways = self
            .gateways_known
            .then(|| self.context.gateways.as_deref().unwrap_or(&[]));
        serde_json::to_value(
            compose::send_draft(client, &input, gateways).map_err(compose_failure)?,
        )
        .map_err(|_| core(CoreError::Database))
    }
    /// Explicit "Send again" of a message whose send may not have reached the carrier. The
    /// revoked set and the phone list come from the verified server roster only.
    fn send_again(&self, args: Value) -> Result<Value, Failure> {
        let input: compose::SendAgainInput = serde_json::from_value(args).map_err(|_| invalid())?;
        let gateways = self
            .gateways_known
            .then(|| self.context.gateways.as_deref().unwrap_or(&[]));
        serde_json::to_value(
            compose::send_again(
                self.client()?,
                &input,
                gateways,
                &self.context.revoked_device_ids,
            )
            .map_err(compose_failure)?,
        )
        .map_err(|_| core(CoreError::Database))
    }
    fn discard_draft(&self, args: Value) -> Result<Value, Failure> {
        let input: DiscardDraftInput = serde_json::from_value(args).map_err(|_| invalid())?;
        parse_revision(&input.expected_revision)?;
        compose::discard_draft(self.client()?, &input).map_err(compose_failure)?;
        Ok(json!({}))
    }
    fn mark_seen(&self, args: Value) -> Result<Value, Failure> {
        let ids = args
            .get("visibleMessageIds")
            .and_then(Value::as_array)
            .ok_or_else(invalid)?;
        if ids.len() > peppy_client_core::MAX_SEEN_BATCH_SIZE {
            return Err(invalid());
        }
        let ids = ids
            .iter()
            .map(|id| MessageId::from_str(id.as_str().ok_or_else(invalid)?).map_err(|_| invalid()))
            .collect::<Result<Vec<_>, _>>()?;
        let client = self.client()?;
        if let Some((thread, newest)) = network_read_batch(client, &ids)? {
            client
                .set_network_read_watermark(thread, newest)
                .map_err(core)?;
        } else {
            client.mark_seen_batch(&ids).map_err(core)?;
        }
        Ok(json!({}))
    }
    fn unread_message_batches(&self, args: Value) -> Result<Value, Failure> {
        no_args(args)?;
        let client = self.client()?;
        let mut batches = client.unread_message_batches().map_err(core)?;
        let unread: Vec<_> = client
            .network_conversations()
            .map_err(core)?
            .into_iter()
            .filter(|row| row.unread_count > 0)
            .map(|row| row.conversation_id)
            .collect();
        for chunk in unread.chunks(500) {
            let inbox: Vec<_> = client
                .conversation_pin_states(chunk)
                .map_err(core)?
                .into_iter()
                .filter_map(|(id, _, folder)| {
                    (folder == peppy_client_core::ConversationFolder::Inbox).then_some(id)
                })
                .collect();
            let newest = client.network_latest_message_keys(&inbox).map_err(core)?;
            batches.extend(
                inbox
                    .iter()
                    .filter_map(|id| newest.get(id).map(|(_, message)| vec![*message])),
            );
        }
        let batches: Vec<Vec<String>> = batches
            .into_iter()
            .map(|batch| batch.into_iter().map(|id| id.to_string()).collect())
            .collect();
        Ok(json!(batches))
    }
    fn mark_read_batch(&self, args: Value) -> Result<Value, Failure> {
        let ids = message_ids(args)?;
        let client = self.client()?;
        // The bounded core batch rejects oversized input before looking up any message IDs.
        let count = if ids.len() <= peppy_client_core::READ_STATE_BATCH_SIZE
            && let Some((thread, newest)) = network_read_batch(client, &ids)?
        {
            u64::from(
                client
                    .set_network_read_watermark(thread, newest)
                    .map_err(core)?,
            )
        } else {
            client.mark_read_batch(&ids).map_err(core)?
        };
        Ok(json!(count.to_string()))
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

fn latest_counterpart(latest: &peppy_client_core::LatestMessageSummary) -> String {
    match latest.direction {
        peppy_client_core::Direction::Incoming => latest
            .sender_address
            .clone()
            .unwrap_or_else(|| "Unknown sender".into()),
        peppy_client_core::Direction::Outgoing if latest.recipients.is_empty() => {
            "Unknown recipient".into()
        }
        peppy_client_core::Direction::Outgoing => latest.recipients.join(", "),
    }
}

fn draft_only_conversation_view(draft: &peppy_client_core::ComposeDraft) -> dto::ConversationView {
    dto::ConversationView {
        source: None,
        id: draft.conversation_id.to_string(),
        name: if draft.recipients.is_empty() {
            "New message".into()
        } else {
            draft.recipients.join(", ")
        },
        preview: if draft.text.is_empty() {
            "Draft".into()
        } else {
            format!("Draft: {}", draft.text.chars().take(80).collect::<String>())
        },
        unread: 0,
        messages: Vec::new(),
        has_older_messages: None,
        participants: None,
        // Old recipientless compose rows predate the persisted intent bit. A row that
        // has no history is still a draft-only row for presentation purposes.
        recipientless_draft: draft.recipients.is_empty(),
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

fn load_carrier_history(
    client: &Client,
    conversation_id: ConversationId,
    history_from_message_id: Option<MessageId>,
    bounded_history: bool,
    revoked: &HashSet<String>,
) -> Result<(Vec<dto::MessageView>, bool), Failure> {
    let anchored = match history_from_message_id {
        Some(anchor) => match client.messages_page(conversation_id, Some(anchor), 1) {
            Ok(older_probe) => {
                let has_more = !older_probe.messages.is_empty();
                let messages = if bounded_history {
                    client.messages_since_bounded(
                        conversation_id,
                        anchor,
                        peppy_client_core::MAX_HISTORY_PAGE,
                    )
                } else {
                    client.messages_since(conversation_id, anchor).map(Some)
                };
                match messages {
                    Ok(messages) => messages.map(|messages| (messages, has_more)),
                    Err(CoreError::InvalidRequest("history anchor")) => None,
                    Err(err) => return Err(core(err)),
                }
            }
            Err(CoreError::InvalidRequest("history anchor")) => None,
            Err(err) => return Err(core(err)),
        },
        None => None,
    };
    let (history, has_more) = match anchored {
        Some(history) => history,
        None => {
            let page = client
                .messages_page(conversation_id, None, HISTORY_PAGE_SIZE)
                .map_err(core)?;
            (page.messages, page.has_more)
        }
    };
    let replies = rcs_receive::page_replies(client, &history)?;
    let messages = history
        .iter()
        .map(|message| rcs_receive::message_view(client, message, revoked, &replies))
        .collect::<Result<Vec<_>, _>>()?;
    Ok((messages, has_more))
}

fn populate_active_network_messages(
    client: &Client,
    conversation_id: ConversationId,
    view: &mut dto::ConversationView,
) -> Result<(), Failure> {
    let page_size = u32::try_from(HISTORY_PAGE_SIZE + 1).map_err(|_| core(CoreError::Database))?;
    let mut page =
        dto::networks::network_message_page(client, &conversation_id.to_string(), None, page_size)
            .map_err(core)?;
    let has_more = page.len() > HISTORY_PAGE_SIZE;
    page.truncate(HISTORY_PAGE_SIZE);
    page.reverse();
    view.messages = page;
    view.has_older_messages = Some(has_more);
    Ok(())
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
fn network_read_batch(
    client: &Client,
    ids: &[MessageId],
) -> Result<Option<(ConversationId, MessageId)>, Failure> {
    let mut thread = None;
    let mut non_network = false;
    for id in ids {
        match client.network_message_conversation(*id).map_err(core)? {
            Some(id) if thread.is_some_and(|existing| existing != id) => return Err(invalid()),
            Some(id) => thread = Some(id),
            None => non_network = true,
        }
    }
    let Some(thread) = thread else {
        return Ok(None);
    };
    if non_network {
        return Err(invalid());
    }
    let unique: std::collections::HashSet<_> = ids.iter().copied().collect();
    let mut newest: Option<(i64, String, MessageId)> = None;
    let unique: Vec<_> = unique.into_iter().collect();
    for chunk in unique.chunks(peppy_client_core::HISTORY_REFRESH_LIMIT) {
        let window = client
            .load_message_window(peppy_client_core::MessageWindowRequest::Refresh {
                conversation_id: thread.to_string(),
                message_ids: chunk.iter().map(ToString::to_string).collect(),
            })
            .map_err(core)?;
        if window.network_messages.len() != chunk.len() {
            return Err(invalid());
        }
        for row in window.network_messages {
            let key = (row.sent_at_ms, row.message_id.to_string(), row.message_id);
            if newest
                .as_ref()
                .is_none_or(|old| (&key.0, &key.1) > (&old.0, &old.1))
            {
                newest = Some(key);
            }
        }
    }
    Ok(Some((thread, newest.ok_or_else(invalid)?.2)))
}
fn message_ids(args: Value) -> Result<Vec<MessageId>, Failure> {
    args.get("messageIds")
        .and_then(Value::as_array)
        .ok_or_else(invalid)?
        .iter()
        .map(|id| MessageId::from_str(id.as_str().ok_or_else(invalid)?).map_err(|_| invalid()))
        .collect()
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

fn compose_failure(error: ComposeError) -> Failure {
    match error {
        ComposeError::Ui { code, message } => Failure::new(code, message),
        ComposeError::Core(CoreError::InvalidRequest(_)) => invalid(),
        ComposeError::Core(error) => core(error),
        ComposeError::AfterRoute {
            source,
            current_revision,
        } => {
            let mut failure = core(source);
            failure.current_revision = Some(current_revision.to_string());
            failure
        }
    }
}

fn parse_revision(input: &str) -> Result<u64, Failure> {
    if input.is_empty()
        || (input.len() > 1 && input.starts_with('0'))
        || !input.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(invalid());
    }
    input.parse().map_err(|_| invalid())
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

#[cfg(test)]
mod tests {
    use super::*;
    use peppy_client_core::{
        Client, ClientConfig, ComposeDraftUpdate, Cursor, DatabaseKey, DraftId, GatewayRoute,
        IncomingSms, OutgoingSms, RcsCapabilityState, RcsEligibility, RcsEligibilityProjection,
        RcsLinkStatusEvent,
    };
    use peppy_crypto::{create_vault_check_header, derive_root_key};

    fn value(response: &str) -> Value {
        let response: Value = serde_json::from_str(response).unwrap();
        assert_eq!(response["ok"], true, "{response}");
        response["value"].clone()
    }

    fn open(core: &mut BrowserCore, vault: VaultId, device: DeviceId, key: [u8; 32]) {
        value(&core.dispatch(&json!({"command":"open","args":{"vaultId":vault.to_string(),"deviceId":device.to_string(),"databaseKey":key,"origin":"https://peppy.test/","deviceRole":"device"}}).to_string()));
    }

    fn database_files(root: &std::path::Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
        let mut files = Vec::new();
        let mut pending = vec![root.to_owned()];
        while let Some(directory) = pending.pop() {
            for entry in std::fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path);
                } else {
                    files.push((path.clone(), std::fs::read(path).unwrap()));
                }
            }
        }
        files.sort();
        files
    }

    #[test]
    fn snapshot_projects_only_the_current_selected_conversation_for_a_valid_gateway() {
        let root = tempfile::tempdir().unwrap();
        let vault = VaultId::new();
        let device = DeviceId::new();
        let gateway = DeviceId::new();
        let mut core = BrowserCore::new(root.path().to_path_buf());
        open(&mut core, vault, device, [7; 32]);
        let profile = KeyProfile::new(vault.0, 1).unwrap();
        let header = create_vault_check_header(
            &derive_root_key("passphrase", &profile).unwrap(),
            profile.clone(),
        )
        .unwrap();
        value(&core.dispatch(
            &json!({"command":"unlock","args":{"profile":profile.clone(),"header":header.clone(),"passphrase":"passphrase"}}).to_string(),
        ));
        let conversation = core
            .client()
            .unwrap()
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+15555550101".into(),
                body: "message".into(),
                provider_message_id: Some("rcs-snapshot".into()),
                imported: false,
            })
            .unwrap()
            .conversation_id;
        let now = now_ms();
        let gateway_directory = tempfile::tempdir().unwrap();
        let gateway_core = Client::open(
            ClientConfig {
                database_path: gateway_directory.path().join("gateway.db"),
                vault_id: vault,
                device_id: gateway,
            },
            DatabaseKey::new(&[3; 32]).unwrap(),
        )
        .unwrap();
        gateway_core
            .unlock(&profile, &header, "passphrase")
            .unwrap();
        gateway_core
            .publish_rcs_capability(
                &RcsLinkStatusEvent {
                    gateway_device_id: gateway,
                    state: RcsCapabilityState::Linked,
                    availability: true,
                    health: true,
                    phone_responsive: true,
                    observed_at_ms: now,
                    capability_revision: 1,
                    feature_bits: 99,
                    linked_since_ms: Some(now),
                },
                &[RcsEligibilityProjection {
                    conversation_id: conversation,
                    eligibility: RcsEligibility::Eligible,
                    feature_bits: 99,
                    mapping_revision: i64::MAX as u64,
                    observed_at_ms: now,
                    gateway_device_id: gateway,
                }],
                now,
            )
            .unwrap();
        for (index, envelope) in gateway_core.pending_outbox().unwrap().iter().enumerate() {
            core.client()
                .unwrap()
                .ingest(envelope, Cursor(index as u64 + 1))
                .unwrap();
        }
        core.client().unwrap().apply_pending(100).unwrap();
        value(&core.dispatch(
            &json!({"command":"set_host_context","args":{"gateways":[{"id":gateway,"name":"Gateway","simId":"sim","online":true,"simulated":false,"supportsSms":true,"supportsMms":false}]}}).to_string(),
        ));

        let cached_snapshot = value(&core.dispatch(
            &json!({"command":"snapshot","args":{"conversationId":conversation}}).to_string(),
        ));
        assert!(cached_snapshot["rcsStatus"].is_null());
        value(&core.dispatch(
            &json!({"command":"_worker_apply_server_context","args":{
                "connection":"connected",
                "devices":{"devices":[
                    {"device_id":device,"role":"device","revoked":false},
                    {"device_id":gateway,"role":"gateway","revoked":false}
                ]},
                "capabilities":{"capabilities":[{"device_id":gateway,"simulator":false,"capabilities":{"sims":[{"subscription_id":"sim","sms":"available","mms":"unavailable"}]}}]}
            }}).to_string(),
        ));

        let before_snapshot = database_files(root.path());
        let snapshot = value(&core.dispatch(
            &json!({"command":"snapshot","args":{"conversationId":conversation}}).to_string(),
        ));
        assert_eq!(database_files(root.path()), before_snapshot);
        assert_eq!(
            snapshot["rcsStatus"]["gateways"][0]["gatewayId"],
            gateway.to_string()
        );
        assert_eq!(
            snapshot["rcsStatus"]["eligibilities"][0]["conversationId"],
            conversation.to_string()
        );
        assert_eq!(
            snapshot["rcsStatus"]["eligibilities"][0]["eligibility"],
            "eligible"
        );
        assert_eq!(
            snapshot["rcsStatus"]["eligibilities"][0]["mappingRevision"],
            (i64::MAX as u64).to_string()
        );
        assert!(snapshot["rcsStatus"]["gateways"][0]["featureBits"].is_null());
        assert!(snapshot["rcsStatus"]["eligibilities"][0]["featureBits"].is_null());
        value(&core.dispatch(&json!({"command":"begin_compose_intent","args":{"conversationId":conversation,"recipientIds":["+15555550101"]}}).to_string()));
        let snapshot = value(&core.dispatch(
            &json!({"command":"snapshot","args":{"conversationId":conversation}}).to_string(),
        ));
        assert_eq!(snapshot["conversations"][0]["composeIntent"], true);
        assert_eq!(snapshot["conversations"][0]["draftOnly"], false);
        assert_eq!(
            snapshot["rcsStatus"]["eligibilities"][0]["conversationId"],
            conversation.to_string()
        );
        assert_eq!(
            snapshot["rcsStatus"]["eligibilities"][0]["eligibility"],
            "eligible"
        );
        for connection in ["key-mismatch", "error"] {
            value(&core.dispatch(
                &json!({"command":"_worker_apply_server_context","args":{"connection":connection,"devices":null,"capabilities":null}}).to_string(),
            ));
            let unavailable_snapshot = value(&core.dispatch(
                &json!({"command":"snapshot","args":{"conversationId":conversation}}).to_string(),
            ));
            assert!(unavailable_snapshot["rcsStatus"].is_null());
            value(&core.dispatch(
                &json!({"command":"_worker_apply_server_context","args":{
                    "connection":"connected",
                    "devices":{"devices":[
                        {"device_id":device,"role":"device","revoked":false},
                        {"device_id":gateway,"role":"gateway","revoked":false}
                    ]},
                    "capabilities":{"capabilities":[{"device_id":gateway,"simulator":false,"capabilities":{"sims":[{"subscription_id":"sim","sms":"available","mms":"unavailable"}]}}]}
                }}).to_string(),
            ));
        }
        for invalid_conversation in [
            ConversationId::new().to_string(),
            "not-a-conversation".into(),
        ] {
            let snapshot = value(
                &core.dispatch(
                    &json!({"command":"snapshot","args":{"conversationId":invalid_conversation}})
                        .to_string(),
                ),
            );
            assert!(
                snapshot["rcsStatus"]["eligibilities"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
        }
        value(
            &core.dispatch(
                &json!({"command":"_worker_apply_server_context","args":{
                    "connection":"connected",
                    "devices":{"devices":[
                        {"device_id":device,"role":"device","revoked":false},
                        {"device_id":gateway,"role":"gateway","revoked":true}
                    ]},
                    "capabilities":{"capabilities":[]}
                }})
                .to_string(),
            ),
        );
        let revoked_snapshot = value(&core.dispatch(
            &json!({"command":"snapshot","args":{"conversationId":conversation}}).to_string(),
        ));
        assert!(revoked_snapshot["rcsStatus"].is_null());
        value(&core.dispatch(r#"{"command":"close","args":{}}"#));
        open(&mut core, vault, device, [7; 32]);
        value(&core.dispatch(
            &json!({"command":"unlock","args":{"profile":profile,"header":header,"passphrase":"passphrase"}}).to_string(),
        ));
        value(&core.dispatch(
            &json!({"command":"set_host_context","args":{"connection":"connected","origin":"https://peppy.test/","deviceRole":"device","gateways":[{"id":device,"name":"Gateway","simId":"sim-1","online":true,"simulated":true,"supportsSms":true,"supportsMms":true}]}}).to_string(),
        ));
        value(&core.dispatch(
            r#"{"command":"set_server_compaction_support","args":{"supported":true,"active":true}}"#,
        ));
        core.client()
            .unwrap()
            .set_server_compaction_state(true, true)
            .unwrap();
        let reopened_snapshot = value(&core.dispatch(
            &json!({"command":"snapshot","args":{"conversationId":conversation}}).to_string(),
        ));
        assert!(reopened_snapshot["rcsStatus"].is_null());
    }

    #[test]
    fn snapshot_does_not_project_rcs_eligibility_for_an_implicit_draft_only_selection() {
        let root = tempfile::tempdir().unwrap();
        let vault = VaultId::new();
        let gateway = DeviceId::new();
        let mut core = BrowserCore::new(root.path().to_path_buf());
        open(&mut core, vault, gateway, [7; 32]);
        let profile = KeyProfile::new(vault.0, 1).unwrap();
        let header = create_vault_check_header(
            &derive_root_key("passphrase", &profile).unwrap(),
            profile.clone(),
        )
        .unwrap();
        value(&core.dispatch(
            &json!({"command":"unlock","args":{"profile":profile,"header":header,"passphrase":"passphrase"}}).to_string(),
        ));
        let draft = value(&core.dispatch(
            &json!({"command":"save_draft","args":{"id":"","conversationId":"","text":"draft","recipientIds":["+15555550101"],"attachmentIds":[],"gatewayId":gateway,"simId":"sim","expectedRevision":"0"}}).to_string(),
        ));
        let conversation: ConversationId =
            draft["conversationId"].as_str().unwrap().parse().unwrap();
        let now = now_ms();
        core.client()
            .unwrap()
            .publish_rcs_capability(
                &RcsLinkStatusEvent {
                    gateway_device_id: gateway,
                    state: RcsCapabilityState::Linked,
                    availability: true,
                    health: true,
                    phone_responsive: true,
                    observed_at_ms: now,
                    capability_revision: 1,
                    feature_bits: 1,
                    linked_since_ms: Some(now),
                },
                &[RcsEligibilityProjection {
                    conversation_id: conversation,
                    eligibility: RcsEligibility::Eligible,
                    feature_bits: 1,
                    mapping_revision: 1,
                    observed_at_ms: now,
                    gateway_device_id: gateway,
                }],
                now,
            )
            .unwrap();
        value(&core.dispatch(
            &json!({"command":"_worker_apply_server_context","args":{"connection":"connected","devices":{"devices":[{"device_id":gateway,"role":"gateway","revoked":false}]},"capabilities":{"capabilities":[{"device_id":gateway,"simulator":false,"capabilities":{"sims":[{"subscription_id":"sim","sms":"available","mms":"unavailable"}]}}]}}}).to_string(),
        ));
        let before_snapshot = database_files(root.path());
        let snapshot = value(&core.dispatch(r#"{"command":"snapshot","args":{}}"#));

        assert_eq!(snapshot["conversations"][0]["draftOnly"], true);
        assert_eq!(snapshot["conversations"][0]["composeIntent"], true);
        assert!(
            snapshot["rcsStatus"]["eligibilities"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert_eq!(database_files(root.path()), before_snapshot);
    }

    #[test]
    fn draft_not_synced_has_a_retryable_browser_error() {
        let failure = core(CoreError::DraftNotSynced);
        assert_eq!(failure.code, "draft-not-synced");
        assert!(failure.current_revision.is_none());
    }

    #[test]
    fn malformed_and_unknown_requests_are_sanitized() {
        let mut core = BrowserCore::new(tempfile::tempdir().unwrap().path().to_path_buf());
        assert!(core.dispatch("not json").contains("invalid-request"));
        assert!(
            core.dispatch(r#"{"command":"pairing"}"#)
                .contains("unknown-command")
        );
    }

    #[test]
    fn unread_batches_and_read_batch_dispatch_through_the_bounded_core_api() {
        let root = tempfile::tempdir().unwrap();
        let vault = VaultId::new();
        let device = DeviceId::new();
        let mut core = BrowserCore::new(root.path().to_path_buf());
        open(&mut core, vault, device, [7; 32]);
        let profile = KeyProfile::new(vault.0, 1).unwrap();
        let header = create_vault_check_header(
            &derive_root_key("passphrase", &profile).unwrap(),
            profile.clone(),
        )
        .unwrap();
        value(&core.dispatch(
            &json!({"command":"unlock","args":{"profile":profile,"header":header,"passphrase":"passphrase"}}).to_string(),
        ));
        let message = core
            .client()
            .unwrap()
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+15555550101".into(),
                body: "unread".into(),
                provider_message_id: Some("mark-all-read".into()),
                imported: false,
            })
            .unwrap();

        assert_eq!(
            value(&core.dispatch(r#"{"command":"unread_message_batches","args":{}}"#)),
            json!([[message.message_id.to_string()]])
        );
        assert_eq!(
            value(&core.dispatch(
                &json!({"command":"mark_read_batch","args":{"messageIds":[message.message_id.to_string()]}}).to_string(),
            )),
            json!("1")
        );
        assert_eq!(
            value(&core.dispatch(
                &json!({"command":"mark_read_batch","args":{"messageIds":[message.message_id.to_string()]}}).to_string(),
            )),
            json!("0")
        );
        let rejected: Value = serde_json::from_str(
            &core.dispatch(r#"{"command":"unread_message_batches","args":{"unexpected":true}}"#),
        )
        .unwrap();
        assert_eq!(rejected["ok"], false);
        assert_eq!(rejected["error"]["code"], "invalid-request");
        let invalid_id: Value = serde_json::from_str(
            &core.dispatch(r#"{"command":"mark_read_batch","args":{"messageIds":["not-an-id"]}}"#),
        )
        .unwrap();
        assert_eq!(invalid_id["ok"], false);
        assert_eq!(invalid_id["error"]["code"], "invalid-request");
        let oversized = (0..1001)
            .map(|_| MessageId::new().to_string())
            .collect::<Vec<_>>();
        let oversized: Value = serde_json::from_str(&core.dispatch(
            &json!({"command":"mark_read_batch","args":{"messageIds":oversized}}).to_string(),
        ))
        .unwrap();
        assert_eq!(oversized["ok"], false);
        assert_eq!(oversized["error"]["code"], "core");
    }

    #[test]
    fn search_and_message_window_commands_are_typed_read_only_routes_and_locked_fail_closed() {
        let root = tempfile::tempdir().unwrap();
        let vault = VaultId::new();
        let device = DeviceId::new();
        let mut core = BrowserCore::new(root.path().to_path_buf());
        open(&mut core, vault, device, [7; 32]);

        for request in [
            json!({"command":"search_local","args":{"query":"hello"}}),
            json!({"command":"load_message_window","args":{"direction":"refresh","conversationId":ConversationId::new(),"messageIds":[]}}),
        ] {
            let response: Value =
                serde_json::from_str(&core.dispatch(&request.to_string())).unwrap();
            assert_eq!(response["error"]["code"], "locked");
        }
        let malformed: Value = serde_json::from_str(
            &core.dispatch(r#"{"command":"advance_search_index","args":{"budgetRows":"100"}}"#),
        )
        .unwrap();
        assert_eq!(malformed["error"]["code"], "invalid-request");
    }

    #[test]
    fn snapshot_follows_conversation_redirects_and_draft_ghosts() {
        let root = tempfile::tempdir().unwrap();
        let vault = VaultId::new();
        let mut browser = BrowserCore::new(root.path().to_path_buf());
        open(&mut browser, vault, DeviceId::new(), [7; 32]);
        let profile = KeyProfile::new(vault.0, 1).unwrap();
        let header = create_vault_check_header(
            &derive_root_key("passphrase", &profile).unwrap(),
            profile.clone(),
        )
        .unwrap();
        value(&browser.dispatch(&json!({"command":"unlock","args":{"profile":profile,"header":header,"passphrase":"passphrase"}}).to_string()));
        let client = browser.client().unwrap();
        let survivor = client
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+15555550101".into(),
                body: "history".into(),
                provider_message_id: Some("redirect-test".into()),
                imported: false,
            })
            .unwrap()
            .conversation_id;
        let ghost = client.create_compose_draft(None).unwrap().conversation_id;
        let source = ConversationId::new();
        let missing = ConversationId::new();
        let db = rusqlite::Connection::open(root.path().join("client.db")).unwrap();
        db.execute_batch(
            "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
        )
        .unwrap();
        for (from, to) in [
            (ghost, survivor),
            (source, survivor),
            (missing, ConversationId::new()),
        ] {
            db.execute(
                "INSERT INTO conversation_merges(source_id, target_id) VALUES(?, ?)",
                rusqlite::params![from.to_string(), to.to_string()],
            )
            .unwrap();
        }
        for from in [ghost, source] {
            let snapshot = value(&browser.dispatch(
                &json!({"command":"snapshot","args":{"conversationId":from}}).to_string(),
            ));
            assert_eq!(snapshot["activeConversationId"], survivor.to_string());
            assert_eq!(snapshot["requestedRedirect"]["from"], from.to_string());
            assert_eq!(snapshot["requestedRedirect"]["to"], survivor.to_string());
        }
        let snapshot = value(&browser.dispatch(
            &json!({"command":"snapshot","args":{"conversationId":missing}}).to_string(),
        ));
        assert!(snapshot["activeConversationId"].is_null());
        assert!(snapshot.get("requestedRedirect").is_none());
    }

    #[test]
    fn sqlcipher_search_and_refresh_window_return_canonical_views() {
        let root = tempfile::tempdir().unwrap();
        let vault = VaultId::new();
        let device = DeviceId::new();
        let mut core = BrowserCore::new(root.path().to_path_buf());
        open(&mut core, vault, device, [7; 32]);
        let profile = KeyProfile::new(vault.0, 1).unwrap();
        let header = create_vault_check_header(
            &derive_root_key("passphrase", &profile).unwrap(),
            profile.clone(),
        )
        .unwrap();
        value(&core.dispatch(&json!({"command":"unlock","args":{"profile":profile,"header":header,"passphrase":"passphrase"}}).to_string()));
        let message = core
            .client()
            .unwrap()
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+15555550101".into(),
                body: "needle message".into(),
                provider_message_id: Some("search-window".into()),
                imported: false,
            })
            .unwrap();

        let search = value(&core.dispatch(
            &json!({"command":"search_local","args":{"query":"needle","kind":"message","limit":1}}).to_string(),
        ));
        assert_eq!(search["items"][0]["kind"], "message");
        assert_eq!(
            search["items"][0]["messageId"],
            message.message_id.to_string()
        );
        let window = value(&core.dispatch(
            &json!({"command":"load_message_window","args":{"direction":"refresh","conversationId":message.conversation_id,"messageIds":[message.message_id]}}).to_string(),
        ));
        assert_eq!(
            window["conversationId"],
            message.conversation_id.to_string()
        );
        assert_eq!(window["messages"].as_array().unwrap().len(), 1);

        let full = value(
            &core.dispatch(
                &json!({"command":"snapshot","args":{"conversationId":message.conversation_id}})
                    .to_string(),
            ),
        );
        let metadata = value(&core.dispatch(
            &json!({"command":"snapshot","args":{"conversationId":message.conversation_id,"metadataOnly":true}})
                .to_string(),
        ));
        let full_conversation = full["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|conversation| conversation["id"] == message.conversation_id.to_string())
            .unwrap();
        let metadata_conversation = metadata["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|conversation| conversation["id"] == message.conversation_id.to_string())
            .unwrap();
        for field in ["name", "preview", "participants"] {
            assert_eq!(metadata_conversation[field], full_conversation[field]);
        }
        assert!(
            metadata_conversation["messages"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        let invalid_metadata: Value = serde_json::from_str(
            &core.dispatch(r#"{"command":"snapshot","args":{"metadataOnly":"true"}}"#),
        )
        .unwrap();
        assert_eq!(invalid_metadata["error"]["code"], "invalid-request");
    }

    #[test]
    fn host_context_accepts_all_scheduler_connection_classifications() {
        let mut core = BrowserCore::new(tempfile::tempdir().unwrap().path().to_path_buf());
        for connection in ["connected", "offline", "revoked", "key-mismatch", "error"] {
            value(&core.dispatch(
                &json!({"command":"set_host_context","args":{"connection":connection}}).to_string(),
            ));
        }
    }

    #[test]
    fn generated_enrollment_secret_is_private_and_has_six_words() {
        let mut core = BrowserCore::new(tempfile::tempdir().unwrap().path().to_path_buf());
        let public: Value = serde_json::from_str(
            &core.dispatch(r#"{"command":"enrollment_generate_secret","args":{}}"#),
        )
        .unwrap();
        assert_eq!(public["ok"], false);
        assert_eq!(public["error"]["code"], "unknown-command");

        let private: Value = serde_json::from_str(
            &core.dispatch(r#"{"command":"_worker_enrollment_generate_secret","args":{}}"#),
        )
        .unwrap();
        assert_eq!(private["ok"], true);
        let passphrase = private["value"]["passphrase"].as_str().unwrap();
        assert_eq!(passphrase.split_whitespace().count(), 6);
        assert!(peppy_crypto::passphrase::passphrase_acceptable(passphrase));
    }

    #[test]
    fn ffi_round_trip_returns_a_nul_terminated_error() {
        let request = br#"{"command":"not-supported","args":{}}"#;
        let pointer = peppy_browser_alloc(request.len());
        assert!(!pointer.is_null());
        // SAFETY: `pointer` is an allocation of `request.len()` bytes from this module.
        unsafe { std::ptr::copy_nonoverlapping(request.as_ptr(), pointer, request.len()) };
        let response = unsafe { peppy_browser_dispatch(pointer, request.len()) };
        assert!(!response.is_null());
        // SAFETY: response is a NUL-terminated C string returned by this module.
        let text = unsafe { std::ffi::CStr::from_ptr(response.cast()) }
            .to_str()
            .unwrap();
        assert!(text.contains("unknown-command"));
        // SAFETY: these pointers are returned by their corresponding allocation functions.
        unsafe { peppy_browser_free_request(pointer, request.len()) };
        // SAFETY: response is returned by `peppy_browser_dispatch`.
        unsafe { peppy_browser_free_response(response) };
    }

    #[test]
    fn a_poisoned_owner_cannot_be_mistaken_for_a_handled_request_error() {
        let root = tempfile::tempdir().unwrap();
        let owner = Mutex::new(BrowserCore::new(root.path().to_owned()));
        let _ = std::panic::catch_unwind(|| {
            let _guard = owner.lock().unwrap();
            panic!("fixture owner trap");
        });
        let result: Value =
            serde_json::from_str(&dispatch_to_owner(&owner, r#"{"command":"snapshot"}"#)).unwrap();
        assert_eq!(result["ok"], false);
        assert_eq!(result["error"]["code"], "core-poisoned");
        assert!(!result.to_string().contains("fixture owner trap"));
    }

    #[test]
    fn real_sqlcipher_open_unlock_send_and_wrong_key_refusal() {
        let root = tempfile::tempdir().unwrap();
        let vault = VaultId::new();
        let device = DeviceId::new();
        let mut core = BrowserCore::new(root.path().to_path_buf());
        assert!(core.dispatch(&json!({"command":"open","args":{"vaultId":vault,"deviceId":device,"databaseKey":vec![7; 32],"origin":"https://user:secret@peppy.test/","deviceRole":"device"}}).to_string()).contains("invalid-request"));
        open(&mut core, vault, device, [7; 32]);
        let profile = KeyProfile::new(vault.0, 1).unwrap();
        let header = create_vault_check_header(
            &derive_root_key("passphrase", &profile).unwrap(),
            profile.clone(),
        )
        .unwrap();
        value(&core.dispatch(&json!({"command":"unlock","args":{"profile":profile,"header":header,"passphrase":"passphrase"}}).to_string()));
        test_support::settle_setup_capability(core.client().unwrap(), &profile, "passphrase");
        value(&core.dispatch(&json!({"command":"set_host_context","args":{"connection":"connected","origin":"https://peppy.test/","deviceRole":"device","gateways":[{"id":device,"name":"Gateway","simId":"sim-1","online":true,"simulated":true,"supportsSms":true,"supportsMms":true}]}}).to_string()));
        let draft = value(&core.dispatch(&json!({"command":"save_draft","args":{"id":"","conversationId":"","text":"hello","recipientIds":["+15555550100"],"attachmentIds":[],"gatewayId":device,"simId":"sim-1","expectedRevision":"0"}}).to_string()));
        let sent = value(&core.dispatch(&json!({"command":"send_draft","args":{"id":draft["id"],"conversationId":draft["conversationId"],"text":draft["text"],"recipientIds":draft["recipientIds"],"attachmentIds":draft["attachmentIds"],"gatewayId":device,"simId":"sim-1","expectedRevision":draft["revision"]}}).to_string()));
        assert_eq!(sent["status"], "queued-local");
        assert_eq!(core.client().unwrap().pending_outbox().unwrap().len(), 1);
        let conversation = core
            .client()
            .unwrap()
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+15555550101".into(),
                body: "0".into(),
                provider_message_id: Some("history-0".into()),
                imported: false,
            })
            .unwrap()
            .conversation_id;
        for index in 1..52 {
            core.client()
                .unwrap()
                .capture_incoming(IncomingSms {
                    conversation_id: Some(conversation),
                    sender_address: "+15555550101".into(),
                    body: index.to_string(),
                    provider_message_id: Some(format!("history-{index}")),
                    imported: false,
                })
                .unwrap();
        }
        let initial = value(&core.dispatch(
            &json!({"command":"snapshot","args":{"conversationId":conversation}}).to_string(),
        ));
        assert_eq!(
            initial["syncProgress"],
            json!({
                "phase": "current",
                "receivedThrough": "0",
                "processedThrough": "0",
            })
        );
        let view = initial["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|view| view["id"] == conversation.to_string())
            .unwrap();
        assert_eq!(
            view["messages"].as_array().unwrap().len(),
            HISTORY_PAGE_SIZE
        );
        assert_eq!(view["hasOlderMessages"], true);
        let anchor = view["messages"][0]["id"].as_str().unwrap();
        let page = value(&core.dispatch(
            &json!({"command":"load_history","args":{"conversationId":conversation,"beforeMessageId":anchor}}).to_string(),
        ));
        assert_eq!(page["messages"].as_array().unwrap().len(), 2);
        assert_eq!(page["hasMore"], false);
        let refreshed = value(&core.dispatch(
            &json!({"command":"snapshot","args":{"conversationId":conversation,"historyFromMessageId":anchor}}).to_string(),
        ));
        let refreshed_view = refreshed["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|view| view["id"] == conversation.to_string())
            .unwrap();
        assert_eq!(refreshed_view["hasOlderMessages"], true);
        let missing: Value = serde_json::from_str(&core.dispatch(
            &json!({"command":"load_history","args":{"conversationId":conversation,"beforeMessageId":Uuid::new_v4()}}).to_string(),
        ))
        .unwrap();
        assert_eq!(missing["ok"], false);
        value(&core.dispatch(r#"{"command":"close"}"#));
        assert!(core.dispatch(&json!({"command":"open","args":{"vaultId":vault,"deviceId":device,"databaseKey":vec![8; 32],"origin":"https://peppy.test/","deviceRole":"device"}}).to_string()).contains("database-key-mismatch"));
    }

    #[test]
    fn draft_snapshot_and_cas_match_the_existing_ui_contract() {
        let root = tempfile::tempdir().unwrap();
        let mut core = BrowserCore::new(root.path().to_owned());
        let vault = VaultId::new();
        let device = DeviceId::new();
        open(&mut core, vault, device, [7; 32]);
        let profile = KeyProfile::new(vault.0, 1).unwrap();
        let header = create_vault_check_header(
            &derive_root_key("passphrase", &profile).unwrap(),
            profile.clone(),
        )
        .unwrap();
        value(&core.dispatch(
            &json!({"command":"unlock","args":{"profile":profile,"header":header,"passphrase":"passphrase"}}).to_string(),
        ));
        let draft = value(&core.dispatch(&json!({"command":"save_draft","args":{"id":"","conversationId":"","text":"keep this draft","recipientIds":["+15555550100"],"attachmentIds":[],"gatewayId":device,"simId":"sim-1","expectedRevision":"0"}}).to_string()));
        let snapshot = value(&core.dispatch(r#"{"command":"snapshot"}"#));
        assert_eq!(snapshot["conversations"][0]["id"], draft["conversationId"]);
        assert_eq!(snapshot["conversations"][0]["name"], "+15555550100");
        assert_eq!(
            snapshot["conversations"][0]["preview"],
            "Draft: keep this draft"
        );
        let update = json!({"id":draft["id"],"conversationId":draft["conversationId"],"text":"edited","recipientIds":["+15555550100"],"attachmentIds":[],"expectedRevision":draft["revision"]});
        let saved =
            value(&core.dispatch(&json!({"command":"save_draft","args":update}).to_string()));
        assert_eq!(saved["gatewayId"], device.to_string());
        assert_eq!(saved["simId"], "sim-1");
        let stale: Value = serde_json::from_str(
            &core.dispatch(&json!({"command":"save_draft","args":update}).to_string()),
        )
        .unwrap();
        assert_eq!(stale["error"]["code"], "stale-draft");
        assert_eq!(stale["error"]["currentRevision"], saved["revision"]);
        let mut wrong_conversation = update;
        wrong_conversation["expectedRevision"] = saved["revision"].clone();
        wrong_conversation["conversationId"] = json!(ConversationId::new());
        let rejected: Value = serde_json::from_str(
            &core.dispatch(&json!({"command":"save_draft","args":wrong_conversation}).to_string()),
        )
        .unwrap();
        assert_eq!(rejected["ok"], false);
        assert_eq!(
            core.client()
                .unwrap()
                .compose_draft(DraftId::from_str(saved["id"].as_str().unwrap()).unwrap())
                .unwrap()
                .unwrap()
                .revision
                .to_string(),
            saved["revision"].as_str().unwrap()
        );
    }

    #[test]
    fn dispatch_marks_only_the_current_pending_draft_push_attempt() {
        let root = tempfile::tempdir().unwrap();
        let mut core = BrowserCore::new(root.path().to_owned());
        let vault = VaultId::new();
        let device = DeviceId::new();
        open(&mut core, vault, device, [7; 32]);
        let profile = KeyProfile::new(vault.0, 1).unwrap();
        let header = create_vault_check_header(
            &derive_root_key("passphrase", &profile).unwrap(),
            profile.clone(),
        )
        .unwrap();
        value(&core.dispatch(
            &json!({"command":"unlock","args":{"profile":profile,"header":header,"passphrase":"passphrase"}}).to_string(),
        ));
        value(
            &core.dispatch(
                r#"{"command":"_worker_draft_sync_supported","args":{"supported":true}}"#,
            ),
        );
        value(
            &core
                .dispatch(r#"{"command":"_worker_draft_finish_bootstrap","args":{"draftIds":[]}}"#),
        );
        let draft = core
            .client()
            .unwrap()
            .recipientless_compose_draft()
            .unwrap();
        let first = core
            .client()
            .unwrap()
            .save_compose_draft(
                draft.draft_id,
                draft.revision,
                ComposeDraftUpdate {
                    group_name: None,
                    text: "first pending".into(),
                    recipients: vec!["+15555550100".into()],
                    attachment_ids: vec![],
                    route: None,
                },
            )
            .unwrap();
        let current =
            value(&core.dispatch(r#"{"command":"_worker_draft_pending_pushes","args":{}}"#));
        let first_revision = current["pushes"][0]["revisionId"]
            .as_str()
            .unwrap()
            .to_owned();

        let updated = core
            .client()
            .unwrap()
            .save_compose_draft(
                first.draft_id,
                first.revision,
                ComposeDraftUpdate {
                    group_name: None,
                    text: "updated".into(),
                    recipients: vec!["+15555550100".into()],
                    attachment_ids: vec![],
                    route: None,
                },
            )
            .unwrap();
        let pushes =
            value(&core.dispatch(r#"{"command":"_worker_draft_pending_pushes","args":{}}"#));
        let current_revision = pushes["pushes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|push| push["revisionId"] != first_revision)
            .unwrap()["revisionId"]
            .as_str()
            .unwrap();

        let stale: Value = serde_json::from_str(&core.dispatch(&json!({"command":"_worker_draft_mark_push_attempt","args":{"draftId":updated.draft_id,"revisionId":first_revision}}).to_string())).unwrap();
        assert_eq!(stale["ok"], true);
        assert_eq!(stale["value"]["attempted"], false);
        assert_eq!(
            value(&core.dispatch(&json!({"command":"_worker_draft_mark_push_attempt","args":{"draftId":updated.draft_id,"revisionId":current_revision}}).to_string()))["attempted"],
            true
        );
    }

    #[test]
    fn initial_blank_save_reuses_the_recipientless_draft_without_overwriting_it() {
        let root = tempfile::tempdir().unwrap();
        let mut core = BrowserCore::new(root.path().to_owned());
        let device = DeviceId::new();
        open(&mut core, VaultId::new(), device, [7; 32]);

        let initial = value(&core.dispatch(
            r#"{"command":"save_draft","args":{"id":"","conversationId":"","text":"","recipientIds":[],"attachmentIds":[],"expectedRevision":"0"}}"#,
        ));
        let saved = value(&core.dispatch(
            &json!({"command":"save_draft","args":{"id":initial["id"],"conversationId":initial["conversationId"],"text":"keep this","recipientIds":[],"attachmentIds":[],"expectedRevision":initial["revision"]}}).to_string(),
        ));
        let reopened = value(&core.dispatch(
            r#"{"command":"save_draft","args":{"id":"","conversationId":"","text":"","recipientIds":[],"attachmentIds":[],"expectedRevision":"0"}}"#,
        ));

        assert_eq!(reopened["id"], saved["id"]);
        assert_eq!(reopened["text"], "keep this");
        let text_reopen: Value = serde_json::from_str(&core.dispatch(
            r#"{"command":"save_draft","args":{"id":"","conversationId":"","text":"new content","recipientIds":[],"attachmentIds":[],"expectedRevision":"0"}}"#,
        ))
        .unwrap();
        assert_eq!(text_reopen["error"]["code"], "draft-moved");
        assert_eq!(text_reopen["error"]["draftId"], saved["id"]);
        assert_eq!(
            text_reopen["error"]["conversationId"],
            saved["conversationId"]
        );
        let snapshot = value(&core.dispatch(r#"{"command":"snapshot"}"#));
        assert_eq!(snapshot["conversations"][0]["recipientlessDraft"], true);
        assert_eq!(snapshot["conversations"][0]["draftOnly"], true);
    }

    #[test]
    fn compose_intent_dispatch_preserves_established_conversation() {
        let root = tempfile::tempdir().unwrap();
        let mut core = BrowserCore::new(root.path().to_owned());
        open(&mut core, VaultId::new(), DeviceId::new(), [7; 32]);
        let conversation = core
            .client()
            .unwrap()
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+15555550101".into(),
                body: "history".into(),
                provider_message_id: Some("intent-test".into()),
                imported: false,
            })
            .unwrap()
            .conversation_id;
        let draft = value(&core.dispatch(&json!({"command":"begin_compose_intent","args":{"conversationId":conversation,"recipientIds":["+15555550101"]}}).to_string()));
        let snapshot = value(&core.dispatch(r#"{"command":"snapshot"}"#));
        assert_eq!(snapshot["conversations"][0]["composeIntent"], true);
        assert_eq!(snapshot["conversations"][0]["draftOnly"], false);
        value(&core.dispatch(&json!({"command":"end_compose_intent","args":{"id":draft["id"],"conversationId":conversation,"expectedRevision":draft["revision"]}}).to_string()));
        let snapshot = value(&core.dispatch(r#"{"command":"snapshot"}"#));
        assert_eq!(snapshot["conversations"][0]["composeIntent"], false);
    }

    #[test]
    fn member_change_dispatch_refuses_unavailable_owner() {
        let root = tempfile::tempdir().unwrap();
        let mut core = BrowserCore::new(root.path().to_owned());
        open(&mut core, VaultId::new(), DeviceId::new(), [7; 32]);
        let result = value(&core.dispatch(&json!({"command":"request_group_member_change","args":{"conversationId":ConversationId::new(),"action":"add","member":"+15555550101"}}).to_string()));
        assert_eq!(result["accepted"], false);
        assert_eq!(result["reason"], "group_unavailable");
    }

    #[test]
    fn member_change_requires_gateway_and_dispatches_admission_and_dismissal() {
        let root = tempfile::tempdir().unwrap();
        let vault = VaultId::new();
        let gateway = DeviceId::new();
        let mut core = BrowserCore::new(root.path().to_owned());
        open(&mut core, vault, gateway, [7; 32]);
        let profile = KeyProfile::new(vault.0, 1).unwrap();
        let header = create_vault_check_header(
            &derive_root_key("passphrase", &profile).unwrap(),
            profile.clone(),
        )
        .unwrap();
        value(&core.dispatch(&json!({"command":"unlock","args":{"profile":profile,"header":header,"passphrase":"passphrase"}}).to_string()));
        let conversation = ConversationId::new();
        let client = core.client().unwrap();
        client
            .queue_mms(
                peppy_client_core::OutgoingMms {
                    conversation_id: conversation,
                    recipients: vec!["+14155552671".into(), "+14155552672".into()],
                    body: "history".into(),
                    attachment_ids: vec![],
                    subject: None,
                },
                peppy_client_core::GatewayRoute::Carrier {
                    gateway_device_id: gateway,
                    subscription_id: "sim".into(),
                },
            )
            .unwrap();
        let participants = [
            ("+14155550100", true),
            ("+14155552671", false),
            ("+14155552672", false),
        ]
        .into_iter()
        .map(|(number, own)| {
            json!({
                "participant_id": format!("p-{number}"), "identifier_type": 1,
                "raw_number": number, "formatted_number": number,
                "participant_id_present": true, "number_present": true,
                "visible": true, "self": own, "canonical_address": number,
                "canonical_address_present": true, "display_name": ""
            })
        })
        .collect::<Vec<_>>();
        let snapshot = json!({
            "code":"conversation_candidate_snapshot", "snapshot_token":"1:2:1",
            "generation":1, "stream_epoch":2, "revision":1, "run_incarnation":"run",
            "pairing_evidence_id":"pairing", "complete":true,
            "conversations":[{"google_conversation_id":"group", "conversation_type":2,
                "conversation_status":1, "classification":"eligible", "group":true,
                "visible_non_self_count":2, "last_message_ms":1000, "participants":participants,
                "name":"Group", "is_group_chat":true, "read_only":false,
                "invisible_participant_count":0, "member_digest":"digest"}]
        })
        .to_string();
        assert_eq!(
            client
                .ingest_group_candidates(&snapshot, 1000)
                .unwrap()
                .linked,
            1
        );
        client.publish_group_member_change_capability(true).unwrap();
        let browser_device = DeviceId::new();
        core.device_id = Some(browser_device);
        let request = |member: &str| {
            json!({"command":"request_group_member_change","args":{"conversationId":conversation,"action":"add","member":member}}).to_string()
        };
        let before = core.client().unwrap().pending_outbox_count().unwrap();
        let projected = value(&core.dispatch(r#"{"command":"snapshot"}"#));
        assert_eq!(
            projected["conversations"][0]["group"]["canChangeMembers"],
            false
        );
        assert_eq!(
            value(&core.dispatch(&request("+14155552673")))["reason"],
            "group_unavailable"
        );
        assert_eq!(
            core.client().unwrap().pending_outbox_count().unwrap(),
            before
        );
        value(&core.dispatch(&json!({"command":"_worker_apply_server_context","args":{
            "connection":"connected","devices":{"devices":[{"device_id":browser_device,"role":"device","revoked":false},{"device_id":gateway,"role":"device","revoked":false}]},
            "capabilities":{"capabilities":[{"device_id":gateway,"simulator":false,"capabilities":{"sims":[{"subscription_id":"sim","sms":"available","mms":"available"}]}}]}
        }}).to_string()));
        let before = database_files(root.path());
        assert_eq!(
            value(&core.dispatch(r#"{"command":"snapshot"}"#))["conversations"][0]["group"]["canChangeMembers"],
            false
        );
        assert_eq!(
            value(&core.dispatch(&request("+14155552673")))["reason"],
            "group_unavailable"
        );
        assert_eq!(database_files(root.path()), before);
        value(&core.dispatch(&json!({"command":"_worker_apply_server_context","args":{
            "connection":"connected","devices":{"devices":[{"device_id":browser_device,"role":"device","revoked":false},{"device_id":gateway,"role":"gateway","revoked":false}]},
            "capabilities":{"capabilities":[{"device_id":gateway,"simulator":false,"capabilities":{"sims":[{"subscription_id":"sim","sms":"available","mms":"available"}]}}]}
        }}).to_string()));
        let before_snapshot = database_files(root.path());
        let projected = value(&core.dispatch(r#"{"command":"snapshot"}"#));
        assert_eq!(database_files(root.path()), before_snapshot);
        assert_eq!(
            projected["conversations"][0]["group"]["canChangeMembers"],
            true
        );
        assert_eq!(
            value(&core.dispatch(&request("+14155552671")))["reason"],
            "already_member"
        );
        value(&core.dispatch(
            r#"{"command":"_worker_apply_server_context","args":{"connection":"offline"}}"#,
        ));
        assert_eq!(
            value(&core.dispatch(r#"{"command":"snapshot"}"#))["conversations"][0]["group"]["canChangeMembers"],
            true
        );
        assert_eq!(
            value(&core.dispatch(&request("+14155552671")))["reason"],
            "already_member"
        );
        value(&core.dispatch(
            r#"{"command":"_worker_apply_server_context","args":{"connection":"error"}}"#,
        ));
        assert_eq!(
            value(&core.dispatch(r#"{"command":"snapshot"}"#))["conversations"][0]["group"]["canChangeMembers"],
            false
        );
        assert_eq!(
            value(&core.dispatch(&request("+14155552671")))["reason"],
            "group_unavailable"
        );
        value(&core.dispatch(&json!({"command":"_worker_apply_server_context","args":{
            "connection":"connected","devices":{"devices":[{"device_id":browser_device,"role":"device","revoked":false},{"device_id":gateway,"role":"gateway","revoked":false}]},
            "capabilities":{"capabilities":[{"device_id":gateway,"simulator":false,"capabilities":{"sims":[{"subscription_id":"sim","sms":"available","mms":"available"}]}}]}
        }}).to_string()));
        let accepted = value(&core.dispatch(&request("+14155552673")));
        assert_eq!(accepted["accepted"], true);
        let request_id = accepted["requestId"].as_str().unwrap();
        let sending: Value = serde_json::from_str(
            &core.dispatch(
                &json!({"command":"dismiss_group_member_change","args":{"requestId":request_id}})
                    .to_string(),
            ),
        )
        .unwrap();
        assert_eq!(sending["error"]["code"], "invalid-request");
        let db = rusqlite::Connection::open(root.path().join("client.db")).unwrap();
        db.execute_batch(
            "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
        )
        .unwrap();
        db.execute("UPDATE group_member_change_requests SET state='not_done', refusal='busy' WHERE request_id=?", [request_id]).unwrap();
        value(
            &core.dispatch(
                &json!({"command":"dismiss_group_member_change","args":{"requestId":request_id}})
                    .to_string(),
            ),
        );
        assert!(
            core.client()
                .unwrap()
                .own_group_member_changes(conversation)
                .unwrap()
                .is_empty()
        );
        value(&core.dispatch(&json!({"command":"_worker_apply_server_context","args":{
            "connection":"connected","devices":{"devices":[{"device_id":browser_device,"role":"device","revoked":false},{"device_id":gateway,"role":"gateway","revoked":true}]},
            "capabilities":{"capabilities":[]}
        }}).to_string()));
        let projected = value(&core.dispatch(r#"{"command":"snapshot"}"#));
        assert_eq!(
            projected["conversations"][0]["group"]["canChangeMembers"],
            false
        );
        assert_eq!(
            value(&core.dispatch(&request("+14155552674")))["reason"],
            "group_unavailable"
        );
    }

    #[test]
    fn dismiss_member_change_dispatch_validates_request_id() {
        let root = tempfile::tempdir().unwrap();
        let mut core = BrowserCore::new(root.path().to_owned());
        open(&mut core, VaultId::new(), DeviceId::new(), [7; 32]);
        let response: Value = serde_json::from_str(&core.dispatch(
            r#"{"command":"dismiss_group_member_change","args":{"requestId":"invalid"}}"#,
        ))
        .unwrap();
        assert_eq!(response["error"]["code"], "invalid-request");
    }

    #[test]
    fn end_compose_intent_dispatch_returns_historyless_draft_to_origin() {
        let root = tempfile::tempdir().unwrap();
        let mut core = BrowserCore::new(root.path().to_owned());
        open(&mut core, VaultId::new(), DeviceId::new(), [7; 32]);
        let origin = core
            .client()
            .unwrap()
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+15555550101".into(),
                body: "history".into(),
                provider_message_id: Some("intent-return".into()),
                imported: false,
            })
            .unwrap()
            .conversation_id;
        let draft = value(&core.dispatch(
            r#"{"command":"save_draft","args":{"id":"","conversationId":"","text":"keep","recipientIds":["+15555550102"],"attachmentIds":[],"expectedRevision":"0"}}"#,
        ));
        let invalid_begin: Value = serde_json::from_str(&core.dispatch(&json!({"command":"begin_compose_intent","args":{"conversationId":draft["conversationId"],"recipientIds":["+15555550102"]}}).to_string())).unwrap();
        assert_eq!(invalid_begin["error"]["code"], "invalid-request");
        for revision in ["01", "+1", "", "x", "18446744073709551616"] {
            let result: Value = serde_json::from_str(&core.dispatch(&json!({"command":"end_compose_intent","args":{"id":draft["id"],"conversationId":draft["conversationId"],"expectedRevision":revision}}).to_string())).unwrap();
            assert_eq!(result["error"]["code"], "invalid-request");
        }
        let invalid_end: Value = serde_json::from_str(&core.dispatch(&json!({"command":"end_compose_intent","args":{"id":draft["id"],"conversationId":draft["conversationId"],"expectedRevision":draft["revision"]}}).to_string())).unwrap();
        assert_eq!(invalid_end["error"]["code"], "invalid-request");
        let stale: Value = serde_json::from_str(&core.dispatch(&json!({"command":"end_compose_intent","args":{"id":draft["id"],"conversationId":draft["conversationId"],"expectedRevision":"999","returnToConversationId":origin}}).to_string())).unwrap();
        assert_eq!(stale["error"]["code"], "stale-draft");
        assert_eq!(stale["error"]["currentRevision"], draft["revision"]);
        let returned = value(&core.dispatch(&json!({"command":"end_compose_intent","args":{"id":draft["id"],"conversationId":draft["conversationId"],"expectedRevision":draft["revision"],"returnToConversationId":origin}}).to_string()));
        assert_eq!(returned["conversationId"], origin.to_string());
        assert_eq!(returned["text"], "keep");
        let moved: Value = serde_json::from_str(&core.dispatch(&json!({"command":"end_compose_intent","args":{"id":draft["id"],"conversationId":draft["conversationId"],"expectedRevision":draft["revision"]}}).to_string())).unwrap();
        assert_eq!(moved["error"]["code"], "draft-moved");
        assert_eq!(moved["error"]["draftId"], returned["id"]);
        assert_eq!(moved["error"]["conversationId"], returned["conversationId"]);
        assert_eq!(moved["error"]["currentRevision"], returned["revision"]);
    }

    #[test]
    fn discard_draft_is_dispatched_and_removes_an_empty_recipientless_row() {
        let root = tempfile::tempdir().unwrap();
        let mut core = BrowserCore::new(root.path().to_owned());
        open(&mut core, VaultId::new(), DeviceId::new(), [7; 32]);
        let draft = value(&core.dispatch(
            r#"{"command":"save_draft","args":{"id":"","conversationId":"","text":"","recipientIds":[],"attachmentIds":[],"expectedRevision":"0"}}"#,
        ));

        value(&core.dispatch(
            &json!({"command":"discard_draft","args":{"id":draft["id"],"conversationId":draft["conversationId"],"expectedRevision":draft["revision"]}}).to_string(),
        ));
        assert!(
            value(&core.dispatch(r#"{"command":"snapshot"}"#))["conversations"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn invalid_new_draft_input_does_not_allocate_a_recipientless_draft() {
        let root = tempfile::tempdir().unwrap();
        let mut core = BrowserCore::new(root.path().to_owned());
        open(&mut core, VaultId::new(), DeviceId::new(), [7; 32]);

        let rejected: Value = serde_json::from_str(&core.dispatch(
            r#"{"command":"save_draft","args":{"id":"","conversationId":"","text":"","recipientIds":["not a phone"],"attachmentIds":[],"expectedRevision":"0"}}"#,
        ))
        .unwrap();

        assert_eq!(rejected["error"]["code"], "invalid-recipient");
        assert!(
            value(&core.dispatch(r#"{"command":"snapshot"}"#))["conversations"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn history_rows_are_never_recipientless_drafts() {
        let root = tempfile::tempdir().unwrap();
        let mut core = BrowserCore::new(root.path().to_owned());
        open(&mut core, VaultId::new(), DeviceId::new(), [7; 32]);
        let client = core.client().unwrap();
        let history = client
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+14155552671".into(),
                body: "history".into(),
                provider_message_id: Some("history-row".into()),
                imported: false,
            })
            .unwrap();
        let source = client.recipientless_compose_draft().unwrap();
        client
            .save_compose_draft(
                source.draft_id,
                source.revision,
                ComposeDraftUpdate {
                    group_name: None,
                    text: "draft".into(),
                    recipients: vec!["+14155552671".into()],
                    ..Default::default()
                },
            )
            .unwrap();

        let snapshot = value(&core.dispatch(r#"{"command":"snapshot"}"#));
        let row = snapshot["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == history.conversation_id.to_string())
            .unwrap();
        assert_eq!(row["recipientlessDraft"], false);
        assert_eq!(row["draftOnly"], false);
        assert_eq!(row["composeIntent"], true);
    }

    #[test]
    fn snapshot_counts_are_exact_past_the_outbox_batch_cap() {
        let root = tempfile::tempdir().unwrap();
        let vault = VaultId::new();
        let device = DeviceId::new();
        let mut core = BrowserCore::new(root.path().to_path_buf());
        open(&mut core, vault, device, [7; 32]);
        let profile = KeyProfile::new(vault.0, 1).unwrap();
        let header = create_vault_check_header(
            &derive_root_key("passphrase", &profile).unwrap(),
            profile.clone(),
        )
        .unwrap();
        value(&core.dispatch(&json!({"command":"unlock","args":{"profile":profile,"header":header,"passphrase":"passphrase"}}).to_string()));
        test_support::settle_setup_capability(core.client().unwrap(), &profile, "passphrase");
        let conversation = ConversationId::new();
        for index in 0..1001 {
            core.client()
                .unwrap()
                .queue_send(
                    OutgoingSms {
                        conversation_id: conversation,
                        recipients: vec!["+15555550100".into()],
                        body: format!("queued {index}"),
                    },
                    GatewayRoute::Carrier {
                        gateway_device_id: device,
                        subscription_id: "sim-1".into(),
                    },
                )
                .unwrap();
        }
        core.client()
            .unwrap()
            .ingest_raw(b"not an envelope", Cursor(1))
            .unwrap();

        let snapshot = value(&core.dispatch(r#"{"command":"snapshot"}"#));
        assert_eq!(snapshot["pendingCount"], 1001);
        assert_eq!(snapshot["quarantineCount"], 1);
        assert!(!snapshot.to_string().contains("not an envelope"));
    }

    #[test]
    fn conversation_only_snapshot_projects_single_thread_parity_redirects_and_not_found() {
        use peppy_client_core::NetworkSeed;
        use peppy_client_core::NotificationCapture;
        use peppy_client_core::networks::payload::{
            NetworkAccountStatus, NetworkConversation, NetworkConversationKind, NetworkDirection,
            NetworkMessage, NetworkPlaceholder, network_conversation_id, network_message_id,
        };

        let root = tempfile::tempdir().unwrap();
        let vault = VaultId::new();
        let device = DeviceId::new();
        let connector = DeviceId::new();
        let mut core = BrowserCore::new(root.path().to_path_buf());
        open(&mut core, vault, device, [7; 32]);
        let profile = KeyProfile::new(vault.0, 1).unwrap();
        let header = create_vault_check_header(
            &derive_root_key("passphrase", &profile).unwrap(),
            profile.clone(),
        )
        .unwrap();
        value(&core.dispatch(
            &json!({"command":"unlock","args":{"profile":profile,"header":header,"passphrase":"passphrase"}}).to_string(),
        ));

        let client = core.client().unwrap();
        let carrier_a = client
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+15555550111".into(),
                body: "alpha".into(),
                provider_message_id: Some("conv-only-alpha".into()),
                imported: false,
            })
            .unwrap()
            .conversation_id;
        let carrier_b = client
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+15555550222".into(),
                body: "bravo".into(),
                provider_message_id: Some("conv-only-bravo".into()),
                imported: false,
            })
            .unwrap()
            .conversation_id;
        client.set_conversation_pinned(carrier_a, true).unwrap();
        let reply_draft = client.create_compose_draft(Some(carrier_a)).unwrap();
        client
            .save_compose_draft(
                reply_draft.draft_id,
                reply_draft.revision,
                ComposeDraftUpdate {
                    group_name: None,
                    text: "replying to alpha".into(),
                    recipients: Vec::new(),
                    attachment_ids: Vec::new(),
                    route: None,
                },
            )
            .unwrap();
        let standalone_draft = client.create_compose_draft(None).unwrap();
        let standalone_draft = client
            .save_compose_draft(
                standalone_draft.draft_id,
                standalone_draft.revision,
                ComposeDraftUpdate {
                    group_name: None,
                    text: "brand new thread".into(),
                    recipients: vec!["+15555550999".into()],
                    attachment_ids: Vec::new(),
                    route: None,
                },
            )
            .unwrap();

        // Seed a network conversation and account state.
        let net_conv = NetworkConversation {
            conversation_id: network_conversation_id("whatsapp", "acct-1", "chat-conv-only"),
            network: "whatsapp".into(),
            account_id: "acct-1".into(),
            remote_ref: "chat-conv-only".into(),
            kind: NetworkConversationKind::Direct,
            title: "Alice WA".into(),
            participants: Vec::new(),
            ephemeral_timer_s: None,
            updated_at_ms: 50,
        };
        {
            let mut seed =
                NetworkSeed::register(client, connector, vec!["whatsapp".into()]).unwrap();
            seed.conversation(net_conv.clone()).unwrap();
            seed.account_state(
                "whatsapp",
                "acct-1",
                NetworkAccountStatus::Connected,
                "Primary WA",
            )
            .unwrap();
            for index in 1..=3 {
                seed.message(NetworkMessage {
                    message_id: network_message_id(
                        "whatsapp",
                        "acct-1",
                        "chat-conv-only",
                        &format!("m{index}"),
                    ),
                    conversation_id: net_conv.conversation_id,
                    conversation_ref: net_conv.remote_ref.clone(),
                    network: "whatsapp".into(),
                    account_id: "acct-1".into(),
                    remote_id: format!("m{index}"),
                    request_id: None,
                    direction: NetworkDirection::Incoming,
                    sender_ref: "alice".into(),
                    sender_name: Some("Alice WA".into()),
                    body: format!("network-{index}"),
                    reply_to_remote_id: None,
                    sent_at_ms: 50 + index,
                    attachments: Vec::new(),
                    placeholder: NetworkPlaceholder::None,
                    imported: false,
                })
                .unwrap();
            }
        }
        // Seed a visible notification, a separate muted app filter, and a dismissal block.
        client
            .capture_notification(NotificationCapture {
                notification_key: "n-1".into(),
                instance: "inst-1".into(),
                package_name: "dev.fixture".into(),
                app_name: "Fixture".into(),
                title: "Notice title".into(),
                text: "Notice text".into(),
                category: None,
                posted_at: 100,
                dismissible: true,
                app_icon_png_base64: None,
                mark_read_supported: false,
            })
            .unwrap();
        client
            .set_app_muted(&device.to_string(), "dev.muted", "Muted", true)
            .unwrap();
        {
            let db = rusqlite::Connection::open(root.path().join("client.db")).unwrap();
            db.execute_batch(
                "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
            )
            .unwrap();
            db.execute(
                "INSERT INTO notification_dismissal_statuses(device_id,blocked_reason,observed_at_ms,key_epoch,producer_sequence) VALUES(?,'other',100,1,1)",
                [device.to_string()],
            )
            .unwrap();
        }

        // Check `is_network_conversation` O(1) helper directly.
        assert!(is_network_conversation(client, &net_conv.conversation_id.to_string()).unwrap());
        assert!(!is_network_conversation(client, &carrier_a.to_string()).unwrap());
        assert!(
            !is_network_conversation(client, &standalone_draft.conversation_id.to_string())
                .unwrap()
        );
        assert!(!is_network_conversation(client, "not-a-uuid").unwrap());

        // Reject invalid `conversationOnly` types and missing/invalid `conversationId` when `conversationOnly: true`.
        for bad_args in [
            json!({"conversationId": carrier_a, "conversationOnly": "true"}),
            json!({"conversationOnly": true}),
            json!({"conversationId": "not-a-uuid", "conversationOnly": true}),
        ] {
            let err: Value = serde_json::from_str(
                &core.dispatch(&json!({"command":"snapshot","args":bad_args}).to_string()),
            )
            .unwrap();
            assert_eq!(err["ok"], false, "{err}");
            assert_eq!(err["error"]["code"], "invalid-request", "{err}");
        }

        // Parity check for carrier_a, net_conv, and standalone_draft between full snapshot and conversationOnly: true.
        for target_id in [
            carrier_a,
            carrier_b,
            net_conv.conversation_id,
            standalone_draft.conversation_id,
        ] {
            let full = value(&core.dispatch(
                &json!({"command":"snapshot","args":{"conversationId":target_id}}).to_string(),
            ));
            assert!(full["conversations"].as_array().unwrap().len() >= 4);
            assert!(!full["appFilters"].as_array().unwrap().is_empty());
            assert!(!full["notifications"].as_array().unwrap().is_empty());
            assert!(
                !full["notificationDismissalBlocks"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );

            let single = value(&core.dispatch(
                &json!({"command":"snapshot","args":{"conversationId":target_id,"conversationOnly":true}}).to_string(),
            ));
            let single_rows = single["conversations"].as_array().unwrap();
            assert_eq!(single_rows.len(), 1, "conversationOnly must project 1 row");
            let expected_row = full["conversations"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == target_id.to_string())
                .unwrap();
            assert_eq!(&single_rows[0], expected_row);
            if target_id == net_conv.conversation_id {
                let bodies: Vec<_> = single_rows[0]["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|message| message["body"].as_str().unwrap())
                    .collect();
                assert_eq!(bodies, ["network-1", "network-2", "network-3"]);
            }
            assert_eq!(single["activeConversationId"], full["activeConversationId"]);
            assert_eq!(single["draft"], full["draft"]);
            assert_eq!(single["encryption"], full["encryption"]);
            assert_eq!(single["connection"], full["connection"]);
            assert_eq!(single["rcsStatus"], full["rcsStatus"]);
            assert_eq!(single["notifications"], json!([]));
            assert_eq!(single["appFilters"], json!([]));
            assert_eq!(single["notificationDismissalBlocks"], json!([]));
        }

        // Redirects: merged carrier conversation, draft ghost merged into carrier, draft-to-draft redirect, and missing conversation.
        let merged_source = ConversationId::new();
        let ghost_draft = core
            .client()
            .unwrap()
            .create_compose_draft(None)
            .unwrap()
            .conversation_id;
        let redirected_draft_source = ConversationId::new();
        let dangling_source = ConversationId::new();
        {
            let db = rusqlite::Connection::open(root.path().join("client.db")).unwrap();
            db.execute_batch(
                "PRAGMA key = \"x'0707070707070707070707070707070707070707070707070707070707070707'\";",
            )
            .unwrap();
            for (from, to) in [
                (merged_source, carrier_a),
                (ghost_draft, carrier_a),
                (redirected_draft_source, standalone_draft.conversation_id),
                (dangling_source, ConversationId::new()),
            ] {
                db.execute(
                    "INSERT INTO conversation_merges(source_id, target_id) VALUES(?, ?)",
                    rusqlite::params![from.to_string(), to.to_string()],
                )
                .unwrap();
            }
        }

        for (from, expected_to) in [
            (merged_source, carrier_a),
            (ghost_draft, carrier_a),
            (redirected_draft_source, standalone_draft.conversation_id),
        ] {
            let redirected = value(&core.dispatch(
                &json!({"command":"snapshot","args":{"conversationId":from,"conversationOnly":true}}).to_string(),
            ));
            assert_eq!(redirected["conversations"].as_array().unwrap().len(), 1);
            assert_eq!(
                redirected["conversations"][0]["id"],
                expected_to.to_string()
            );
            assert_eq!(redirected["activeConversationId"], expected_to.to_string());
            assert_eq!(
                redirected["requestedRedirect"],
                json!({"from": from.to_string(), "to": expected_to.to_string()})
            );
        }

        for missing_id in [ConversationId::new(), dangling_source] {
            let not_found: Value = serde_json::from_str(&core.dispatch(
                &json!({"command":"snapshot","args":{"conversationId":missing_id,"conversationOnly":true}}).to_string(),
            ))
            .unwrap();
            assert_eq!(not_found["ok"], false, "{not_found}");
            assert_eq!(not_found["error"]["code"], "not-found", "{not_found}");
        }
    }

    #[test]
    fn snapshot_falls_back_to_latest_page_when_history_from_message_id_anchor_is_missing() {
        let root = tempfile::tempdir().unwrap();
        let vault = VaultId::new();
        let device = DeviceId::new();
        let mut core = BrowserCore::new(root.path().to_path_buf());
        open(&mut core, vault, device, [7; 32]);
        let profile = KeyProfile::new(vault.0, 1).unwrap();
        let header = create_vault_check_header(
            &derive_root_key("passphrase", &profile).unwrap(),
            profile.clone(),
        )
        .unwrap();
        value(&core.dispatch(
            &json!({"command":"unlock","args":{"profile":profile,"header":header,"passphrase":"passphrase"}}).to_string(),
        ));

        let client = core.client().unwrap().clone();
        let conversation = client
            .capture_incoming(IncomingSms {
                conversation_id: None,
                sender_address: "+15555550333".into(),
                body: "msg-0".into(),
                provider_message_id: Some("anchor-fallback-0".into()),
                imported: false,
            })
            .unwrap()
            .conversation_id;
        for index in 1..55 {
            client
                .capture_incoming(IncomingSms {
                    conversation_id: Some(conversation),
                    sender_address: "+15555550333".into(),
                    body: format!("msg-{index}"),
                    provider_message_id: Some(format!("anchor-fallback-{index}")),
                    imported: false,
                })
                .unwrap();
        }
        let stale_anchor = MessageId::new();

        for conversation_only in [false, true] {
            let snapshot = value(
                &core.dispatch(
                    &json!({
                        "command": "snapshot",
                        "args": {
                            "conversationId": conversation,
                            "historyFromMessageId": stale_anchor,
                            "conversationOnly": conversation_only,
                        }
                    })
                    .to_string(),
                ),
            );
            let row = snapshot["conversations"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == conversation.to_string())
                .unwrap();
            let messages = row["messages"].as_array().unwrap();
            assert_eq!(messages.len(), HISTORY_PAGE_SIZE);
            assert_eq!(row["hasOlderMessages"], true);
            assert_eq!(messages.last().unwrap()["body"], "msg-54");
        }

        let original = client.messages(conversation).unwrap();
        let anchor = original[10].payload.record.message_id;
        let mut scoped = |anchor: MessageId| {
            value(
                &core.dispatch(
                    &json!({"command":"snapshot","args":{"conversationId":conversation,
                "historyFromMessageId":anchor,"conversationOnly":true}})
                    .to_string(),
                ),
            )
        };
        let within_cap = scoped(anchor);
        let row = &within_cap["conversations"][0];
        assert_eq!(row["messages"][0]["id"], anchor.to_string());
        assert_eq!(row["hasOlderMessages"], true);

        for index in 55..=peppy_client_core::MAX_HISTORY_PAGE {
            client
                .capture_incoming(IncomingSms {
                    conversation_id: Some(conversation),
                    sender_address: "+15555550333".into(),
                    body: format!("msg-{index}"),
                    provider_message_id: Some(format!("anchor-fallback-{index}")),
                    imported: false,
                })
                .unwrap();
        }
        let over_cap = scoped(original[0].payload.record.message_id);
        let row = &over_cap["conversations"][0];
        assert_eq!(row["messages"].as_array().unwrap().len(), HISTORY_PAGE_SIZE);
        assert_eq!(row["hasOlderMessages"], true);
        assert_eq!(
            row["messages"].as_array().unwrap().last().unwrap()["body"],
            format!("msg-{}", peppy_client_core::MAX_HISTORY_PAGE)
        );
    }
}
