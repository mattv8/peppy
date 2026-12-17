use super::*;
use tauri::State;

/// Drops a completed or unapproved expired invitation before beginning a new connection. Approved
/// invitations deliberately remain in place: their phone may still confirm after the server's
/// status becomes stale.
pub(crate) fn retire_terminal_phone_invitation(controller: &mut Controller) -> BridgeResult<()> {
    let Some(invitation_id) = controller.invitation_id else {
        return Ok(());
    };
    if !controller.invitation.as_ref().is_some_and(|status| {
        matches!(
            status.state,
            EnrollmentState::Confirmed | EnrollmentState::Consumed | EnrollmentState::Expired
        )
    }) {
        return Ok(());
    }
    controller
        .client
        .as_mut()
        .ok_or_else(enrollment_error)?
        .clear_cancelled_owner_invitation(invitation_id)
        .map_err(|_| enrollment_error())?;
    reset_phone_flow(controller);
    Ok(())
}

pub(crate) fn reset_phone_flow(controller: &mut Controller) {
    controller.invitation_id = None;
    controller.invitation = None;
    controller.claim_pin = None;
    controller.claim_changed = false;
    controller.invitation_method = None;
    controller.phone_operation_epoch = None;
}

/// A completion is surfaced once. Later entry points retire it locally before polling or
/// cancellation so reopening Add phone cannot replay the earlier completion or DELETE it.
pub(crate) fn retire_surfaced_phone_completion(
    controller: &std::sync::Mutex<Controller>,
) -> BridgeResult<bool> {
    let mut controller = controller.lock().map_err(|_| BridgeError::host_state())?;
    if !controller.invitation.as_ref().is_some_and(|status| {
        matches!(
            status.state,
            EnrollmentState::Confirmed | EnrollmentState::Consumed
        )
    }) {
        return Ok(false);
    }
    retire_terminal_phone_invitation(&mut controller)?;
    Ok(true)
}

/// An owner draft exists only between local request generation and server creation. Its epoch
/// marker lets a delayed request clean up itself without dropping a newer client.
pub(crate) fn discard_owner_draft(
    controller: &std::sync::Mutex<Controller>,
    draft_epoch: u64,
) -> BridgeResult<()> {
    let mut controller = controller.lock().map_err(|_| BridgeError::host_state())?;
    if controller.phone_operation_epoch == Some(draft_epoch) && controller.invitation_id.is_none() {
        controller.client = None;
        controller.phone_operation_epoch = None;
    }
    Ok(())
}

pub(crate) async fn send_phone_invitation_request(
    state: &AppState,
    hosted: &crate::hosted::HostedState,
    session: std::sync::Arc<crate::session::Session>,
    request: String,
) -> BridgeResult<InvitationCreated> {
    let origin = session.api.origin().to_owned();
    let account = hosted_account_header(state, hosted, &origin).await?;
    let response = body(
        device_request(
            &session,
            &origin,
            http(&origin)?
                .post(format!(
                    "{origin}{}",
                    enrollment::routes::ENROLLMENT_INVITATIONS
                ))
                .header("content-type", "application/json")
                .body(request),
            account.as_ref().map(|value| value.as_str()),
        )?
        .send()
        .await
        .map_err(|_| NetError::Offline)?,
    )
    .await?;
    serde_json::from_str(&response).map_err(|_| enrollment_error())
}

