use super::*;
use tauri::State;

pub(crate) fn owner_checkpoint_key(origin: &str) -> String {
    format!("{OWNER_CHECKPOINT_PREFIX}{origin}")
}

pub(crate) fn pending_secret_key(prefix: &str, origin: &str) -> String {
    let digest = Sha256::digest(origin.as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{prefix}{hex}")
}

pub(crate) fn owner_secret_key(origin: &str) -> String {
    pending_secret_key(OWNER_SECRET_PREFIX, origin)
}

pub(crate) fn vault_secret_key(origin: &str) -> String {
    pending_secret_key(VAULT_SECRET_PREFIX, origin)
}

pub(crate) fn read_text_secret(
    store: &dyn SecretStore,
    account: &str,
) -> BridgeResult<Option<Zeroizing<String>>> {
    let Some(value) = store.get(account)?.filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    String::from_utf8(value.to_vec())
        .map(Zeroizing::new)
        .map(Some)
        .map_err(|_| enrollment_error())
}

pub(crate) fn tombstone_pending_secrets(store: &dyn SecretStore, origin: &str) -> BridgeResult<()> {
    store.set(&owner_secret_key(origin), b"")?;
    store.set(&vault_secret_key(origin), b"")
}

pub(crate) fn tombstone_if_present(store: &dyn SecretStore, account: &str) -> BridgeResult<()> {
    if store.get(account)?.is_some_and(|value| !value.is_empty()) {
        store.set(account, b"")?;
    }
    Ok(())
}

pub(crate) fn vault_request_checkpoint_key(origin: &str) -> String {
    pending_secret_key(VAULT_REQUEST_CHECKPOINT_PREFIX, origin)
}

pub(crate) fn tombstone_vault_request_checkpoint(
    store: &dyn SecretStore,
    origin: &str,
) -> BridgeResult<()> {
    store.set(&vault_request_checkpoint_key(origin), b"")
}

pub(crate) fn definitive_vault_request_error(code: &str) -> bool {
    matches!(
        code,
        "invite_invalid" | "request_not_found" | "invalid_username" | "username_taken"
    )
}

/// Clears the vault request while the caller already holds the controller lock. Callers must
/// have verified `operation_epoch` under that same guard so a stale finish cannot wipe a newer
/// request or its checkpoint.
pub(crate) fn clear_vault_request_locked(
    controller: &mut Controller,
    store: &dyn SecretStore,
    origin: &str,
) -> BridgeResult<()> {
    controller
        .client
        .as_mut()
        .map(EnrollmentClient::clear_vault_request);
    controller.vault_request_state = None;
    controller.vault_creation_in_flight = false;
    tombstone_vault_request_checkpoint(store, origin)?;
    store.set(&vault_secret_key(origin), b"")
}

pub(crate) fn restore_pending_vault_request(
    store: &dyn SecretStore,
    origin: &str,
) -> BridgeResult<Option<EnrollmentClient>> {
    let Some(bytes) = store
        .get(&vault_request_checkpoint_key(origin))?
        .filter(|bytes| !bytes.is_empty())
    else {
        return Ok(None);
    };
    match EnrollmentClient::restore(bytes.to_vec())
        .ok()
        .filter(|client| {
            client
                .pending_vault_request()
                .is_some_and(|(request_origin, _, _)| request_origin == origin)
        }) {
        Some(client) => Ok(Some(client)),
        None => {
            tombstone_vault_request_checkpoint(store, origin)?;
            Ok(None)
        }
    }
}

pub(crate) fn tombstone_owner_checkpoint(
    store: &dyn SecretStore,
    origin: &str,
) -> BridgeResult<()> {
    store.set(&owner_checkpoint_key(origin), b"")
}

pub(crate) fn restore_pending_owner(
    store: &dyn SecretStore,
    origin: &str,
) -> BridgeResult<Option<EnrollmentClient>> {
    let Some(bytes) = store
        .get(&owner_checkpoint_key(origin))?
        .filter(|bytes| !bytes.is_empty())
    else {
        return Ok(None);
    };
    let restored = EnrollmentClient::restore(bytes.to_vec()).ok();
    match restored {
        Some(client) if client.is_pending_owner_creation_for_origin(origin) => Ok(Some(client)),
        _ => {
            tombstone_owner_checkpoint(store, origin)?;
            Ok(None)
        }
    }
}

pub(crate) fn vault_secret_mismatch() -> BridgeError {
    BridgeError::new(
        "vault-secret-mismatch",
        "The stored vault shared secret does not match the pending vault.",
    )
}

/// Stores recovery material before a checkpoint or request can reference it. A retry must prove
/// that a pre-existing protected value is the same phrase; replacing it could strand a pending
/// owner or vault operation behind a different secret.
pub(crate) fn persist_pending_secret(
    store: &dyn SecretStore,
    account: &str,
    secret: &Zeroizing<String>,
) -> BridgeResult<()> {
    match read_text_secret(store, account)? {
        Some(stored) if stored.as_str() != secret.as_str() => Err(vault_secret_mismatch()),
        Some(_) => Ok(()),
        None => store.set(account, secret.as_bytes()),
    }
}

/// Stores the verified vault secret for its device binding, then clears the origin's pending
/// copies. Activation has already committed, so failures are tolerated: a retained pending copy
/// is moved by the next discovery sweep instead of turning a completed enrollment into an error.
pub(crate) fn persist_binding_secret(
    store: &dyn SecretStore,
    binding_account: &str,
    secret: &str,
    origin: &str,
) {
    if store.set(binding_account, secret.as_bytes()).is_ok() {
        for pending_account in [owner_secret_key(origin), vault_secret_key(origin)] {
            if read_text_secret(store, &pending_account)
                .ok()
                .flatten()
                .is_some_and(|pending| pending.as_str() == secret)
            {
                let _ = tombstone_if_present(store, &pending_account);
            }
        }
    }
}

/// Moves a pending secret left by an interrupted post-activation write into the empty binding
/// account. A non-empty binding account is authoritative and is never overwritten here.
pub(crate) fn sweep_pending_secret(
    store: &dyn SecretStore,
    origin: &str,
    binding_account: &str,
    verify: impl Fn(&str) -> bool,
) -> BridgeResult<()> {
    if let Some(binding) = read_text_secret(store, binding_account)? {
        for pending_account in [owner_secret_key(origin), vault_secret_key(origin)] {
            if read_text_secret(store, &pending_account)?
                .is_some_and(|pending| pending.as_str() == binding.as_str())
            {
                let _ = tombstone_if_present(store, &pending_account);
            }
        }
        return Ok(());
    }
    for pending_account in [owner_secret_key(origin), vault_secret_key(origin)] {
        if let Some(secret) = read_text_secret(store, &pending_account)? {
            if verify(secret.as_str()) && store.set(binding_account, secret.as_bytes()).is_ok() {
                let _ = tombstone_if_present(store, &pending_account);
                break;
            }
        }
    }
    Ok(())
}

pub(crate) fn vault_secret_unavailable() -> BridgeError {
    BridgeError::new(
        "vault-secret-unavailable",
        "The vault shared secret is not stored on this device.",
    )
}

/// Reads the binding's stored vault secret. An absent or tombstoned value is unavailable.
pub(crate) fn stored_vault_secret(
    store: &dyn SecretStore,
    binding_account: &str,
) -> BridgeResult<Zeroizing<String>> {
    read_text_secret(store, binding_account)?.ok_or_else(vault_secret_unavailable)
}

/// Persists a phrase only after native unlock verification and only when this binding has none.
pub(crate) fn save_verified_vault_secret_if_empty(
    store: &dyn SecretStore,
    binding_account: &str,
    passphrase: &str,
) -> BridgeResult<()> {
    if read_text_secret(store, binding_account)?.is_none() {
        store.set(binding_account, passphrase.as_bytes())?;
    }
    Ok(())
}

#[tauri::command]
pub async fn reveal_vault_secret(
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, AppState>,
) -> BridgeResult<()> {
    let _operation = crate::admit_update_operation(&state)?;
    crate::require_main(window.label())?;
    let session = state.require_session().await?;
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
    if !unlocked {
        return Err(vault_secret_unavailable());
    }
    let secret = stored_vault_secret(&*state.store, &session.binding.vault_secret_account())?;
    dialogs::show_vault_secret(&app, secret).await
}
