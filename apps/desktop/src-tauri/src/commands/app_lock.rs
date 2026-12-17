//! App-lock IPC commands: status, retry, unlock and lock.

use crate::*;
use tauri::State;

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AppLockStatus {
    enabled: bool,
    locked: bool,
    storage_available: bool,
    pending: bool,
}

pub(crate) fn cached_app_lock_status(state: &AppState) -> AppLockStatus {
    let pending = state.app_lock_checking.load(Ordering::Acquire);
    AppLockStatus {
        enabled: !pending && state.app_lock_enabled.load(Ordering::Acquire),
        locked: state.app_locked.load(Ordering::Acquire),
        storage_available: state.app_lock_storage_available.load(Ordering::Acquire),
        pending,
    }
}

pub(crate) fn app_lock_actions_allowed(pending: bool, storage_available: bool) -> bool {
    !pending && storage_available
}

pub(crate) fn retry_app_lock_check_needed(
    locked: bool,
    pending: bool,
    storage_available: bool,
) -> bool {
    locked && (pending || !storage_available)
}

pub(crate) fn app_lock_check_allows_session_resume(succeeded: bool) -> bool {
    succeeded
}

/// Called on the main thread while tray_badge holds its current-session fence.
pub(crate) fn refresh_tray_lock_menu(
    app: &tauri::AppHandle,
    state: &AppState,
    badge: &tray_badge::TrayBadge,
    mark_all_read: Option<tray::MarkAllReadMenu>,
) {
    let lock = if state.app_lock_checking.load(Ordering::Acquire) {
        tray::LockMenu::Checking
    } else if !state.app_lock_storage_available.load(Ordering::Acquire) {
        tray::LockMenu::Unavailable
    } else if state.app_locked.load(Ordering::Acquire) || *badge == tray_badge::TrayBadge::Locked {
        tray::LockMenu::Locked
    } else {
        tray::LockMenu::Verified
    };
    let mark_all_read = if lock == tray::LockMenu::Verified {
        mark_all_read
    } else {
        None
    };
    let _ = tray::set_lock_and_mark_all_read_on_main(app, lock, mark_all_read);
}

pub(crate) fn refresh_lock_menu(app: &tauri::AppHandle, state: &AppState) {
    if state.app_lock_checking.load(Ordering::Acquire) {
        let _ = tray::set_lock_menu(app, tray::LockMenu::Checking);
    } else if !state.app_lock_storage_available.load(Ordering::Acquire) {
        let _ = tray::set_lock_menu(app, tray::LockMenu::Unavailable);
    } else if state.app_locked.load(Ordering::Acquire) {
        let _ = tray::set_lock_menu(app, tray::LockMenu::Locked);
    }
}

pub(crate) fn resume_session_after_app_lock_check(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        let Ok(operation) = admit_update_operation(&state) else {
            return;
        };
        let _ = state.session_admitted(&operation).await;
    });
}

pub(crate) fn begin_app_lock_check_state(
    checking: &AtomicBool,
    activation: &notification_activation::ActivationState,
) {
    let _effect = activation
        .effect_gate
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    checking.store(true, Ordering::Release);
    activation.invalidate_quick_reply_under_gate();
}

pub(crate) fn start_app_lock_check(app: tauri::AppHandle) {
    let state = app.state::<AppState>();
    if state
        .app_lock_check_running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    begin_app_lock_check_state(&state.app_lock_checking, &state.notification_activation);
    let generation = state.app_lock_check_generation.load(Ordering::Acquire);
    refresh_lock_menu(&app, &state);
    let store = state.store.clone();
    tauri::async_runtime::spawn(async move {
        let result = blocking(move || app_lock::status(&*store)).await;
        let state = app.state::<AppState>();
        let resume_session = app_lock_check_allows_session_resume(result.is_ok());
        if state.app_lock_check_generation.load(Ordering::Acquire) == generation {
            match result {
                Ok(app_lock::Status::Disabled) => {
                    state
                        .app_lock_storage_available
                        .store(true, Ordering::Release);
                    state.app_lock_enabled.store(false, Ordering::Release);
                    state.app_locked.store(false, Ordering::Release);
                }
                Ok(app_lock::Status::Enabled) => {
                    state
                        .app_lock_storage_available
                        .store(true, Ordering::Release);
                    state.app_lock_enabled.store(true, Ordering::Release);
                    state.app_locked.store(true, Ordering::Release);
                    state.purge_staged_composer_snapshots();
                    state.plugins.retire();
                    clear_network_drafts_on_lock(&state).await;
                }
                Err(_) => {
                    state
                        .app_lock_storage_available
                        .store(false, Ordering::Release);
                    state.app_lock_enabled.store(false, Ordering::Release);
                    state.app_locked.store(true, Ordering::Release);
                    state.purge_staged_composer_snapshots();
                    state.plugins.retire();
                    clear_network_drafts_on_lock(&state).await;
                }
            }
        }
        state.app_lock_checking.store(false, Ordering::Release);
        state.app_lock_check_running.store(false, Ordering::Release);
        refresh_lock_menu(&app, &state);
        (state.notifier)();
        if resume_session {
            resume_session_after_app_lock_check(app);
        }
    });
}