pub(crate) async fn enrollment_add_phone_core(
    state: &AppState,
    method: EnrollmentMethod,
    hosted: &crate::hosted::HostedState,
    epoch: u64,
) -> BridgeResult<EnrollmentView> {
    ensure_owner_client(state).await?;
    let request = {
        let mut controller = state
            .enrollment
            .lock()
            .map_err(|_| BridgeError::host_state())?;
        if controller.operation_epoch != epoch {
            return Ok(controller.view());
        }
        retire_terminal_phone_invitation(&mut controller)?;
        match controller
            .client
            .as_mut()
            .ok_or_else(enrollment_error)?
            .create_phone_invitation(method)
        {
            Ok(request) => {
                controller.phone_operation_epoch = Some(epoch);
                request
            }
            Err(_) => return Err(enrollment_error()),
        }
    };
    let created = match state.require_session().await {
        Ok(session) => send_phone_invitation_request(state, hosted, session, request).await,
        Err(error) => Err(error),
    };
    let created = match created {
        Ok(created) => created,
        Err(error) => {
            discard_owner_draft(&state.enrollment, epoch)?;
            return Err(error);
        }
    };
    let mut controller = state
        .enrollment
        .lock()
        .map_err(|_| BridgeError::host_state())?;
    if controller.operation_epoch != epoch {
        drop(controller);
        discard_owner_draft(&state.enrollment, epoch)?;
        return Ok(state
            .enrollment
            .lock()
            .map_err(|_| BridgeError::host_state())?
            .view());
    }
    if controller.phone_operation_epoch != Some(epoch) {
        return Ok(controller.view());
    }
    let consumed = controller
        .client
        .as_mut()
        .ok_or_else(enrollment_error)?
        .consume_created_invitation(
            serde_json::to_string(&created).map_err(|_| enrollment_error())?,
        )
        .map_err(|_| enrollment_error());
    if let Err(error) = consumed {
        drop(controller);
        discard_owner_draft(&state.enrollment, epoch)?;
        return Err(error);
    }
    controller.invitation_id = Some(created.invitation_id);
    controller.invitation = Some(InvitationStatus {
        state: EnrollmentState::Waiting,
        expires_in_seconds: created.expires_in_seconds,
        claim: None,
        transcript: None,
        encrypted_key_package: None,
        transfer_nonce: None,
        profile: None,
    });
    controller.invitation_method = Some(method);
    controller.claim_pin = None;
    controller.claim_changed = false;
    controller.phone_operation_epoch = None;
    Ok(controller.view())
}

#[tauri::command]
pub async fn enrollment_add_phone(
    window: WebviewWindow,
    state: State<'_, AppState>,
    method: EnrollmentMethod,
    hosted: State<'_, crate::hosted::HostedState>,
) -> BridgeResult<EnrollmentView> {
    let _operation = crate::admit_update_operation(&state)?;
    crate::require_main(window.label())?;
    let epoch = begin_owner_operation(&state.enrollment)?;
    enrollment_add_phone_core(&state, method, &hosted, epoch).await
}

pub(crate) async fn refresh_invitation_with_session(
    state: &AppState,
    hosted: &crate::hosted::HostedState,
    session: std::sync::Arc<crate::session::Session>,
    id: uuid::Uuid,
) -> BridgeResult<()> {
    let origin = session.api.origin().to_owned();
    let account = hosted_account_header(state, hosted, &origin).await?;
    let status: InvitationStatus = serde_json::from_str(
        &body(
            device_request(
                &session,
                &origin,
                http(&origin)?.get(format!(
                    "{origin}{}/{id}",
                    enrollment::routes::ENROLLMENT_INVITATIONS
                )),
                account.as_ref().map(|value| value.as_str()),
            )?
            .send()
            .await
            .map_err(|_| NetError::Offline)?,
        )
        .await?,
    )
    .map_err(|_| enrollment_error())?;
    apply_refreshed_invitation_status(&state.enrollment, id, status)
}

pub(crate) async fn refresh_invitation(
    state: &AppState,
    hosted: &crate::hosted::HostedState,
) -> BridgeResult<()> {
    let id = state
        .enrollment
        .lock()
        .map_err(|_| BridgeError::host_state())?
        .invitation_id
        .ok_or_else(enrollment_error)?;
    let session = state.require_session().await?;
    refresh_invitation_with_session(state, hosted, session, id).await
}

/// Orders the post-approval stages. Zero means the invitation has not been approved yet.
pub(crate) fn approval_rank(state: EnrollmentState) -> u8 {
    match state {
        EnrollmentState::Approved => 1,
        EnrollmentState::Confirmed => 2,
        EnrollmentState::Consumed => 3,
        _ => 0,
    }
}

