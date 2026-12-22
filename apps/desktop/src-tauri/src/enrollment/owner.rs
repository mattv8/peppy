use super::*;
use tauri::State;

/// Resubmits an unaccepted vault request. Definitive rejections finish the request as expired;
/// transient failures keep the persisted checkpoint so the same submission can be retried.
pub(crate) async fn resubmit_unaccepted_vault_request<Submit, Fut>(
    enrollment: &std::sync::Mutex<Controller>,
    store: &dyn SecretStore,
    epoch: u64,
    origin: &str,
    request: String,
    checkpoint: &[u8],
    submit: Submit,
) -> BridgeResult<Option<EnrollmentView>>
where
    Submit: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = BridgeResult<String>>,
{
    {
        let controller = enrollment.lock().map_err(|_| BridgeError::host_state())?;
        if controller.operation_epoch != epoch {
            return Ok(Some(controller.view()));
        }
        store.set(&vault_request_checkpoint_key(origin), checkpoint)?;
    }
    let created = match submit(request).await {
        Ok(created) => created,
        Err(error) if definitive_vault_request_error(error.code) => {
            let mut controller = enrollment.lock().map_err(|_| BridgeError::host_state())?;
            if controller.operation_epoch != epoch {
                return Ok(Some(controller.view()));
            }
            clear_vault_request_locked(&mut controller, store, origin)?;
            controller.vault_request_state = Some("expired".into());
            return Ok(Some(controller.view()));
        }
        Err(error) => return Err(error),
    };
    let controller = enrollment.lock().map_err(|_| BridgeError::host_state())?;
    if controller.operation_epoch != epoch {
        return Ok(Some(controller.view()));
    }
    let client = controller.client.as_ref().ok_or_else(enrollment_error)?;
    client
        .accept_vault_request_created(created)
        .map_err(|_| enrollment_error())?;
    let checkpoint = client.checkpoint().map_err(|_| enrollment_error())?;
    store.set(&vault_request_checkpoint_key(origin), &checkpoint)?;
    Ok(None)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsernameInput {
    username: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultOwnerInput {
    vault_owner: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BeginVaultRequestInput {
    invite_link: String,
    display_name: String,
}

pub(crate) fn lock_enrollment(
    controller: &std::sync::Mutex<Controller>,
) -> BridgeResult<std::sync::MutexGuard<'_, Controller>> {
    controller.lock().map_err(|_| BridgeError::host_state())
}

pub(crate) fn begin_owner_operation(
    controller: &std::sync::Mutex<Controller>,
) -> BridgeResult<u64> {
    let mut controller = lock_enrollment(controller)?;
    controller.operation_epoch = controller.operation_epoch.wrapping_add(1);
    Ok(controller.operation_epoch)
}

pub(crate) fn cancel_owner_operation(
    controller: &std::sync::Mutex<Controller>,
) -> BridgeResult<u64> {
    begin_owner_operation(controller)
}

pub(crate) fn owner_operation_current(
    controller: &std::sync::Mutex<Controller>,
    epoch: u64,
) -> BridgeResult<bool> {
    Ok(controller
        .lock()
        .map_err(|_| BridgeError::host_state())?
        .operation_epoch
        == epoch)
}

pub(crate) async fn collect_new_admin_password<P, PF>(
    controller: &std::sync::Mutex<Controller>,
    epoch: u64,
    mut prompt: P,
) -> BridgeResult<Option<Zeroizing<String>>>
where
    P: FnMut(PassphrasePurpose) -> PF,
    PF: std::future::Future<Output = BridgeResult<Option<Zeroizing<String>>>>,
{
    let Some(mut password) = prompt(PassphrasePurpose::AdminPasswordCreate).await? else {
        return Ok(None);
    };
    if !owner_operation_current(controller, epoch)? {
        return Ok(None);
    }

    loop {
        if !(12..=1024).contains(&password.len()) {
            return Err(BridgeError::new(
                "admin-password-length",
                "Administrator password must be between 12 and 1024 bytes.",
            ));
        }
        let Some(confirm) = prompt(PassphrasePurpose::AdminPasswordConfirm).await? else {
            return Ok(None);
        };
        if !owner_operation_current(controller, epoch)? {
            return Ok(None);
        }
        if password == confirm {
            return Ok(Some(password));
        }

        let Some(replacement) = prompt(PassphrasePurpose::AdminPasswordMismatch).await? else {
            return Ok(None);
        };
        if !owner_operation_current(controller, epoch)? {
            return Ok(None);
        }
        password = replacement;
    }
}

pub(crate) fn wrong_owner_passphrase() -> BridgeError {
    BridgeError::new(
        "wrong-passphrase",
        "That vault shared secret does not match the pending vault.",
    )
}

pub(crate) struct OwnerClaimGuard<'a>(pub(crate) &'a std::sync::Mutex<Controller>);

impl Drop for OwnerClaimGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut controller) = self.0.lock() {
            controller.owner_claim_in_flight = controller.owner_claim_in_flight.saturating_sub(1);
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum OwnerCreation {
    Cancelled,
    Activated { superseded: bool },
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn create_owner_core<P, PF, G, H, HF, A, AF>(
    controller: &std::sync::Mutex<Controller>,
    store: &dyn SecretStore,
    expected_binding: Option<crate::credentials::Binding>,
    username: String,
    mut prompt: P,
    generate: G,
    post_claim: H,
    activate: A,
) -> BridgeResult<OwnerCreation>
where
    P: FnMut(PassphrasePurpose) -> PF,
    PF: std::future::Future<Output = BridgeResult<Option<Zeroizing<String>>>>,
    G: FnOnce() -> Zeroizing<String>,
    H: FnOnce(String, String) -> HF,
    HF: std::future::Future<Output = BridgeResult<String>>,
    A: FnOnce(
        NativeEnrollmentIdentity,
        Zeroizing<String>,
        Option<crate::credentials::Binding>,
    ) -> AF,
    AF: std::future::Future<Output = BridgeResult<()>>,
{
    let epoch = begin_owner_operation(controller)?;
    let setup_token = if setup_code_required(controller)? {
        let Some(setup_token) = prompt(PassphrasePurpose::SetupToken).await? else {
            return Ok(OwnerCreation::Cancelled);
        };
        setup_token
    } else {
        Zeroizing::new(String::new())
    };
    if !owner_operation_current(controller, epoch)? {
        return Ok(OwnerCreation::Cancelled);
    }
    let Some(admin_password) = collect_new_admin_password(controller, epoch, &mut prompt).await?
    else {
        return Ok(OwnerCreation::Cancelled);
    };

    let (retained, resume, origin_for_secret) = {
        let controller = controller.lock().map_err(|_| BridgeError::host_state())?;
        (
            controller.owner_passphrase.clone(),
            controller.owner_resume,
            controller.origin()?.to_owned(),
        )
    };
    let passphrase = if let Some(passphrase) = retained {
        passphrase
    } else if let Some(passphrase) = read_text_secret(store, &owner_secret_key(&origin_for_secret))?
    {
        passphrase
    } else if resume {
        let Some(passphrase) = prompt(PassphrasePurpose::ResumeOwnerSecret).await? else {
            return Ok(OwnerCreation::Cancelled);
        };
        passphrase
    } else {
        generate()
    };
    if !owner_operation_current(controller, epoch)? {
        return Ok(OwnerCreation::Cancelled);
    }
    {
        let controller = controller.lock().map_err(|_| BridgeError::host_state())?;
        if controller.operation_epoch != epoch {
            return Ok(OwnerCreation::Cancelled);
        }
        let origin = controller.origin()?;
        let client = controller.client.as_ref().ok_or_else(enrollment_error)?;
        if client.is_pending_owner_creation_for_origin(origin)
            && !client
                .owner_passphrase_matches(&passphrase)
                .map_err(|_| enrollment_error())?
        {
            return Err(wrong_owner_passphrase());
        }
    }
    if let Err(error) =
        persist_pending_secret(store, &owner_secret_key(&origin_for_secret), &passphrase)
    {
        // Keep the unpersisted phrase for this operation only, so a retry stores it again rather
        // than generating a second phrase that no checkpoint or request will ever reference.
        let mut guard = controller.lock().map_err(|_| BridgeError::host_state())?;
        if guard.operation_epoch == epoch {
            guard.owner_passphrase = Some(Zeroizing::new(passphrase.to_string()));
        }
        return Err(error);
    }

    let (origin, request, checkpoint) = {
        let mut controller = controller.lock().map_err(|_| BridgeError::host_state())?;
        if controller.operation_epoch != epoch {
            return Ok(OwnerCreation::Cancelled);
        }
        let origin = controller.origin()?.to_owned();
        let client = controller.client.as_mut().ok_or_else(enrollment_error)?;
        if client.is_pending_owner_creation_for_origin(&origin)
            && !client
                .owner_passphrase_matches(&passphrase)
                .map_err(|_| enrollment_error())?
        {
            return Err(wrong_owner_passphrase());
        }
        let request = client
            .create_owner_request(
                setup_token.to_string(),
                username,
                admin_password.to_string(),
                passphrase.to_string(),
            )
            .map_err(|_| enrollment_error())?;
        let checkpoint = Zeroizing::new(client.checkpoint().map_err(|_| enrollment_error())?);
        controller.owner_passphrase = Some(Zeroizing::new(passphrase.to_string()));
        controller.owner_resume = false;
        (origin, request, checkpoint)
    };
    store.set(&owner_checkpoint_key(&origin), &checkpoint)?;
    if !owner_operation_current(controller, epoch)? {
        return Ok(OwnerCreation::Cancelled);
    }

    let claim_guard = {
        let mut state = controller.lock().map_err(|_| BridgeError::host_state())?;
        if state.operation_epoch != epoch {
            return Ok(OwnerCreation::Cancelled);
        }
        state.owner_claim_in_flight += 1;
        OwnerClaimGuard(controller)
    };
    let response = post_claim(origin.clone(), request).await?;
    drop(claim_guard);
    let identity = {
        let controller = controller.lock().map_err(|_| BridgeError::host_state())?;
        if controller.operation_epoch != epoch {
            return Ok(OwnerCreation::Cancelled);
        }
        controller
            .client
            .as_ref()
            .ok_or_else(enrollment_error)?
            .finish_owner_admission(response, passphrase.to_string())
            .map_err(|_| enrollment_error())?
    };
    activate(identity, passphrase, expected_binding).await?;
    {
        let mut controller = controller.lock().map_err(|_| BridgeError::host_state())?;
        if controller.origin.as_deref() == Some(origin.as_str()) {
            controller.owner_passphrase = None;
            controller.owner_resume = false;
            controller.ready = true;
            controller.owner = true;
        }
    }
    // Activation is the durable commit point. Clear recovery material before checking the UI
    // epoch so a concurrent refresh cannot leave a completed owner claim resumable.
    // The pending secret is cleared by `activate` only after the binding copy is stored.
    tombstone_owner_checkpoint(store, &origin)?;
    if !owner_operation_current(controller, epoch)? {
        return Ok(OwnerCreation::Activated { superseded: true });
    }
    let controller = controller.lock().map_err(|_| BridgeError::host_state())?;
    if controller.operation_epoch != epoch {
        return Ok(OwnerCreation::Activated { superseded: true });
    }
    Ok(OwnerCreation::Activated { superseded: false })
}

pub(crate) fn enrollment_error() -> BridgeError {
    BridgeError::new(
        "enrollment",
        "The enrollment response was invalid or no longer matches this device.",
    )
}

pub(crate) async fn start_over_core<F, FF>(
    controller: &std::sync::Mutex<Controller>,
    store: &dyn SecretStore,
    fetch_instance: F,
) -> BridgeResult<EnrollmentView>
where
    F: FnOnce(String) -> FF,
    FF: std::future::Future<Output = BridgeResult<InstanceInfo>>,
{
    let (epoch, origin) = {
        let mut controller = controller.lock().map_err(|_| BridgeError::host_state())?;
        let origin = controller.origin()?.to_owned();
        if controller.owner_claim_in_flight > 0 {
            return Err(BridgeError::new(
                "operation_conflict",
                "The owner claim is still in progress.",
            ));
        }
        if !controller.owner_resume
            || !controller
                .client
                .as_ref()
                .is_some_and(|client| client.is_pending_owner_creation_for_origin(&origin))
        {
            return Ok(controller.view());
        }
        controller.operation_epoch = controller.operation_epoch.wrapping_add(1);
        (controller.operation_epoch, origin)
    };
    let info = fetch_instance(origin.clone()).await?;
    if info.claimed {
        return Err(BridgeError::new(
            "instance_already_claimed",
            "The server was already claimed.",
        ));
    }
    let mut controller = controller.lock().map_err(|_| BridgeError::host_state())?;
    if controller.operation_epoch != epoch {
        return Ok(controller.view());
    }
    if info.mode != DeploymentMode::Community {
        return Ok(controller.view());
    }
    let fresh_client =
        EnrollmentClient::new(origin.clone(), ClientKind::Desktop, DEVICE_NAME.into())
            .map_err(|_| enrollment_error())?;
    tombstone_owner_checkpoint(store, &origin)?;
    tombstone_pending_secrets(store, &origin)?;
    controller.owner_passphrase = None;
    controller.owner_resume = false;
    controller.info = Some(info);
    controller.client = Some(fresh_client);
    Ok(controller.view())
}

pub(crate) async fn fetch_instance(origin: String) -> BridgeResult<InstanceInfo> {
    discover_instance(origin, &crate::hosted::hosted_origin()?).await
}

pub(crate) async fn discover_instance(
    origin: String,
    hosted_origin: &str,
) -> BridgeResult<InstanceInfo> {
    let discovery_path = if origin == hosted_origin {
        enrollment::routes::HOSTED_ENROLLMENT_CONFIG
    } else {
        enrollment::routes::INSTANCE
    };
    let response: InstanceInfo = serde_json::from_str(
        &body(
            http(&origin)?
                .get(format!("{origin}{discovery_path}"))
                .send()
                .await
                .map_err(|_| NetError::Offline)?,
        )
        .await?,
    )
    .map_err(|_| enrollment_error())?;
    if response.mode == DeploymentMode::Hosted && origin != hosted_origin {
        return Err(BridgeError::new(
            "invalid-origin",
            "Hosted enrollment is only available at Peppy Hosted.",
        ));
    }
    Ok(response)
}

pub(crate) async fn install_identity(
    app: &AppHandle,
    state: &AppState,
    identity: &mut NativeEnrollmentIdentity,
    passphrase: Option<Zeroizing<String>>,
    expected_binding: Option<crate::credentials::Binding>,
    allow_prepared_target_retry: bool,
) -> BridgeResult<()> {
    let _import = state.import_lock.lock().await;
    install_identity_locked(
        app,
        state,
        identity,
        passphrase,
        expected_binding,
        allow_prepared_target_retry,
        None,
    )
    .await
}

pub(crate) async fn install_identity_locked(
    app: &AppHandle,
    state: &AppState,
    identity: &mut NativeEnrollmentIdentity,
    passphrase: Option<Zeroizing<String>>,
    expected_binding: Option<crate::credentials::Binding>,
    allow_prepared_target_retry: bool,
    computer_attempt: Option<uuid::Uuid>,
) -> BridgeResult<()> {
    let operation = crate::admit_update_operation(state)?;
    let metadata = identity.metadata().clone();
    let origin = identity.origin().to_owned();
    let vault_secret = passphrase.clone();
    let portable = native_identity_credential(identity)?;
    let (credential, anchor) = parse_anchored_import(&portable)?;
    let credential = std::sync::Arc::new(credential);
    drop(portable);
    let previous = state.config()?;
    let target_binding = credential.binding();
    computer::check_computer_install_access(state, &target_binding, computer_attempt)?;
    let installed_target_matches = || {
        prepared_target_retry_matches(
            &*state.store,
            previous.active_binding(),
            &target_binding,
            &credential,
            target_binding.database_path(&state.root).exists(),
        )
    };
    if previous.active_binding() != expected_binding.as_ref()
        && (!allow_prepared_target_retry || !installed_target_matches()?)
    {
        return Err(BridgeError::new(
            "credential-changed",
            "The active credential changed while enrollment was in progress.",
        ));
    }
    let permit = if previous.active_binding() != Some(&target_binding) {
        Some(crate::lifecycle::prepare_switch(app).await?)
    } else {
        None
    };
    let result = async {
        state.update_config(|config| config.select_origin(&credential.origin))?;
        crate::verify_import(state, &credential, computer_attempt).await?;
        crate::activate_anchored_locked(
            state,
            credential,
            anchor,
            Some(&operation),
            computer_attempt,
        )
        .await
    }
    .await;
    if let Err(error) = result {
        let rollback = previous;
        let _ = state.update_config(|config| *config = rollback);
        return Err(error);
    }
    if let Some(permit) = permit {
        permit.finish().await?;
    }
    (state.notifier)();
    let session = state
        .session_admitted_for_computer(&operation, computer_attempt)
        .await?
        .ok_or_else(BridgeError::no_session)?;
    if identity
        .activate_verified_handoff(&session.client)
        .map_err(|_| enrollment_error())?
    {
    } else {
        let fingerprint = metadata
            .profile
            .fingerprint()
            .map_err(|_| enrollment_error())?;
        let passphrase = passphrase.ok_or_else(enrollment_error)?;
        crate::unlock_with(
            state,
            &session,
            metadata.profile,
            metadata.header,
            passphrase,
            fingerprint,
        )
        .await?;
    }
    if let Some(vault_secret) = vault_secret {
        persist_binding_secret(
            &*state.store,
            &session.binding.vault_secret_account(),
            &vault_secret,
            &origin,
        );
    }
    Ok(())
}

/// A prepared claimant may retry only after the exact credential and database it installed are
/// active. This excludes a user/server switch that happened while installation was failing.
pub(crate) fn prepared_target_retry_matches(
    store: &dyn SecretStore,
    active_binding: Option<&crate::credentials::Binding>,
    target_binding: &crate::credentials::Binding,
    credential: &ImportedCredential,
    database_exists: bool,
) -> BridgeResult<bool> {
    if active_binding != Some(target_binding) || !database_exists {
        return Ok(false);
    }
    Ok(stored_credential(store, target_binding)?
        .is_some_and(|stored| stored.device_token == credential.device_token))
}

pub(crate) fn discovery_origin(state: &AppState, origin: Option<String>) -> BridgeResult<String> {
    Ok(match origin {
        Some(value) => origin::validate_origin(&value)?,
        None => {
            let retained_origin = {
                let controller = state
                    .enrollment
                    .lock()
                    .map_err(|_| BridgeError::host_state())?;
                controller
                    .computer_claimant
                    .as_ref()
                    .and(controller.origin.clone())
            };
            if let Some(origin) = retained_origin {
                return Ok(origin);
            }
            state
                .config()?
                .origin
                .ok_or_else(|| BridgeError::new("server-required", "Enter a server URL first."))?
        }
    })
}

#[tauri::command]
pub async fn enrollment_discover(
    window: WebviewWindow,
    state: State<'_, AppState>,
    hosted: State<'_, crate::hosted::HostedState>,
    origin: Option<String>,
) -> BridgeResult<EnrollmentView> {
    let _operation = crate::admit_update_operation(&state)?;
    crate::require_main(window.label())?;
    let _import = state.import_lock.lock().await;
    let selected = discovery_origin(&state, origin)?;
    if let Some(view) = computer::retained_discovery_view(
        &*state
            .enrollment
            .lock()
            .map_err(|_| BridgeError::host_state())?,
        &selected,
    )? {
        return Ok(view);
    }
    let discovery_epoch = cancel_owner_operation(&state.enrollment)?;
    let response = fetch_instance(selected.clone()).await?;
    let (saved_identity, existing, has_gateway) = discovery_identity(&state, &selected).await?;
    let existing_role = existing.as_ref().map(ExistingIdentity::role);
    let hosted_account_session = response.mode == DeploymentMode::Hosted
        && existing_role.is_none()
        && crate::hosted::has_enrollment_account_session(&state, &hosted, &selected).await;
    if existing_role == Some(EnrollmentRole::Owner) {
        let _ = tombstone_if_present(&*state.store, &owner_checkpoint_key(&selected));
        if let Some(session) = state.session().await? {
            if session.binding.origin == selected {
                let verify = |secret: &str| {
                    matches!(
                        existing.as_ref(),
                        Some(ExistingIdentity::Owner(profile, header))
                            if EnrollmentClient::for_existing_owner(
                                selected.clone(),
                                ClientKind::Desktop,
                                DEVICE_NAME.into(),
                                profile.clone(),
                                header.clone(),
                            )
                            .and_then(|client| client.owner_passphrase_matches(secret))
                            .unwrap_or(false)
                    )
                };
                let _ = sweep_pending_secret(
                    &*state.store,
                    &selected,
                    &session.binding.vault_secret_account(),
                    verify,
                );
                let _ = crate::hosted::sweep_verified_pending_secret(
                    &*state.store,
                    &session.binding,
                    verify,
                );
            }
        }
    }
    let can_resume_pending = can_restore_owner_checkpoint(response.mode, existing.is_some());
    let pending_owner = if can_resume_pending {
        restore_pending_owner(&*state.store, &selected)?
    } else {
        None
    };
    if can_resume_pending && pending_owner.is_none() {
        // A secret without its resume checkpoint cannot authorize a replay. Treat it as an
        // interrupted pre-checkpoint write and remove it on the next discovery.
        let _ = tombstone_if_present(&*state.store, &owner_secret_key(&selected));
    }
    let pending_vault_request = if response.mode == DeploymentMode::Community && existing.is_none()
    {
        restore_pending_vault_request(&*state.store, &selected)?
    } else {
        None
    };
    let (pending_client, resumed_pending) =
        choose_pending_client(pending_owner, pending_vault_request);
    // An existing device stays ready with its own credential; only an owner gets an invitation client.
    let client = match (existing, pending_client) {
        (Some(ExistingIdentity::Owner(profile, header)), _) => Some(
            EnrollmentClient::for_existing_owner(
                selected.clone(),
                ClientKind::Desktop,
                DEVICE_NAME.into(),
                profile,
                header,
            )
            .map_err(|_| enrollment_error())?,
        ),
        (Some(ExistingIdentity::Device), _) => None,
        (None, Some(client)) => Some(client),
        (None, None) => Some(
            EnrollmentClient::new(selected.clone(), ClientKind::Desktop, DEVICE_NAME.into())
                .map_err(|_| enrollment_error())?,
        ),
    };

    let mut controller = state
        .enrollment
        .lock()
        .map_err(|_| BridgeError::host_state())?;
    if controller.operation_epoch != discovery_epoch {
        return Ok(controller.view());
    }
    apply_discovery(
        &mut controller,
        selected,
        response,
        existing_role,
        client,
        DiscoveryState {
            resumed_pending,
            has_gateway,
            new_identity: !saved_identity && existing_role.is_none(),
        },
    );
    controller.hosted_account_session = hosted_account_session;
    Ok(controller.view())
}

pub(crate) async fn discovery_identity(
    state: &AppState,
    selected: &str,
) -> BridgeResult<(bool, Option<ExistingIdentity>, Option<bool>)> {
    let saved_identity = saved_identity_for_origin(state, selected)?;
    let existing = existing_identity(state, selected).await?;
    let has_gateway = gateway_presence(state, selected).await?;
    Ok((saved_identity, existing, has_gateway))
}

#[tauri::command]
pub async fn enrollment_start_over(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> BridgeResult<EnrollmentView> {
    let _operation = crate::admit_update_operation(&state)?;
    crate::require_main(window.label())?;
    let view = start_over_core(&state.enrollment, &*state.store, fetch_instance).await?;
    crate::diagnostics::wipe_auto_share_on_lifecycle_end(&*state.store).await;
    Ok(view)
}

pub(crate) struct DiscoveryState {
    pub(crate) resumed_pending: bool,
    pub(crate) has_gateway: Option<bool>,
    pub(crate) new_identity: bool,
}

/// Applies a discovery result. An existing device keeps its client when the origin is unchanged.
pub(crate) fn apply_discovery(
    controller: &mut Controller,
    selected: String,
    response: InstanceInfo,
    existing_role: Option<EnrollmentRole>,
    client: Option<EnrollmentClient>,
    state: DiscoveryState,
) {
    let DiscoveryState {
        resumed_pending,
        has_gateway,
        new_identity,
    } = state;
    let same_origin = controller.origin.as_deref() == Some(selected.as_str());
    controller.origin = Some(selected);
    controller.can_connect_computer = new_identity && response.claimed;
    controller.new_identity = new_identity;
    controller.info = Some(response);
    match client {
        Some(client) => controller.client = Some(client),
        None if !same_origin => controller.client = None,
        None => {}
    }
    controller.owner_resume = resumed_pending;
    controller.owner_passphrase = None;
    controller.vault_request_state = controller
        .client
        .as_ref()
        .and_then(EnrollmentClient::pending_vault_request)
        .map(|_| "pending".into());
    controller.vault_creation_in_flight = controller
        .client
        .as_ref()
        .is_some_and(EnrollmentClient::has_prepared_owner_material);
    controller.phone_operation_epoch = None;
    controller.has_gateway = has_gateway;
    set_identity_ready(controller, existing_role);
}

/// Returns the unlocked identity for `selected`, if this app already holds one.
pub(crate) async fn existing_identity(
    state: &AppState,
    selected: &str,
) -> BridgeResult<Option<ExistingIdentity>> {
    if state
        .config()?
        .active_binding()
        .is_none_or(|binding| binding.origin != selected)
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
    let role = session
        .status
        .lock()
        .map_err(|_| BridgeError::host_state())?
        .device_role
        .clone();
    let unlocked = crate::sync::blocking({
        let session = session.clone();
        move || {
            session
                .client
                .key_status()
                .map(|status| status.active_epoch.is_some())
                .map_err(crate::core_error)
        }
    })
    .await?;
    if !unlocked || session.binding.origin != selected {
        return Ok(None);
    }
    match role.as_deref() {
        Some("owner") => {
            let vault = crate::fetch_vault(
                &session.api,
                &session.binding.vault_id,
                &session.binding.device_id,
            )
            .await?;
            let (profile, header) = crate::vault_header(&vault)?;
            Ok(Some(ExistingIdentity::Owner(profile, header)))
        }
        Some("device") => Ok(Some(ExistingIdentity::Device)),
        _ => Ok(None),
    }
}

/// A configured binding is treated as a saved identity even if its protected credential was
/// removed: replacing it could strand its local database. Reading each matching credential also
/// makes secure-store failures fail closed before the setup UI offers claimant enrollment.
pub(crate) fn saved_identity_for_origin(state: &AppState, origin: &str) -> BridgeResult<bool> {
    let config = state.config()?;
    let bindings: Vec<_> = config
        .bindings
        .iter()
        .filter(|known| known.binding.origin == origin)
        .map(|known| known.binding.clone())
        .collect();
    for binding in bindings {
        let _ = stored_credential(&*state.store, &binding)?;
    }
    Ok(config
        .bindings
        .iter()
        .any(|known| known.binding.origin == origin))
}

#[tauri::command]
pub async fn enrollment_create_owner(
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, AppState>,
    hosted: State<'_, crate::hosted::HostedState>,
    input: Option<UsernameInput>,
) -> BridgeResult<EnrollmentView> {
    let _operation = crate::admit_update_operation(&state)?;
    crate::require_main(window.label())?;
    if state
        .enrollment
        .lock()
        .map_err(|_| BridgeError::host_state())?
        .info
        .as_ref()
        .is_some_and(|info| info.mode == DeploymentMode::Hosted)
    {
        let outcome = crate::hosted::provision_enrollment(&app, &state, &hosted).await?;
        let has_gateway = if outcome == crate::hosted::ProvisionOutcome::Completed {
            refresh_gateway_presence(&state).await?
        } else {
            None
        };
        let mut controller = state
            .enrollment
            .lock()
            .map_err(|_| BridgeError::host_state())?;
        apply_hosted_owner_outcome(&mut controller, outcome, has_gateway);
        return Ok(controller.view());
    }

    let expected_binding = state.config()?.active_binding().cloned();
    let app_ref = &app;
    let state_ref = &*state;
    let completed = create_owner_core(
        &state_ref.enrollment,
        &*state_ref.store,
        expected_binding,
        input.and_then(|value| value.username).unwrap_or_default(),
        |purpose| dialogs::passphrase(app_ref, purpose),
        || Zeroizing::new(peppy_crypto::passphrase::generate_passphrase()),
        |origin, request| async move {
            post(
                &http(&origin)?,
                &origin,
                enrollment::routes::INSTANCE_CLAIM,
                request,
                None,
                None,
            )
            .await
        },
        |mut identity, passphrase, expected_binding| async move {
            install_identity(
                app_ref,
                state_ref,
                &mut identity,
                Some(passphrase),
                expected_binding,
                false,
            )
            .await
        },
    )
    .await;
    let outcome = match completed {
        Ok(outcome) => outcome,
        Err(error) if first_claim_error_keeps_setup_view(error.code) => {
            let mut view = state
                .enrollment
                .lock()
                .map_err(|_| BridgeError::host_state())?
                .view();
            view.stage = "error";
            view.error_code = Some(error.code.into());
            return Ok(view);
        }
        Err(error) => return Err(error),
    };

    let has_gateway = match &outcome {
        OwnerCreation::Activated { .. } => refresh_gateway_presence(&state).await?,
        OwnerCreation::Cancelled => None,
    };
    let mut controller = state
        .enrollment
        .lock()
        .map_err(|_| BridgeError::host_state())?;
    if matches!(outcome, OwnerCreation::Activated { .. }) {
        controller.has_gateway = has_gateway;
        Ok(EnrollmentView {
            stage: "ready",
            owner: Some(true),
            ..controller.view()
        })
    } else {
        Ok(controller.view())
    }
}

pub(super) fn apply_hosted_owner_outcome(
    controller: &mut Controller,
    outcome: crate::hosted::ProvisionOutcome,
    has_gateway: Option<bool>,
) {
    if outcome == crate::hosted::ProvisionOutcome::Completed {
        controller.ready = true;
        controller.owner = true;
        controller.has_gateway = has_gateway;
    }
}

pub(crate) fn first_claim_error_keeps_setup_view(code: &str) -> bool {
    matches!(
        code,
        "invalid_setup_token" | "setup_window_closed" | "instance_already_claimed"
    )
}

#[tauri::command]
pub async fn enrollment_sign_in(
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, AppState>,
    hosted: State<'_, crate::hosted::HostedState>,
    input: Option<UsernameInput>,
) -> BridgeResult<EnrollmentView> {
    let _operation = crate::admit_update_operation(&state)?;
    crate::require_main(window.label())?;
    if state
        .enrollment
        .lock()
        .map_err(|_| BridgeError::host_state())?
        .info
        .as_ref()
        .is_some_and(|info| info.mode == DeploymentMode::Hosted)
    {
        crate::hosted::hosted_sign_in(window, app, state.clone(), hosted, "google".into()).await?;
        let mut controller = state
            .enrollment
            .lock()
            .map_err(|_| BridgeError::host_state())?;
        return Ok(record_hosted_sign_in(&mut controller));
    }
    let Some(password) = dialogs::passphrase(&app, PassphrasePurpose::AdminPassword).await? else {
        return Ok(state
            .enrollment
            .lock()
            .map_err(|_| BridgeError::host_state())?
            .view());
    };
    let origin = state
        .enrollment
        .lock()
        .map_err(|_| BridgeError::host_state())?
        .origin()?
        .to_owned();
    let request = serde_json::to_string(&InstanceLoginRequest {
        username: input.and_then(|value| value.username).unwrap_or_default(),
        admin_password: password.to_string(),
        client: ClientKind::Desktop,
    })
    .map_err(|_| enrollment_error())?;
    let response: peppy_hosted_api::enrollment::InstanceSession = serde_json::from_str(
        &post(
            &http(&origin)?,
            &origin,
            enrollment::routes::INSTANCE_SESSION,
            request,
            None,
            None,
        )
        .await?,
    )
    .map_err(|_| enrollment_error())?;
    let mut controller = state
        .enrollment
        .lock()
        .map_err(|_| BridgeError::host_state())?;
    controller.admin_session = Some(Zeroizing::new(
        response.session_token.ok_or_else(enrollment_error)?,
    ));
    Ok(controller.view())
}

/// A completed hosted sign-in advances this computer to device admission.
pub(crate) fn record_hosted_sign_in(controller: &mut Controller) -> EnrollmentView {
    controller.hosted_account_session = true;
    controller.view()
}

#[tauri::command]
pub async fn enrollment_connect_shared_secret(
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, AppState>,
    hosted: State<'_, crate::hosted::HostedState>,
    input: Option<VaultOwnerInput>,
) -> BridgeResult<EnrollmentView> {
    let _operation = crate::admit_update_operation(&state)?;
    crate::require_main(window.label())?;
    let expected_binding = state.config()?.active_binding().cloned();
    let Some(passphrase) = dialogs::passphrase(&app, PassphrasePurpose::Unlock).await? else {
        return Ok(state
            .enrollment
            .lock()
            .map_err(|_| BridgeError::host_state())?
            .view());
    };
    let (origin, challenge_request) = {
        let mut controller = state
            .enrollment
            .lock()
            .map_err(|_| BridgeError::host_state())?;
        let origin = controller.origin()?.to_owned();
        let request = admission_client(&mut controller)?
            .manual_challenge_request(None, input.and_then(|value| value.vault_owner))
            .map_err(|_| enrollment_error())?;
        (origin, request)
    };
    let client = http(&origin)?;
    let account_session = hosted_account_header(&state, &hosted, &origin).await?;
    let challenge_json = match post(
        &client,
        &origin,
        enrollment::routes::ENROLLMENT_CHALLENGES,
        challenge_request,
        None,
        account_session.as_ref().map(|value| value.as_str()),
    )
    .await
    {
        Err(error) if error.code == "vault_owner_required" => {
            let mut view = state
                .enrollment
                .lock()
                .map_err(|_| BridgeError::host_state())?
                .view();
            view.stage = "locked";
            view.vault_owner_required = Some(true);
            return Ok(view);
        }
        Err(error) => return Err(error),
        Ok(response) => response,
    };
    let challenge: AdmissionChallenge =
        serde_json::from_str(&challenge_json).map_err(|_| enrollment_error())?;
    let complete_request = state
        .enrollment
        .lock()
        .map_err(|_| BridgeError::host_state())?
        .client
        .as_mut()
        .ok_or_else(enrollment_error)?
        .complete_manual_challenge_request(challenge_json, passphrase.to_string())
        .map_err(|_| enrollment_error())?;
    let complete_json = post(
        &client,
        &origin,
        &format!(
            "{}/{}/complete",
            enrollment::routes::ENROLLMENT_CHALLENGES,
            challenge.enrollment_id
        ),
        complete_request,
        None,
        account_session.as_ref().map(|value| value.as_str()),
    )
    .await?;
    let mut identity = state
        .enrollment
        .lock()
        .map_err(|_| BridgeError::host_state())?
        .client
        .as_mut()
        .ok_or_else(enrollment_error)?
        .finish_manual_admission(complete_json, passphrase.to_string())
        .map_err(|_| enrollment_error())?;
    let role = identity.metadata().role;
    install_identity(
        &app,
        &state,
        &mut identity,
        Some(passphrase),
        expected_binding,
        false,
    )
    .await?;
    let has_gateway = refresh_gateway_presence(&state).await?;
    let mut controller = state
        .enrollment
        .lock()
        .map_err(|_| BridgeError::host_state())?;
    controller.has_gateway = has_gateway;
    set_identity_ready(&mut controller, Some(role));
    Ok(EnrollmentView {
        stage: "ready",
        ..controller.view()
    })
}

#[tauri::command]
pub async fn enrollment_begin_vault_request(
    window: WebviewWindow,
    state: State<'_, AppState>,
    input: BeginVaultRequestInput,
) -> BridgeResult<EnrollmentView> {
    let _operation = crate::admit_update_operation(&state)?;
    crate::require_main(window.label())?;
    let invite = EnrollmentClient::parse_vault_invite_link(&input.invite_link)
        .map_err(|_| enrollment_error())?;
    let epoch = begin_owner_operation(&state.enrollment)?;
    let (origin, request, checkpoint) = {
        let mut controller = state
            .enrollment
            .lock()
            .map_err(|_| BridgeError::host_state())?;
        if controller.operation_epoch != epoch {
            return Ok(controller.view());
        }
        if controller.origin.as_deref() != Some(invite.origin.as_str()) {
            return Err(BridgeError::new(
                "invite_invalid",
                "This invite belongs to a different server.",
            ));
        }
        let client = admission_client(&mut controller)?;
        let request = client
            .begin_vault_request(
                invite.origin.clone(),
                invite.invite_token,
                input.display_name,
            )
            .map_err(|_| enrollment_error())?;
        let checkpoint = Zeroizing::new(client.checkpoint().map_err(|_| enrollment_error())?);
        controller.vault_request_state = Some("pending".into());
        (invite.origin, request, checkpoint)
    };
    {
        let controller = state
            .enrollment
            .lock()
            .map_err(|_| BridgeError::host_state())?;
        if controller.operation_epoch != epoch {
            return Ok(controller.view());
        }
        state
            .store
            .set(&vault_request_checkpoint_key(&origin), &checkpoint)?;
    }
    if !owner_operation_current(&state.enrollment, epoch)? {
        return Ok(state
            .enrollment
            .lock()
            .map_err(|_| BridgeError::host_state())?
            .view());
    }
    let response = match post(
        &http(&origin)?,
        &origin,
        enrollment::routes::INSTANCE_VAULT_REQUESTS,
        request,
        None,
        None,
    )
    .await
    {
        Ok(response) => response,
        Err(error) if definitive_vault_request_error(error.code) => {
            let mut controller = state
                .enrollment
                .lock()
                .map_err(|_| BridgeError::host_state())?;
            if controller.operation_epoch != epoch {
                return Ok(controller.view());
            }
            clear_vault_request_locked(&mut controller, &*state.store, &origin)?;
            return Err(error);
        }
        Err(error) => return Err(error),
    };
    let controller = state
        .enrollment
        .lock()
        .map_err(|_| BridgeError::host_state())?;
    if controller.operation_epoch != epoch {
        return Ok(controller.view());
    }
    controller
        .client
        .as_ref()
        .ok_or_else(enrollment_error)?
        .accept_vault_request_created(response)
        .map_err(|_| enrollment_error())?;
    let checkpoint = controller
        .client
        .as_ref()
        .ok_or_else(enrollment_error)?
        .checkpoint()
        .map_err(|_| enrollment_error())?;
    state
        .store
        .set(&vault_request_checkpoint_key(&origin), &checkpoint)?;
    Ok(controller.view())
}

#[tauri::command]
pub async fn enrollment_vault_request_status(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> BridgeResult<EnrollmentView> {
    let _operation = crate::admit_update_operation(&state)?;
    crate::require_main(window.label())?;
    let epoch = begin_owner_operation(&state.enrollment)?;
    let resubmit = {
        let mut controller = state
            .enrollment
            .lock()
            .map_err(|_| BridgeError::host_state())?;
        let origin = controller.origin()?.to_owned();
        let Some(client) = controller.client.as_mut() else {
            return Err(enrollment_error());
        };
        if !client.vault_request_accepted() {
            let request = client
                .begin_vault_request(origin.clone(), String::new(), String::new())
                .map_err(|_| enrollment_error())?;
            let checkpoint = client.checkpoint().map_err(|_| enrollment_error())?;
            Some((origin, request, checkpoint))
        } else {
            None
        }
    };
    if let Some((origin, request, checkpoint)) = resubmit {
        let terminal = resubmit_unaccepted_vault_request(
            &state.enrollment,
            &*state.store,
            epoch,
            &origin,
            request,
            &checkpoint,
            |request| {
                let origin = origin.clone();
                async move {
                    post(
                        &http(&origin)?,
                        &origin,
                        enrollment::routes::INSTANCE_VAULT_REQUESTS,
                        request,
                        None,
                        None,
                    )
                    .await
                }
            },
        )
        .await?;
        if let Some(view) = terminal {
            return Ok(view);
        }
    }
    let (origin, request_id, secret, known_state) = {
        let controller = state
            .enrollment
            .lock()
            .map_err(|_| BridgeError::host_state())?;
        let (origin, request_id, _) = controller
            .client
            .as_ref()
            .and_then(EnrollmentClient::pending_vault_request)
            .ok_or_else(enrollment_error)?;
        let secret = controller
            .client
            .as_ref()
            .ok_or_else(enrollment_error)?
            .vault_request_header()
            .map_err(|_| enrollment_error())?;
        (
            origin,
            request_id,
            secret,
            controller
                .vault_request_state
                .clone()
                .unwrap_or_else(|| "pending".into()),
        )
    };
    let response = match body(
        http(&origin)?
            .get(format!(
                "{origin}{}/{request_id}?wait=15",
                enrollment::routes::INSTANCE_VAULT_REQUESTS
            ))
            .header(enrollment::VAULT_REQUEST_HEADER, secret)
            .header(enrollment::KNOWN_STATE_HEADER, known_state)
            .send()
            .await
            .map_err(|_| NetError::Offline)?,
    )
    .await
    {
        Ok(response) => response,
        Err(error) if error.code == "request_not_found" => {
            let mut controller = state
                .enrollment
                .lock()
                .map_err(|_| BridgeError::host_state())?;
            if controller.operation_epoch != epoch {
                return Ok(controller.view());
            }
            clear_vault_request_locked(&mut controller, &*state.store, &origin)?;
            controller.vault_request_state = Some("expired".into());
            return Ok(controller.view());
        }
        Err(error) => return Err(error),
    };
    let mut controller = state
        .enrollment
        .lock()
        .map_err(|_| BridgeError::host_state())?;
    if controller.operation_epoch != epoch {
        return Ok(controller.view());
    }
    let status = controller
        .client
        .as_ref()
        .ok_or_else(enrollment_error)?
        .parse_vault_request_status(response)
        .map_err(|_| enrollment_error())?;
    controller.vault_request_state = Some(status.clone());
    if matches!(status.as_str(), "denied" | "expired") {
        controller
            .client
            .as_mut()
            .ok_or_else(enrollment_error)?
            .clear_vault_request();
        tombstone_vault_request_checkpoint(&*state.store, &origin)?;
    }
    Ok(controller.view())
}

/// A vault-creation request whose recovery phrase and request checkpoint are durable.
pub(crate) struct PreparedVaultCreation {
    pub(crate) origin: String,
    pub(crate) request: String,
    pub(crate) passphrase: Zeroizing<String>,
}

/// Rejects a phrase that does not open locally prepared owner material. Without prepared
/// material there is nothing to match yet, so any acceptable phrase may be used.
pub(crate) fn verify_vault_phrase(client: &EnrollmentClient, passphrase: &str) -> BridgeResult<()> {
    if client.has_prepared_owner_material()
        && !client
            .owner_passphrase_matches(passphrase)
            .map_err(|_| enrollment_error())?
    {
        return Err(wrong_owner_passphrase());
    }
    Ok(())
}

/// Selects, verifies and durably stores the vault recovery phrase, then checkpoints the creation
/// request. Returns `None` when the operation was cancelled or superseded.
///
/// The verified phrase is retained in the controller before its first write, so a retry after a
/// failed write stores that same phrase instead of generating or prompting for another one.
pub(crate) async fn prepare_vault_creation<P, PF, G>(
    controller: &std::sync::Mutex<Controller>,
    store: &dyn SecretStore,
    epoch: u64,
    username: String,
    admin_password: &Zeroizing<String>,
    prompt_recovery_phrase: P,
    generate: G,
) -> BridgeResult<Option<PreparedVaultCreation>>
where
    P: FnOnce() -> PF,
    PF: std::future::Future<Output = BridgeResult<Option<Zeroizing<String>>>>,
    G: FnOnce() -> Zeroizing<String>,
{
    let (retained, secret_origin, has_prepared_material) = {
        let controller = controller.lock().map_err(|_| BridgeError::host_state())?;
        (
            controller.owner_passphrase.clone(),
            controller.origin()?.to_owned(),
            controller
                .client
                .as_ref()
                .is_some_and(EnrollmentClient::has_prepared_owner_material),
        )
    };
    let passphrase = if let Some(passphrase) = retained {
        passphrase
    } else if let Some(passphrase) = read_text_secret(store, &vault_secret_key(&secret_origin))? {
        passphrase
    } else if has_prepared_material {
        let Some(passphrase) = prompt_recovery_phrase().await? else {
            return Ok(None);
        };
        passphrase
    } else {
        generate()
    };
    {
        let mut controller = controller.lock().map_err(|_| BridgeError::host_state())?;
        if controller.operation_epoch != epoch {
            return Ok(None);
        }
        verify_vault_phrase(
            controller.client.as_ref().ok_or_else(enrollment_error)?,
            &passphrase,
        )?;
        controller.owner_passphrase = Some(passphrase.clone());
    }
    persist_pending_secret(store, &vault_secret_key(&secret_origin), &passphrase)?;
    let (origin, request, checkpoint, was_in_flight) = {
        let mut controller = controller.lock().map_err(|_| BridgeError::host_state())?;
        if controller.operation_epoch != epoch {
            return Ok(None);
        }
        let origin = controller.origin()?.to_owned();
        let client = controller.client.as_mut().ok_or_else(enrollment_error)?;
        verify_vault_phrase(client, &passphrase)?;
        let request = client
            .create_vault_request(username, admin_password.to_string(), passphrase.to_string())
            .map_err(|_| enrollment_error())?;
        let checkpoint = Zeroizing::new(client.checkpoint().map_err(|_| enrollment_error())?);
        let was_in_flight = std::mem::replace(&mut controller.vault_creation_in_flight, true);
        (origin, request, checkpoint, was_in_flight)
    };
    if let Err(error) = store.set(&vault_request_checkpoint_key(&origin), &checkpoint) {
        // Nothing durable references this attempt; let cancel and retry treat it as not started.
        let mut controller = controller.lock().map_err(|_| BridgeError::host_state())?;
        if controller.operation_epoch == epoch {
            controller.vault_creation_in_flight = was_in_flight;
        }
        return Err(error);
    }
    Ok(Some(PreparedVaultCreation {
        origin,
        request,
        passphrase,
    }))
}

#[tauri::command]
pub async fn enrollment_create_vault(
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, AppState>,
    input: UsernameInput,
) -> BridgeResult<EnrollmentView> {
    let _operation = crate::admit_update_operation(&state)?;
    crate::require_main(window.label())?;
    let epoch = begin_owner_operation(&state.enrollment)?;
    let Some(password) = collect_new_admin_password(&state.enrollment, epoch, |purpose| {
        dialogs::passphrase(&app, purpose)
    })
    .await?
    else {
        return Ok(state
            .enrollment
            .lock()
            .map_err(|_| BridgeError::host_state())?
            .view());
    };
    let expected_binding = state.config()?.active_binding().cloned();
    let Some(PreparedVaultCreation {
        origin,
        request,
        passphrase,
    }) = prepare_vault_creation(
        &state.enrollment,
        &*state.store,
        epoch,
        input.username.unwrap_or_default(),
        &password,
        || dialogs::passphrase(&app, PassphrasePurpose::RecoverVaultSecret),
        || Zeroizing::new(peppy_crypto::passphrase::generate_passphrase()),
    )
    .await?
    else {
        return Ok(state
            .enrollment
            .lock()
            .map_err(|_| BridgeError::host_state())?
            .view());
    };
    let response = match post(
        &http(&origin)?,
        &origin,
        enrollment::routes::INSTANCE_VAULTS,
        request,
        None,
        None,
    )
    .await
    {
        Err(error) if matches!(error.code, "username_taken" | "invalid_username") => {
            let mut controller = state
                .enrollment
                .lock()
                .map_err(|_| BridgeError::host_state())?;
            controller.vault_request_state = Some("approved".into());
            let mut view = controller.view();
            view.error_code = Some(error.code.into());
            return Ok(view);
        }
        Err(error)
            if error.code == "request_not_approved"
                && !state
                    .enrollment
                    .lock()
                    .map_err(|_| BridgeError::host_state())?
                    .client
                    .as_ref()
                    .is_some_and(EnrollmentClient::has_prepared_owner_material) =>
        {
            let mut controller = state
                .enrollment
                .lock()
                .map_err(|_| BridgeError::host_state())?;
            if controller.operation_epoch != epoch {
                return Ok(controller.view());
            }
            clear_vault_request_locked(&mut controller, &*state.store, &origin)?;
            controller.vault_request_state = Some("expired".into());
            return Ok(controller.view());
        }
        Err(error) => return Err(error),
        Ok(response) => response,
    };
    let mut identity = {
        let controller = state
            .enrollment
            .lock()
            .map_err(|_| BridgeError::host_state())?;
        if controller.operation_epoch != epoch {
            return Ok(controller.view());
        }
        controller
            .client
            .as_ref()
            .ok_or_else(enrollment_error)?
            .finish_owner_admission(response, passphrase.to_string())
            .map_err(|_| enrollment_error())?
    };
    install_identity(
        &app,
        &state,
        &mut identity,
        Some(passphrase),
        expected_binding,
        false,
    )
    .await?;
    // The identity is durably imported; never retain the request secret merely because a later
    // UI operation was cancelled or superseded.
    tombstone_vault_request_checkpoint(&*state.store, &origin)?;
    if !owner_operation_current(&state.enrollment, epoch)? {
        return Ok(state
            .enrollment
            .lock()
            .map_err(|_| BridgeError::host_state())?
            .view());
    }
    let mut controller = state
        .enrollment
        .lock()
        .map_err(|_| BridgeError::host_state())?;
    controller
        .client
        .as_mut()
        .ok_or_else(enrollment_error)?
        .clear_vault_request();
    controller.vault_request_state = None;
    controller.vault_creation_in_flight = false;
    controller.owner_passphrase = None;
    controller.ready = true;
    controller.owner = true;
    Ok(controller.view())
}

/// Rebuild the in-memory invitation client after a process restart. This is deliberately guarded
/// by the selected origin and the unlocked owner identity; a credential for another server must
/// never become an invitation authority here.
pub(crate) async fn ensure_owner_client(state: &AppState) -> BridgeResult<()> {
    let origin = state
        .enrollment
        .lock()
        .map_err(|_| BridgeError::host_state())?
        .origin
        .clone()
        .ok_or_else(enrollment_error)?;
    if state
        .enrollment
        .lock()
        .map_err(|_| BridgeError::host_state())?
        .client
        .is_some()
    {
        return Ok(());
    }
    let Some(ExistingIdentity::Owner(profile, header)) = existing_identity(state, &origin).await?
    else {
        return Err(enrollment_error());
    };
    let client = EnrollmentClient::for_existing_owner(
        origin.clone(),
        ClientKind::Desktop,
        DEVICE_NAME.into(),
        profile,
        header,
    )
    .map_err(|_| enrollment_error())?;
    let mut controller = state
        .enrollment
        .lock()
        .map_err(|_| BridgeError::host_state())?;
    if controller.origin.as_deref() != Some(origin.as_str()) {
        return Err(enrollment_error());
    }
    controller.client.get_or_insert(client);
    Ok(())
}

#[tauri::command]
pub async fn enrollment_cancel(
    window: WebviewWindow,
    state: State<'_, AppState>,
    hosted: State<'_, crate::hosted::HostedState>,
) -> BridgeResult<()> {
    let _operation = crate::admit_update_operation(&state)?;
    crate::require_main(window.label())?;
    let _import = state.import_lock.lock().await;
    retire_surfaced_phone_completion(&state.enrollment)?;
    let epoch = begin_owner_operation(&state.enrollment)?;
    let id = state
        .enrollment
        .lock()
        .map_err(|_| BridgeError::host_state())?
        .invitation_id;
    if let Some(id) = id {
        refresh_invitation(&state, &hosted).await?;
        if !phone_invitation_is_cancelable(&state.enrollment, id)? {
            return Err(BridgeError::new(
                "enrollment-state",
                "This phone connection can no longer be cancelled.",
            ));
        }
        let session = state.require_session().await?;
        let origin = session.api.origin().to_owned();
        let account = hosted_account_header(&state, &hosted, &origin).await?;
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
    }
    finish_enrollment_cancel(&state.enrollment, &*state.store, epoch, id)
}

#[tauri::command]
pub async fn enrollment_sign_out(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> BridgeResult<()> {
    let _operation = crate::admit_update_operation(&state)?;
    crate::require_main(window.label())?;
    {
        let mut controller = state
            .enrollment
            .lock()
            .map_err(|_| BridgeError::host_state())?;
        controller.admin_session = None;
        controller.hosted_account_session = false;
    }
    crate::diagnostics::wipe_auto_share_on_lifecycle_end(&*state.store).await;
    Ok(())
}