#[tauri::command]
pub(crate) fn get_app_lock_status(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> BridgeResult<AppLockStatus> {
    require_main(window.label())?;
    Ok(cached_app_lock_status(&state))
}

#[tauri::command]
pub(crate) fn retry_app_lock_check(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
) -> BridgeResult<AppLockStatus> {
    require_main(window.label())?;
    let state = app.state::<AppState>();
    if !retry_app_lock_check_needed(
        state.app_locked.load(Ordering::Acquire),
        state.app_lock_checking.load(Ordering::Acquire),
        state.app_lock_storage_available.load(Ordering::Acquire),
    ) {
        return Ok(cached_app_lock_status(&state));
    }
    start_app_lock_check(app.clone());
    Ok(cached_app_lock_status(&app.state::<AppState>()))
}

/// Network drafts are in-memory only; an app lock drops them so no draft text survives a lock.
pub(crate) async fn clear_network_drafts_on_lock(state: &AppState) {
    let session = state.session.lock().await.clone();
    if let Some(session) = session {
        session.clear_network_drafts();
    }
}

#[tauri::command]
pub(crate) async fn unlock_app(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> BridgeResult<bool> {
    let _operation = admit_update_operation(&state)?;
    require_main(window.label())?;
    if !app_lock_actions_allowed(
        state.app_lock_checking.load(Ordering::Acquire),
        state.app_lock_storage_available.load(Ordering::Acquire),
    ) {
        return Ok(false);
    }
    if !state.app_locked.load(Ordering::Acquire) {
        return Ok(true);
    }
    let Some(password) =
        dialogs::passphrase(&app, dialogs::PassphrasePurpose::AppLockUnlock).await?
    else {
        return Ok(false);
    };
    let store = state.store.clone();
    let attempts = state.app_lock_attempts.clone();
    let verified = blocking(move || app_lock::verify(&*store, password, &attempts)).await?;
    if verified {
        state
            .app_lock_check_generation
            .fetch_add(1, Ordering::AcqRel);
        state.app_locked.store(false, Ordering::Release);
        refresh_lock_menu(&app, &state);
        (state.notifier)();
        resume_session_after_app_lock_check(app.clone());
    }
    Ok(verified)
}

#[tauri::command]
pub(crate) async fn set_app_lock(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    enabled: bool,
) -> BridgeResult<bool> {
    let _operation = admit_update_operation(&state)?;
    require_main(window.label())?;
    if !app_lock_actions_allowed(
        state.app_lock_checking.load(Ordering::Acquire),
        state.app_lock_storage_available.load(Ordering::Acquire),
    ) {
        return Ok(false);
    }
    let currently_enabled = matches!(app_lock::status(&*state.store)?, app_lock::Status::Enabled);
    if enabled == currently_enabled {
        return Ok(true);
    }
    if enabled {
        let Some(password) =
            dialogs::passphrase(&app, dialogs::PassphrasePurpose::AppLockCreate).await?
        else {
            return Ok(false);
        };
        let Some(confirm) =
            dialogs::passphrase(&app, dialogs::PassphrasePurpose::AppLockConfirm).await?
        else {
            return Ok(false);
        };
        if password != confirm {
            return Ok(false);
        }
        let store = state.store.clone();
        blocking(move || app_lock::enable(&*store, &password)).await?;
    } else {
        let Some(password) =
            dialogs::passphrase(&app, dialogs::PassphrasePurpose::AppLockDisable).await?
        else {
            return Ok(false);
        };
        let store = state.store.clone();
        let attempts = state.app_lock_attempts.clone();
        if !blocking(move || app_lock::verify(&*store, password, &attempts)).await? {
            return Ok(false);
        }
        let store = state.store.clone();
        blocking(move || app_lock::disable(&*store)).await?;
    }
    state
        .app_lock_check_generation
        .fetch_add(1, Ordering::AcqRel);
    state.app_lock_enabled.store(enabled, Ordering::Release);
    (state.notifier)();
    Ok(true)
}

pub(crate) async fn unlock_with(
    state: &AppState,
    session: &Arc<Session>,
    profile: peppy_client_core::KeyProfile,
    header: peppy_client_core::VaultCheckHeader,
    passphrase: zeroize::Zeroizing<String>,
    fingerprint: String,
) -> BridgeResult<()> {
    let epoch = profile.key_epoch;
    let verified = VaultSummary {
        epoch,
        fingerprint: fingerprint.clone(),
    };
    let (s, store) = (session.clone(), state.store.clone());
    blocking(move || {
        match s.client.unlock(&profile, &header, &passphrase) {
            Err(
                peppy_client_core::Error::InvalidProfile | peppy_client_core::Error::StaleKeyEpoch,
            ) => {
                s.set_mismatch_for_vault(&verified);
                return Err(core_error(peppy_client_core::Error::InvalidProfile));
            }
            other => other.map_err(core_error)?,
        }
        s.request_replay();
        s.clear_mismatch_after_verified_unlock(&verified);
        // The server reports this epoch as current; local work must be sealed under it.
        s.activate_epoch_if_newer(epoch)?;
        s.notify_live_context_changed();
        let cache = s
            .client
            .export_native_key_cache(epoch)
            .map_err(core_error)?;
        store.set(
            &s.binding.key_cache_account(epoch),
            cache.native_storage_bytes(),
        )
    })
    .await?;
    let binding = session.binding.clone();
    state.update_config(|config| config.add_cached_epoch(&binding, epoch))?;
    session.publish_vault_summary(VaultSummary { epoch, fingerprint });
    // The renderer refreshes only on state events; the claim path notifies before this unlock.
    session.notify();
    session.request_work();
    session.request_replay();
    session.reconnect_wake.notify_one();
    Ok(())
}