/// Applies only an owner-view-validated status for the invitation that was fetched. Once approval
/// is observed, a delayed stale response cannot regress the owner back to a rotatable QR, and
/// confirmed or consumed progress is never moved backwards.
pub(crate) fn apply_refreshed_invitation_status(
    controller: &std::sync::Mutex<Controller>,
    expected_id: uuid::Uuid,
    status: InvitationStatus,
) -> BridgeResult<()> {
    let mut controller = controller.lock().map_err(|_| BridgeError::host_state())?;
    if controller.invitation_id != Some(expected_id) {
        return Ok(());
    }
    let status_json = serde_json::to_string(&status).map_err(|_| enrollment_error())?;
    let owner_view = controller
        .client
        .as_ref()
        .ok_or_else(enrollment_error)?
        .owner_phone_view(status_json)
        .map_err(|_| enrollment_error())?;
    if owner_view.invitation_id != expected_id {
        return Err(enrollment_error());
    }
    let current_rank = controller
        .invitation
        .as_ref()
        .map_or(0, |current| approval_rank(current.state));
    if current_rank > 0 && approval_rank(status.state) < current_rank {
        return Ok(());
    }
    if controller.claim_changed {
        return Ok(());
    }
    if let Some(claim_digest) = owner_view.claim_digest.as_deref() {
        match controller.claim_pin.as_ref() {
            Some((id, pinned)) if *id != expected_id || pinned != claim_digest => {
                if current_rank > 0 {
                    return Ok(());
                }
                // A claimant changed while this QR was displayed. Preserve the existing restart
                // recovery state rather than accepting a different verified claim.
                controller.invitation = Some(InvitationStatus {
                    state: EnrollmentState::Expired,
                    expires_in_seconds: 0,
                    claim: None,
                    transcript: None,
                    encrypted_key_package: None,
                    transfer_nonce: None,
                    profile: None,
                });
                controller.claim_changed = true;
                return Ok(());
            }
            Some(_) => {}
            None => controller.claim_pin = Some((expected_id, claim_digest.to_owned())),
        }
    }
    controller.invitation = Some(status);
    Ok(())
}

pub(crate) async fn cancel_phone_invitation_with_session(
    state: &AppState,
    hosted: &crate::hosted::HostedState,
    session: std::sync::Arc<crate::session::Session>,
    id: uuid::Uuid,
) -> BridgeResult<()> {
    let origin = session.api.origin().to_owned();
    let account = hosted_account_header(state, hosted, &origin).await?;
    body(
        device_request(
            &session,
            &origin,
            http(&origin)?.delete(format!(
                "{origin}{}/{id}",
                enrollment::routes::ENROLLMENT_INVITATIONS
            )),
            account.as_ref().map(|value| value.as_str()),
        )?
        .send()
        .await
        .map_err(|_| NetError::Offline)?,
    )
    .await?;
    clear_confirmed_phone_cancellation(&state.enrollment, id)
}

pub(crate) async fn cancel_phone_invitation(
    state: &AppState,
    hosted: &crate::hosted::HostedState,
) -> BridgeResult<()> {
    let id = state
        .enrollment
        .lock()
        .map_err(|_| BridgeError::host_state())?
        .invitation_id;
    let Some(id) = id else {
        return Ok(());
    };
    let session = state.require_session().await?;
    cancel_phone_invitation_with_session(state, hosted, session, id).await
}

pub(crate) fn phone_invitation_is_cancelable(
    controller: &std::sync::Mutex<Controller>,
    expected_id: uuid::Uuid,
) -> BridgeResult<bool> {
    let controller = controller.lock().map_err(|_| BridgeError::host_state())?;
    Ok(controller.invitation_id == Some(expected_id)
        && controller.invitation.as_ref().is_some_and(|status| {
            matches!(
                status.state,
                EnrollmentState::Waiting | EnrollmentState::Expired | EnrollmentState::Claimed
            )
        }))
}

/// Completes generic cancellation only when the flow observed before its awaits is still current.
/// A matching phone invitation is cleared with the rest of its cancelled flow; a later flow keeps
/// its client, readiness, and protected recovery material.
pub(crate) fn finish_enrollment_cancel(
    controller: &std::sync::Mutex<Controller>,
    store: &dyn SecretStore,
    expected_epoch: u64,
    cancelled_invitation: Option<uuid::Uuid>,
) -> BridgeResult<()> {
    let mut controller = controller.lock().map_err(|_| BridgeError::host_state())?;
    if controller.computer_claimant.is_some() {
        return Err(BridgeError::new(
            "enrollment-state",
            "Use the computer connection's own cancel or discard action.",
        ));
    }
    if controller.operation_epoch != expected_epoch
        || cancelled_invitation.is_some_and(|id| controller.invitation_id != Some(id))
    {
        return Ok(());
    }
    controller.operation_epoch = controller.operation_epoch.wrapping_add(1);
    if !controller.vault_creation_in_flight {
        if let Some(origin) = controller.origin.clone() {
            if controller
                .client
                .as_ref()
                .and_then(EnrollmentClient::pending_vault_request)
                .is_some()
            {
                controller
                    .client
                    .as_mut()
                    .expect("checked above")
                    .clear_vault_request();
                tombstone_vault_request_checkpoint(store, &origin)?;
            }
        }
    }
    controller.client = None;
    controller.owner_passphrase = None;
    controller.owner_resume = false;
    controller.vault_request_state = None;
    controller.vault_creation_in_flight = false;
    reset_phone_flow(&mut controller);
    Ok(())
}

