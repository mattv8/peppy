//! Contact sync, edit, name-pin and restore IPC commands.

use crate::*;
use tauri::State;

#[tauri::command]
pub(crate) async fn request_contact_sync(
    state: State<'_, AppState>,
    book_id: String,
) -> BridgeResult<serde_json::Value> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    blocking(move || contacts::request_sync(&session, &book_id)).await
}

#[tauri::command]
pub(crate) async fn get_contact_sync_request(
    state: State<'_, AppState>,
    book_id: String,
) -> BridgeResult<serde_json::Value> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    blocking(move || contacts::sync_request_status(&session, &book_id)).await
}

/// This device's contact edit requests and the owner results recorded in the local ledger.
#[tauri::command]
pub(crate) async fn list_contact_edits(
    state: State<'_, AppState>,
    book_id: Option<String>,
) -> BridgeResult<Vec<serde_json::Value>> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    blocking(move || contacts::list_edits(&session, book_id.as_deref())).await
}

/// Native image picker for the contact photo cropper; the webview receives only a bounded,
/// re-encoded data URL, never a path or the original file bytes.
#[tauri::command]
pub(crate) async fn pick_contact_photo(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> BridgeResult<Option<serde_json::Value>> {
    let operation = admit_update_operation(&state)?;
    state.require_session_admitted(&operation).await?;
    let Some(path) = dialogs::pick_file(&app, "Choose a contact photo").await? else {
        return Ok(None);
    };
    blocking(move || contacts::photo_source(&path))
        .await
        .map(Some)
}

#[tauri::command]
pub(crate) async fn forget_contact_book(
    state: State<'_, AppState>,
    book_id: String,
) -> BridgeResult<()> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    blocking(move || contacts::forget_book(&session, &book_id)).await
}

#[tauri::command]
pub(crate) async fn delete_contact_book(
    state: State<'_, AppState>,
    book_id: String,
) -> BridgeResult<serde_json::Value> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    blocking(move || contacts::delete_book(&session, &book_id)).await
}

#[tauri::command]
pub(crate) async fn set_contact_book_lookup(
    state: State<'_, AppState>,
    book_id: String,
    enabled: bool,
) -> BridgeResult<()> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    blocking(move || contacts::set_book_lookup(&session, &book_id, enabled)).await
}

#[tauri::command]
pub(crate) async fn list_contact_name_candidates(
    state: State<'_, AppState>,
    address: String,
    source_device_id: Option<String>,
) -> BridgeResult<serde_json::Value> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    blocking(move || contacts::name_candidates(&session, &address, source_device_id.as_deref()))
        .await
}

#[tauri::command]
pub(crate) async fn set_contact_name_pin(
    state: State<'_, AppState>,
    address: String,
    source_device_id: Option<String>,
    book_id: String,
    contact_id: String,
) -> BridgeResult<()> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    blocking(move || {
        contacts::set_name_pin(
            &session,
            &address,
            source_device_id.as_deref(),
            &book_id,
            &contact_id,
        )
    })
    .await
}

#[tauri::command]
pub(crate) async fn clear_contact_name_pin(
    state: State<'_, AppState>,
    address: String,
    source_device_id: Option<String>,
) -> BridgeResult<()> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    blocking(move || contacts::clear_name_pin(&session, &address, source_device_id.as_deref()))
        .await
}

#[tauri::command]
pub(crate) async fn submit_contact_edit(
    state: State<'_, AppState>,
    input: serde_json::Value,
) -> BridgeResult<serde_json::Value> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    if contact_photo_requires_negotiation(&input)? {
        attachment_retention::ensure_negotiated(&session)?;
    }
    blocking(move || contacts::submit(&session, &input)).await
}

pub(crate) fn contact_photo_requires_negotiation(input: &serde_json::Value) -> BridgeResult<bool> {
    Ok(matches!(
        peppy_desktop_api::contacts::photo_input(input)?,
        peppy_desktop_api::contacts::PhotoInput::Set(_)
    ))
}

#[tauri::command]
pub(crate) async fn list_restorable_contacts(
    state: State<'_, AppState>,
    book_id: String,
) -> BridgeResult<Vec<serde_json::Value>> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    blocking(move || contacts::restorable(&session, &book_id)).await
}

#[tauri::command]
pub(crate) async fn restore_contact(
    state: State<'_, AppState>,
    book_id: String,
    contact_id: String,
) -> BridgeResult<serde_json::Value> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    attachment_retention::ensure_negotiated(&session)?;
    blocking(move || contacts::restore(&session, &book_id, &contact_id)).await
}
