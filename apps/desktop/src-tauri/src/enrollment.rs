//! Native-only enrollment orchestration. Secrets are collected by native dialogs and never cross IPC.
use crate::{
    credentials::{parse_anchored_import, stored_credential, ImportedCredential},
    dialogs::{self, PassphrasePurpose},
    error::{BridgeError, BridgeResult},
    net::{read_bounded, NetError, MAX_JSON_BYTES},
    origin,
    secure_store::SecretStore,
    AppState,
};
// Sibling test modules (enrollment/computer.rs) reach this through `use super::*`.
#[cfg(test)]
use crate::credentials::parse_credential;
use peppy_client_core::{KeyProfile, VaultCheckHeader};
use peppy_hosted_api::enrollment::{
    self, AdmissionChallenge, ClientKind, DeploymentMode, EnrollmentMethod, EnrollmentRole,
    EnrollmentState, InstanceInfo, InstanceLoginRequest, InvitationCreated, InvitationStatus,
};
use peppy_hosted_client::newenrollment::{EnrollmentClient, NativeEnrollmentIdentity};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, WebviewWindow};
use zeroize::Zeroizing;

const DEVICE_NAME: &str = "Peppy Desktop";
const OWNER_CHECKPOINT_PREFIX: &str = "enrollment-owner:v1:";
const OWNER_SECRET_PREFIX: &str = "enrollment-owner-secret:v1:";
const VAULT_REQUEST_CHECKPOINT_PREFIX: &str = "enrollment-vault-request:v1:";
const VAULT_SECRET_PREFIX: &str = "enrollment-vault-secret:v1:";
const MAX_ERROR_BODY_BYTES: usize = 4 * 1024;

pub(super) mod computer;
mod owner;
mod phone;
mod promote;
mod secrets;
mod view;

pub(crate) use owner::*;
pub(crate) use phone::*;
pub(crate) use promote::*;
pub(crate) use secrets::*;
pub(crate) use view::*;