/// Clears local invitation state only after the matching server cancellation succeeded.
pub(crate) fn clear_confirmed_phone_cancellation(
    controller: &std::sync::Mutex<Controller>,
    expected_id: uuid::Uuid,
) -> BridgeResult<()> {
    let mut controller = controller.lock().map_err(|_| BridgeError::host_state())?;
    if controller.invitation_id != Some(expected_id) {
        return Ok(());
    }
    controller
        .client
        .as_mut()
        .ok_or_else(enrollment_error)?
        .clear_cancelled_owner_invitation(expected_id)
        .map_err(|_| enrollment_error())?;
    reset_phone_flow(&mut controller);
    Ok(())
}

/// Replaces a phone invitation only when it is expired or about to expire. The server cancels any
/// unconsumed invitation unconditionally, so a claimed or approved invitation is never touched.
/// Hitting the active-invitation limit (older invitations from earlier runs) yields the expired
/// stage so the person can restart once those lapse, instead of an error.
pub(crate) async fn rotate_phone_core<R, RF, C, CF, A, AF>(
    controller: &std::sync::Mutex<Controller>,
    method: EnrollmentMethod,
    refresh: R,
    cancel: C,
    add: A,
) -> BridgeResult<EnrollmentView>
where
    R: FnOnce() -> RF,
    RF: std::future::Future<Output = BridgeResult<()>>,
    C: FnOnce() -> CF,
    CF: std::future::Future<Output = BridgeResult<()>>,
    A: FnOnce() -> AF,
    AF: std::future::Future<Output = BridgeResult<EnrollmentView>>,
{
    retire_surfaced_phone_completion(controller)?;
    if controller
        .lock()
        .map_err(|_| BridgeError::host_state())?
        .invitation_id
        .is_none()
    {
        return add().await;
    }
    refresh().await?;
    let rotate = {
        let guard = controller.lock().map_err(|_| BridgeError::host_state())?;
        guard.invitation.as_ref().is_some_and(|status| {
            status.state == EnrollmentState::Expired
                || (status.state == EnrollmentState::Waiting && status.expires_in_seconds <= 15)
                || (status.state == EnrollmentState::Waiting
                    && guard.invitation_method != Some(method))
        })
    };
    if !rotate {
        return Ok(controller
            .lock()
            .map_err(|_| BridgeError::host_state())?
            .view());
    }
    cancel().await?;
    match add().await {
        Ok(view) => Ok(view),
        Err(error) if error.code == "active_invitation_limit" => {
            let mut view = controller
                .lock()
                .map_err(|_| BridgeError::host_state())?
                .view();
            view.stage = "expired";
            Ok(view)
        }
        Err(error) => Err(error),
    }
}

pub(crate) async fn cancel_phone_core<R, RF, C, CF>(
    controller: &std::sync::Mutex<Controller>,
    refresh: R,
    cancel: C,
) -> BridgeResult<EnrollmentView>
where
    R: FnOnce() -> RF,
    RF: std::future::Future<Output = BridgeResult<()>>,
    C: FnOnce() -> CF,
    CF: std::future::Future<Output = BridgeResult<()>>,
{
    if controller
        .lock()
        .map_err(|_| BridgeError::host_state())?
        .invitation_id
        .is_none()
    {
        cancel().await?;
        return Ok(controller
            .lock()
            .map_err(|_| BridgeError::host_state())?
            .view());
    }
    refresh().await?;
    let cancelable = controller
        .lock()
        .map_err(|_| BridgeError::host_state())?
        .invitation
        .as_ref()
        .is_some_and(|status| {
            matches!(
                status.state,
                EnrollmentState::Waiting | EnrollmentState::Expired
            )
        });
    if cancelable {
        cancel().await?;
    }
    Ok(controller
        .lock()
        .map_err(|_| BridgeError::host_state())?
        .view())
}

