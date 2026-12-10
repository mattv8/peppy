use super::*;
use tauri::State;

/// Only an explicitly discovered, unclaimed community server without a setup requirement is open.
/// Missing, claimed, and non-community state all fail closed to a native setup-token prompt,
/// except resuming this device's own attempt on a claimed server: the server replays a matching
/// operation without checking the setup code.
pub(crate) fn setup_code_required(controller: &std::sync::Mutex<Controller>) -> BridgeResult<bool> {
    let controller = controller.lock().map_err(|_| BridgeError::host_state())?;
    Ok(!matches!(
        controller.info.as_ref(),
        Some(info)
            if info.mode == DeploymentMode::Community
                && ((!info.claimed && !info.setup_required)
                    || (info.claimed && controller.owner_resume))
    ))
}

/// Returns a client usable for joining an existing vault. A restored pending first-owner client
/// cannot join, so it is replaced in memory; its protected checkpoint stays in secure storage and
/// is offered again by the next discovery.
pub(crate) fn admission_client(controller: &mut Controller) -> BridgeResult<&mut EnrollmentClient> {
    if controller.computer_claimant.is_some() {
        return Err(BridgeError::new(
            "enrollment-state",
            "Finish or discard the computer connection first.",
        ));
    }
    let origin = controller.origin()?.to_owned();
    let pending_owner = controller
        .client
        .as_ref()
        .is_some_and(|client| client.is_pending_owner_creation_for_origin(&origin));
    if pending_owner || controller.client.is_none() {
        controller.client = Some(
            EnrollmentClient::new(origin, ClientKind::Desktop, DEVICE_NAME.into())
                .map_err(|_| enrollment_error())?,
        );
        controller.owner_resume = false;
        controller.owner_passphrase = None;
    }
    controller.client.as_mut().ok_or_else(enrollment_error)
}

/// A device identity already unlocked in this app for the selected origin.
pub(crate) enum ExistingIdentity {
    /// Owner identity; its protected vault header enables owner invitations.
    Owner(KeyProfile, VaultCheckHeader),
    /// Non-owner device identity; it is ready without any owner invitation client.
    Device,
}

impl ExistingIdentity {
    pub(crate) fn role(&self) -> EnrollmentRole {
        match self {
            Self::Owner(..) => EnrollmentRole::Owner,
            Self::Device => EnrollmentRole::Device,
        }
    }
}

/// Marks the controller ready for a verified identity. Only an owner role may invite phones.
pub(crate) fn set_identity_ready(controller: &mut Controller, role: Option<EnrollmentRole>) {
    controller.ready = role.is_some();
    controller.owner = role == Some(EnrollmentRole::Owner);
}

/// Reconcile controller state with the active unlocked identity after an activation-side refresh
/// has advanced the operation epoch. Only an owner identity may repair an owner setup view.
pub(crate) fn reconcile_status_core(controller: &mut Controller, identity: Option<EnrollmentRole>) {
    if !controller.ready && identity == Some(EnrollmentRole::Owner) {
        set_identity_ready(controller, identity);
    }
}

/// Chooses which restored client discovery resumes for a device without an identity. A pending
/// vault request wins: it is the newer intent (joining is only offered once a server is claimed),
/// and the owner checkpoint stays in secure storage. Returns whether an owner attempt is resumed.
pub(crate) fn choose_pending_client(
    pending_owner: Option<EnrollmentClient>,
    pending_vault_request: Option<EnrollmentClient>,
) -> (Option<EnrollmentClient>, bool) {
    match (pending_vault_request, pending_owner) {
        (Some(request), _) => (Some(request), false),
        (None, Some(owner)) => (Some(owner), true),
        (None, None) => (None, false),
    }
}

/// A pending owner checkpoint stays resumable even after the server reports a claim: the claim may
/// be this device's own lost-response attempt, which the server replays for the same operation and
/// admin password.
pub(crate) fn can_restore_owner_checkpoint(mode: DeploymentMode, has_identity: bool) -> bool {
    mode == DeploymentMode::Community && !has_identity
}

/// Known registry only: an unknown registry yields `None`, never a fabricated `false`.
pub(crate) fn known_gateway_presence(
    (gateways, known): (Vec<crate::dto::GatewayView>, bool),
) -> Option<bool> {
    known.then_some(!gateways.is_empty())
}

/// Reads gateway presence from the active session for `origin`. No network request is made.
pub(crate) async fn gateway_presence(state: &AppState, origin: &str) -> BridgeResult<Option<bool>> {
    if state
        .config()?
        .active_binding()
        .is_none_or(|binding| binding.origin != origin)
    {
        return Ok(None);
    }
    let session = match state.session().await {
        Ok(Some(session)) => session,
        Ok(None)
        | Err(BridgeError {
            code: "revoked", ..
        }) => return Ok(None),
        Err(error) => return Err(error),
    };
    if session.binding.origin != origin {
        return Ok(None);
    }
    Ok(known_gateway_presence(session.gateways()))
}

/// Refreshes presence for the controller's current origin. The controller lock is not held.
pub(crate) async fn refresh_gateway_presence(state: &AppState) -> BridgeResult<Option<bool>> {
    let origin = state
        .enrollment
        .lock()
        .map_err(|_| BridgeError::host_state())?
        .origin
        .clone();
    match origin {
        Some(origin) => gateway_presence(state, &origin).await,
        None => Ok(None),
    }
}

#[tauri::command]
pub async fn enrollment_status(
    window: WebviewWindow,
    state: State<'_, AppState>,
    hosted: State<'_, crate::hosted::HostedState>,
) -> BridgeResult<EnrollmentView> {
    let _operation = crate::admit_update_operation(&state)?;
    crate::require_main(window.label())?;
    let (invitation_active, reconcile_origin) = enrollment_status_entry(&state.enrollment)?;
    if invitation_active {
        refresh_invitation(&state, &hosted).await?;
    }
    let identity = match reconcile_origin.as_deref() {
        Some(origin) => existing_identity(&state, origin)
            .await?
            .map(|identity| identity.role()),
        None => None,
    };
    let has_gateway = refresh_gateway_presence(&state).await?;
    let mut controller = state
        .enrollment
        .lock()
        .map_err(|_| BridgeError::host_state())?;
    controller.has_gateway = has_gateway;
    if reconcile_origin.as_deref() == controller.origin.as_deref() {
        reconcile_status_core(&mut controller, identity);
    }
    Ok(controller.view())
}

pub(crate) fn enrollment_status_entry(
    enrollment: &std::sync::Mutex<Controller>,
) -> BridgeResult<(bool, Option<String>)> {
    retire_surfaced_phone_completion(enrollment)?;
    let controller = enrollment.lock().map_err(|_| BridgeError::host_state())?;
    Ok((
        controller.invitation_id.is_some(),
        (!controller.ready)
            .then(|| controller.origin.clone())
            .flatten(),
    ))
}