#[derive(Default)]
pub struct Controller {
    client: Option<EnrollmentClient>,
    origin: Option<String>,
    info: Option<InstanceInfo>,
    admin_session: Option<Zeroizing<String>>,
    /// Peppy Hosted stores a native account session, which takes the place of the admin session.
    hosted_account_session: bool,
    ready: bool,
    owner: bool,
    /// `None` until the active session's gateway registry is known.
    has_gateway: Option<bool>,
    invitation_id: Option<uuid::Uuid>,
    invitation: Option<InvitationStatus>,
    /// First locally verified claimant for this invitation. Never replace the displayed claim.
    claim_pin: Option<(uuid::Uuid, String)>,
    /// A different verified claimant was observed; retain the existing restart recovery state.
    claim_changed: bool,
    invitation_method: Option<EnrollmentMethod>,
    phone_operation_epoch: Option<u64>,
    owner_resume: bool,
    owner_claim_in_flight: usize,
    owner_passphrase: Option<Zeroizing<String>>,
    vault_request_state: Option<String>,
    vault_creation_in_flight: bool,
    computer_claimant: Option<computer::ClaimantState>,
    can_connect_computer: bool,
    new_identity: bool,
    operation_epoch: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnrollmentView {
    mode: &'static str,
    stage: &'static str,
    origin: Option<String>,
    owner: Option<bool>,
    has_gateway: Option<bool>,
    qr_payload: Option<String>,
    verification_code: Option<String>,
    expires_in_seconds: Option<u32>,
    error_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    setup_code_required: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vault_owner_required: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    display_name: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    owner_resume_pending: bool,
    can_connect_computer: bool,
    new_identity: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    computer_claimant: Option<computer::ComputerClaimantView>,
}

impl Controller {
    fn view(&self) -> EnrollmentView {
        let mode = match self.info.as_ref().map(|info| info.mode) {
            Some(DeploymentMode::Hosted) => "hosted",
            _ => "community",
        };
        let pending_request = self
            .client
            .as_ref()
            .and_then(EnrollmentClient::pending_vault_request);
        let stage = match self.info.as_ref() {
            None => "server",
            Some(_)
                if self
                    .invitation
                    .as_ref()
                    .is_some_and(|status| status.state == EnrollmentState::Claimed) =>
            {
                "verify_phone"
            }
            Some(_)
                if self
                    .invitation
                    .as_ref()
                    .is_some_and(|status| status.state == EnrollmentState::Waiting) =>
            {
                "waiting_phone"
            }
            Some(_)
                if self
                    .invitation
                    .as_ref()
                    .is_some_and(|status| status.state == EnrollmentState::Approved) =>
            {
                "phone_approved"
            }
            Some(_)
                if self.invitation.as_ref().is_some_and(|status| {
                    matches!(
                        status.state,
                        EnrollmentState::Confirmed | EnrollmentState::Consumed
                    )
                }) =>
            {
                "phone_connected"
            }
            Some(_)
                if self
                    .invitation
                    .as_ref()
                    .is_some_and(|status| status.state == EnrollmentState::Expired) =>
            {
                "expired"
            }
            Some(_) if self.claim_changed => "expired",
            Some(_) if self.ready => "ready",
            Some(_)
                if matches!(self.vault_request_state.as_deref(), Some("approved"))
                    || (matches!(self.vault_request_state.as_deref(), Some("completed"))
                        && self
                            .client
                            .as_ref()
                            .is_some_and(EnrollmentClient::has_prepared_owner_material)) =>
            {
                "invite_approved"
            }
            Some(_) if matches!(self.vault_request_state.as_deref(), Some("completed")) => "error",
            Some(_) if matches!(self.vault_request_state.as_deref(), Some("denied")) => {
                "invite_denied"
            }
            Some(_) if matches!(self.vault_request_state.as_deref(), Some("expired")) => {
                "invite_expired"
            }
            Some(_) if pending_request.is_some() => "invite_waiting",
            Some(info) if !info.claimed || info.setup_required => "setup",
            Some(_) if self.admin_session.is_some() => "locked",
            Some(info) if info.mode == DeploymentMode::Hosted && self.hosted_account_session => {
                "locked"
            }
            Some(_) => "signin",
        };
        let setup_code_required = self.info.as_ref().and_then(|info| {
            (stage == "setup" && info.mode == DeploymentMode::Community && !info.claimed)
                .then_some(info.setup_required)
        });
        EnrollmentView {
            mode,
            stage,
            origin: self.origin.clone(),
            owner: self.ready.then_some(self.owner),
            has_gateway: self.has_gateway,
            qr_payload: self
                .client
                .as_ref()
                .filter(|_| self.owner)
                .and_then(|client| client.get_qr_payload().ok()),
            verification_code: self.invitation.as_ref().and_then(|status| {
                self.client
                    .as_ref()
                    .and_then(|client| client.phone_sas(serde_json::to_string(status).ok()?).ok())
            }),
            expires_in_seconds: self
                .invitation
                .as_ref()
                .map(|status| status.expires_in_seconds),
            error_code: if self.claim_changed {
                Some("phone-claim-changed".into())
            } else {
                matches!(self.vault_request_state.as_deref(), Some("completed"))
                    .then_some("request_completed_without_material".into())
            },
            setup_code_required,
            vault_owner_required: None,
            display_name: pending_request.map(|(_, _, display_name)| display_name),
            // On a claimed server the earlier attempt is offered from sign-in, so a claim won by
            // someone else never traps the device in setup.
            owner_resume_pending: matches!(stage, "setup" | "signin")
                && self
                    .info
                    .as_ref()
                    .is_some_and(|info| info.mode == DeploymentMode::Community)
                && self.owner_resume,
            can_connect_computer: self.can_connect_computer,
            new_identity: self.new_identity,
            computer_claimant: self
                .computer_claimant
                .as_ref()
                .map(computer::ClaimantState::resume_view),
        }
    }