#[tauri::command]
pub async fn enrollment_cancel_phone(
    window: WebviewWindow,
    state: State<'_, AppState>,
    hosted: State<'_, crate::hosted::HostedState>,
) -> BridgeResult<EnrollmentView> {
    let _operation = crate::admit_update_operation(&state)?;
    crate::require_main(window.label())?;
    cancel_phone_core(
        &state.enrollment,
        || refresh_invitation(&state, &hosted),
        || cancel_phone_invitation(&state, &hosted),
    )
    .await
}

#[tauri::command]
pub async fn enrollment_rotate_phone(
    window: WebviewWindow,
    state: State<'_, AppState>,
    method: EnrollmentMethod,
    hosted: State<'_, crate::hosted::HostedState>,
) -> BridgeResult<EnrollmentView> {
    let _operation = crate::admit_update_operation(&state)?;
    crate::require_main(window.label())?;
    let epoch = begin_owner_operation(&state.enrollment)?;
    rotate_phone_core(
        &state.enrollment,
        method,
        || refresh_invitation(&state, &hosted),
        || cancel_phone_invitation(&state, &hosted),
        || enrollment_add_phone_core(&state, method, &hosted, epoch),
    )
    .await
}

#[derive(Clone)]
pub(crate) struct PhoneApprovalPreparation {
    pub(crate) invitation_id: uuid::Uuid,
    pub(crate) claim_digest: String,
    pub(crate) method: EnrollmentMethod,
    pub(crate) vault_id: uuid::Uuid,
    pub(crate) key_epoch: u32,
    pub(crate) fingerprint: String,
}

pub(crate) fn claimed_phone_invitation(
    controller: &Controller,
) -> BridgeResult<(uuid::Uuid, String)> {
    let status = controller
        .invitation
        .as_ref()
        .ok_or_else(enrollment_error)?;
    if status.state != EnrollmentState::Claimed {
        return Err(BridgeError::new(
            "enrollment-state",
            "The phone has not completed its connection request.",
        ));
    }
    let invitation_id = controller.invitation_id.ok_or_else(enrollment_error)?;
    let view = controller
        .client
        .as_ref()
        .ok_or_else(enrollment_error)?
        .owner_phone_view(serde_json::to_string(status).map_err(|_| enrollment_error())?)
        .map_err(|_| enrollment_error())?;
    if view.invitation_id != invitation_id {
        return Err(enrollment_error());
    }
    Ok((
        invitation_id,
        view.claim_digest.ok_or_else(enrollment_error)?,
    ))
}

pub(crate) fn invitation_is_current(
    controller: &Controller,
    invitation_id: uuid::Uuid,
    claim_digest: &str,
) -> bool {
    claimed_phone_invitation(controller).is_ok_and(|(current_id, current_claim_digest)| {
        current_id == invitation_id && current_claim_digest == claim_digest
    })
}

/// Re-check the locally authenticated claim immediately before sending approval. Network work to
/// refresh account authorization can yield, so preparation alone cannot authorize a later submit.
pub(crate) fn phone_approval_submit_is_fresh(
    controller: &std::sync::Mutex<Controller>,
    preparation: &PhoneApprovalPreparation,
) -> BridgeResult<bool> {
    let controller = controller.lock().map_err(|_| BridgeError::host_state())?;
    Ok(controller.invitation_method == Some(preparation.method)
        && invitation_is_current(
            &controller,
            preparation.invitation_id,
            &preparation.claim_digest,
        ))
}

/// Captures the validated invitation identity before approval begins. Approval never collects a
/// vault shared secret; transfer uses the active client's verified handoff capability instead.
pub(crate) fn prepare_phone_approval_without_secret(
    controller: &std::sync::Mutex<Controller>,
) -> BridgeResult<PhoneApprovalPreparation> {
    let (invitation_id, claim_digest, method, vault_id, key_epoch, fingerprint) = {
        let controller = controller.lock().map_err(|_| BridgeError::host_state())?;
        let (invitation_id, claim_digest) = claimed_phone_invitation(&controller)?;
        let transcript = controller
            .invitation
            .as_ref()
            .and_then(|status| status.transcript.as_ref())
            .ok_or_else(enrollment_error)?;
        (
            invitation_id,
            claim_digest,
            controller.invitation_method.ok_or_else(enrollment_error)?,
            transcript.vault_id,
            transcript.key_epoch,
            transcript.fingerprint.clone(),
        )
    };
    Ok(PhoneApprovalPreparation {
        invitation_id,
        claim_digest,
        method,
        vault_id,
        key_epoch,
        fingerprint,
    })
}

pub(crate) fn prepare_phone_approval_request(
    controller: &std::sync::Mutex<Controller>,
    preparation: &PhoneApprovalPreparation,
    session: &crate::session::Session,
) -> BridgeResult<Result<Option<String>, peppy_hosted_client::HostedClientError>> {
    let controller = controller.lock().map_err(|_| BridgeError::host_state())?;
    if !invitation_is_current(
        &controller,
        preparation.invitation_id,
        &preparation.claim_digest,
    ) {
        return Ok(Ok(None));
    }
    let status = controller
        .invitation
        .as_ref()
        .ok_or_else(enrollment_error)?;
    if controller.invitation_method != Some(preparation.method) {
        return Ok(Ok(None));
    }
    let client = controller.client.as_ref().ok_or_else(enrollment_error)?;
    let status = serde_json::to_string(status).map_err(|_| enrollment_error())?;
    Ok(match preparation.method {
        EnrollmentMethod::SharedSecret => client
            .approve_phone_invitation(status, String::new())
            .map(Some),
        EnrollmentMethod::Transfer => client
            .approve_phone_invitation_with_client(status, &session.client)
            .map(Some),
    })
}

/// Re-establishes the active client's verified handoff capability from the binding's existing
/// secret. This is only used after the private client approval path reports unavailable key
/// material; it never opens an approval dialog.
pub(crate) async fn restore_phone_handoff_capability(
    state: &AppState,
    session: &std::sync::Arc<crate::session::Session>,
    binding: &crate::credentials::Binding,
    preparation: &PhoneApprovalPreparation,
) -> BridgeResult<bool> {
    let vault = crate::fetch_vault(&session.api, &binding.vault_id, &binding.device_id).await?;
    let (profile, header) = crate::vault_header(&vault)?;
    let current = state.require_session().await?;
    if current.binding != *binding || !std::sync::Arc::ptr_eq(&current, session) {
        return Ok(false);
    }
    if !phone_handoff_recovery_is_current(&state.enrollment, session, binding, preparation)? {
        return Ok(false);
    }
    let secret = stored_vault_secret(&*state.store, &binding.vault_secret_account())?;
    let session = session.clone();
    let binding = binding.clone();
    let preparation = preparation.clone();
    crate::sync::blocking(move || {
        recover_phone_handoff_after_fetch(
            &session,
            &binding,
            &preparation,
            &profile,
            &header,
            &secret,
        )
    })
    .await
}

pub(crate) fn phone_handoff_recovery_is_current(
    controller: &std::sync::Mutex<Controller>,
    session: &crate::session::Session,
    binding: &crate::credentials::Binding,
    preparation: &PhoneApprovalPreparation,
) -> BridgeResult<bool> {
    if session.binding != *binding {
        return Ok(false);
    }
    let controller = controller.lock().map_err(|_| BridgeError::host_state())?;
    Ok(controller.invitation_method == Some(preparation.method)
        && invitation_is_current(
            &controller,
            preparation.invitation_id,
            &preparation.claim_digest,
        ))
}