    fn origin(&self) -> BridgeResult<&str> {
        self.origin
            .as_deref()
            .ok_or_else(|| BridgeError::new("server-required", "Choose a server before enrolling."))
    }
}

use crate::net::origin_http_client as http;

async fn body(response: reqwest::Response) -> BridgeResult<String> {
    if !response.status().is_success() {
        let error_code = read_bounded(response, MAX_ERROR_BODY_BYTES)
            .await
            .ok()
            .and_then(|body| known_claim_error_code(&body));
        return Err(BridgeError::new(
            error_code.unwrap_or("server-rejected"),
            "The server rejected the request.",
        ));
    }
    String::from_utf8(read_bounded(response, MAX_JSON_BYTES).await?).map_err(|_| enrollment_error())
}

fn known_claim_error_code(body: &[u8]) -> Option<&'static str> {
    match serde_json::from_slice::<serde_json::Value>(body)
        .ok()?
        .get("code")?
        .as_str()?
    {
        "invalid_setup_token" => Some("invalid_setup_token"),
        "setup_window_closed" => Some("setup_window_closed"),
        "instance_already_claimed" => Some("instance_already_claimed"),
        "invalid_username" => Some("invalid_username"),
        "username_taken" => Some("username_taken"),
        "vault_owner_required" => Some("vault_owner_required"),
        "vault_not_found" => Some("vault_not_found"),
        "invite_invalid" => Some("invite_invalid"),
        "request_not_found" => Some("request_not_found"),
        "request_not_approved" => Some("request_not_approved"),
        "operation_conflict" => Some("operation_conflict"),
        "active_invitation_limit" => Some("active_invitation_limit"),
        _ => None,
    }
}

async fn post(
    client: &reqwest::Client,
    origin: &str,
    path: &str,
    request: String,
    session: Option<&str>,
    account_session: Option<&str>,
) -> BridgeResult<String> {
    let mut call = client
        .post(format!("{origin}{path}"))
        .header("content-type", "application/json")
        .body(request);
    if let Some(session) = session {
        call = call.header("Peppy-Instance-Session", session);
    }
    let call = attach_account_header(call, origin, account_session)?;
    body(call.send().await.map_err(|_| NetError::Offline)?).await
}

pub(crate) async fn hosted_account_header(
    state: &AppState,
    hosted: &crate::hosted::HostedState,
    destination: &str,
) -> BridgeResult<Option<Zeroizing<String>>> {
    let (hosted_mode, origin) = {
        let controller = state
            .enrollment
            .lock()
            .map_err(|_| BridgeError::host_state())?;
        let hosted_mode = controller
            .info
            .as_ref()
            .is_some_and(|info| info.mode == DeploymentMode::Hosted);
        let origin = hosted_mode
            .then(|| controller.origin().map(str::to_owned))
            .transpose()?;
        (hosted_mode, origin)
    };
    if !hosted_mode {
        return Ok(None);
    }
    if Some(destination) != origin.as_deref() {
        return Err(BridgeError::new(
            "origin-binding",
            "The enrollment destination changed before account authorization.",
        ));
    }
    Ok(Some(
        crate::hosted::enrollment_account_session(state, hosted, destination).await?,
    ))
}

pub(crate) fn attach_account_header(
    request: reqwest::RequestBuilder,
    origin: &str,
    account_session: Option<&str>,
) -> BridgeResult<reqwest::RequestBuilder> {
    let Some(account_session) = account_session else {
        return Ok(request);
    };
    if origin != crate::hosted::hosted_origin()? {
        return Err(BridgeError::new(
            "origin-binding",
            "An account session is only sent to Peppy Hosted.",
        ));
    }
    Ok(request.header("Peppy-Account-Session", account_session))
}

fn device_request(
    session: &crate::session::Session,
    origin: &str,
    request: reqwest::RequestBuilder,
    account_session: Option<&str>,
) -> BridgeResult<reqwest::RequestBuilder> {
    if session.api.origin() != origin {
        return Err(BridgeError::new(
            "origin-binding",
            "A device credential is never sent to another server.",
        ));
    }
    let mut request = request.bearer_auth(session.api.bearer());
    if session
        .attachment_retention_supported
        .load(std::sync::atomic::Ordering::Acquire)
    {
        request = request.header(
            peppy_hosted_api::attachments::ATTACHMENT_RETENTION_PROTOCOL_HEADER,
            peppy_hosted_api::attachments::ATTACHMENT_RETENTION_PROTOCOL_VERSION,
        );
    }
    attach_account_header(request, origin, account_session)
}

pub(super) fn native_identity_credential(
    identity: &NativeEnrollmentIdentity,
) -> BridgeResult<Zeroizing<Vec<u8>>> {
    let metadata = identity.metadata();
    Ok(Zeroizing::new(
        serde_json::to_vec(&ImportedCredential {
            version: 1,
            origin: identity.origin().to_owned(),
            vault_id: metadata.vault_id.to_string(),
            device_id: metadata.device_id.to_string(),
            device_token: identity.device_credential_for_native_secure_store(),
        })
        .map_err(|_| enrollment_error())?,
    ))
}

#[cfg(test)]
mod tests;