/// Restores only an already-active epoch after the caller has fetched and pinned vault material.
/// A stale caller must return false before unlocking; malformed fetched material is an enrollment
/// error rather than a stale invitation.
pub(crate) fn recover_phone_handoff_after_fetch(
    session: &crate::session::Session,
    binding: &crate::credentials::Binding,
    preparation: &PhoneApprovalPreparation,
    profile: &KeyProfile,
    header: &VaultCheckHeader,
    secret: &str,
) -> BridgeResult<bool> {
    if session.binding != *binding {
        return Ok(false);
    }
    if !phone_profile_matches(profile, preparation)? || header.profile != *profile {
        return Err(enrollment_error());
    }
    if session
        .client
        .key_status()
        .map_err(crate::core_error)?
        .active_epoch
        != Some(profile.key_epoch)
    {
        return Err(enrollment_error());
    }
    match session.client.unlock(profile, header, secret) {
        Ok(()) => {
            session.request_replay();
            session.notify();
            session.notify_live_context_changed();
            Ok(true)
        }
        Err(
            peppy_client_core::Error::WrongPassphrase | peppy_client_core::Error::InvalidPassphrase,
        ) => Err(vault_secret_mismatch()),
        Err(error) => Err(crate::credentials::stale_profile_error(error)),
    }
}

pub(crate) fn phone_profile_matches(
    profile: &KeyProfile,
    preparation: &PhoneApprovalPreparation,
) -> BridgeResult<bool> {
    Ok(profile.vault_id == preparation.vault_id
        && profile.key_epoch == preparation.key_epoch
        && profile.fingerprint().map_err(|_| enrollment_error())? == preparation.fingerprint)
}

pub(crate) fn handoff_capability_unavailable(
    error: &peppy_hosted_client::HostedClientError,
) -> bool {
    matches!(
        error,
        peppy_hosted_client::HostedClientError::KeysUnavailable
    )
}

#[tauri::command]
pub async fn enrollment_approve(
    window: WebviewWindow,
    state: State<'_, AppState>,
    hosted: State<'_, crate::hosted::HostedState>,
) -> BridgeResult<EnrollmentView> {
    let operation = crate::admit_update_operation(&state)?;
    crate::require_main(window.label())?;
    refresh_invitation(&state, &hosted).await?;
    let session = state.require_session().await?;
    let binding = session.binding.clone();
    let preparation = prepare_phone_approval_without_secret(&state.enrollment)?;
    if state.require_session_admitted(&operation).await?.binding != binding {
        return Ok(state
            .enrollment
            .lock()
            .map_err(|_| BridgeError::host_state())?
            .view());
    }
    let request = match prepare_phone_approval_request(&state.enrollment, &preparation, &session)? {
        Ok(Some(request)) => request,
        Ok(None) => {
            return Ok(state
                .enrollment
                .lock()
                .map_err(|_| BridgeError::host_state())?
                .view());
        }
        // The shared approval API reports only a missing verified handoff capability here.
        // Re-unlock only with the matching binding secret, then retry the same validated claim.
        Err(error)
            if preparation.method == EnrollmentMethod::Transfer
                && handoff_capability_unavailable(&error) =>
        {
            if !restore_phone_handoff_capability(&state, &session, &binding, &preparation).await?
                || state.require_session_admitted(&operation).await?.binding != binding
            {
                return Ok(state
                    .enrollment
                    .lock()
                    .map_err(|_| BridgeError::host_state())?
                    .view());
            }
            match prepare_phone_approval_request(&state.enrollment, &preparation, &session)? {
                Ok(Some(request)) => request,
                Ok(None) => {
                    return Ok(state
                        .enrollment
                        .lock()
                        .map_err(|_| BridgeError::host_state())?
                        .view());
                }
                Err(_) => return Err(enrollment_error()),
            }
        }
        Err(_) => return Err(enrollment_error()),
    };
    let origin = session.api.origin().to_owned();
    let account = hosted_account_header(&state, &hosted, &origin).await?;
    if state.require_session_admitted(&operation).await?.binding != binding
        || !phone_approval_submit_is_fresh(&state.enrollment, &preparation)?
    {
        return Ok(state
            .enrollment
            .lock()
            .map_err(|_| BridgeError::host_state())?
            .view());
    }
    body(
        device_request(
            &session,
            &origin,
            http(&origin)?
                .post(format!(
                    "{origin}{}/{}/approve",
                    enrollment::routes::ENROLLMENT_INVITATIONS,
                    preparation.invitation_id
                ))
                .header("content-type", "application/json")
                .body(request),
            account.as_ref().map(|value| value.as_str()),
        )?
        .send()
        .await
        .map_err(|_| NetError::Offline)?,
    )
    .await?;
    refresh_invitation(&state, &hosted).await?;
    Ok(state
        .enrollment
        .lock()
        .map_err(|_| BridgeError::host_state())?
        .view())
}
