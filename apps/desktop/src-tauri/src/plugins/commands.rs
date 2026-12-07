//! Plugin bridge commands. Each one is main-window only, refused while the app is locked, and
//! unavailable in App Store builds. The work runs in `lifecycle::Host`, off the async workers.
use super::data_source::{PluginDataSource, SessionDataSource};
use super::lifecycle::Activation;
use super::phone::PluginPhoneRules;
use crate::distribution::Distribution;
use crate::error::{BridgeError, BridgeResult};
use crate::session::Session;
use crate::sync::blocking;
use crate::{admit_update_operation, AppState};
use peppy_plugin_api::{
    InstallPreview, PluginActionRequest, PluginActionResult, PluginRenderResult, PluginSummary,
    PluginSurfaceRequest, RenderContext, SurfaceKind, SurfaceRef, Theme, UiEvent,
};
use serde::Deserialize;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tauri::{AppHandle, State, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

/// Longest locale the renderer may send (`navigator.language`, contracts-plugins.md §9).
const MAX_LOCALE_CHARS: usize = 35;

/// Refuses a malformed locale with the same code as any other malformed request.
pub(crate) fn validate_locale(raw: &str) -> BridgeResult<String> {
    let valid = (1..=MAX_LOCALE_CHARS).contains(&raw.len())
        && raw
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
    if valid {
        Ok(raw.to_owned())
    } else {
        Err(BridgeError::new(
            "invalid-request",
            "The plugin request is invalid.",
        ))
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PickSource {
    Folder,
    Zip,
}

/// Refuses while the app is locked or in an App Store build, then admits the operation.
pub(crate) fn admit(state: &AppState) -> BridgeResult<crate::update_safety::OperationGuard> {
    check_admission(
        state.app_locked.load(Ordering::Acquire),
        Distribution::detect(),
    )?;
    admit_update_operation(state)
}

pub(crate) fn check_admission(locked: bool, distribution: Distribution) -> BridgeResult<()> {
    if locked {
        return Err(BridgeError::new("app-locked", "Peppy is locked."));
    }
    if distribution == Distribution::AppStore {
        return Err(BridgeError::new(
            "unsupported",
            "Plugins are not available in this build.",
        ));
    }
    Ok(())
}

fn activation(state: &AppState, session: Arc<Session>) -> Activation {
    Activation {
        plugins_root: state.root.join("plugins"),
        secrets: Arc::clone(&state.store),
        session,
    }
}

/// The call's context. The locale and theme are the renderer's, validated by the caller.
fn context(
    surface: SurfaceRef,
    conversation_id: Option<String>,
    message_id: Option<String>,
    locale: String,
    theme: Theme,
) -> RenderContext {
    RenderContext {
        surface,
        conversation_id,
        message_id,
        message: None,
        locale,
        theme,
    }
}

/// The native folder or ZIP picker. `None` when the person cancels.
async fn pick(app: &AppHandle, source: PickSource) -> BridgeResult<Option<PathBuf>> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let builder = app.dialog().file().set_title("Choose a plugin");
    match source {
        PickSource::Folder => builder.pick_folder(move |picked| {
            let _ = sender.send(picked);
        }),
        PickSource::Zip => {
            builder
                .add_filter("Plugin package", &["zip"])
                .pick_file(move |picked| {
                    let _ = sender.send(picked);
                })
        }
    }
    let picked = receiver
        .await
        .map_err(|_| BridgeError::new("native-dialog", "The picker could not be shown."))?;
    picked
        .map(|path| {
            path.into_path().map_err(|_| {
                BridgeError::new(
                    "plugin-invalid-package",
                    "The selected item is not a local folder or file.",
                )
            })
        })
        .transpose()
}

#[tauri::command]
pub async fn plugins_list(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> BridgeResult<Vec<PluginSummary>> {
    crate::require_main(window.label())?;
    let operation = admit(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    let host = Arc::clone(&state.plugins);
    let activation = activation(&state, session);
    blocking(move || host.list(&activation)).await
}

/// Which phones hold rule sets this desktop wrote, per plugin. Reading it also retries any phone
/// withdrawal that is still due, so a call can publish withdrawals.
#[tauri::command]
pub async fn plugin_phone_rules(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> BridgeResult<Vec<PluginPhoneRules>> {
    crate::require_main(window.label())?;
    let operation = admit(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    let host = Arc::clone(&state.plugins);
    let activation = activation(&state, session);
    blocking(move || host.phone_rules(&activation)).await
}

#[tauri::command]
pub async fn plugins_developer_folders_status(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> BridgeResult<bool> {
    crate::require_main(window.label())?;
    let operation = admit(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    let host = Arc::clone(&state.plugins);
    let activation = activation(&state, session);
    blocking(move || host.developer_folders_status(&activation)).await
}

#[tauri::command]
pub async fn plugins_set_developer_folders(
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, AppState>,
    enabled: bool,
) -> BridgeResult<bool> {
    crate::require_main(window.label())?;
    let operation = admit(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    let host = Arc::clone(&state.plugins);
    let activation = activation(&state, session);
    if !enabled {
        return blocking(move || host.disable_developer_folders(&activation)).await;
    }
    let ticket = {
        let (host, activation) = (Arc::clone(&host), activation.clone());
        blocking(move || host.developer_setting_ticket(&activation)).await?
    };
    let accepted = crate::dialogs::confirm(
        &app,
        "Run unsigned plugin folders?",
        "Anyone who can put files in a folder you choose can change what the plugin does. Turn this on only for plugins you're building.",
        "Turn on",
    ).await?;
    if !accepted {
        return blocking(move || host.developer_folders_status(&activation)).await;
    }
    blocking(move || host.finish_developer_enable(ticket, true)).await
}

#[tauri::command]
pub async fn plugin_pick_package(
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, AppState>,
    source: PickSource,
) -> BridgeResult<Option<InstallPreview>> {
    crate::require_main(window.label())?;
    let operation = admit(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    let host = Arc::clone(&state.plugins);
    let activation = activation(&state, session);
    // The generation is taken before the dialog opens, so a session that ends while it is up
    // refuses the preview.
    match source {
        PickSource::Zip => {
            let ticket = {
                let (host, activation) = (Arc::clone(&host), activation.clone());
                blocking(move || host.picker_ticket(&activation)).await?
            };
            let Some(path) = pick(&app, source).await? else {
                return Ok(None);
            };
            blocking(move || host.preview(&activation, ticket, &path, true).map(Some)).await
        }
        PickSource::Folder => {
            let ticket = {
                let (host, activation) = (Arc::clone(&host), activation.clone());
                blocking(move || host.developer_picker_ticket(&activation)).await?
            };
            let Some(path) = pick(&app, source).await? else {
                return Ok(None);
            };
            blocking(move || {
                host.preview_developer_folder(&activation, ticket, &path)
                    .map(Some)
            })
            .await
        }
    }
}

#[tauri::command]
pub async fn plugin_install(
    window: WebviewWindow,
    app: AppHandle,
    state: State<'_, AppState>,
    preview_id: String,
) -> BridgeResult<PluginSummary> {
    crate::require_main(window.label())?;
    let operation = admit(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    let host = Arc::clone(&state.plugins);
    let activation = activation(&state, session);
    let ticket = {
        let host = Arc::clone(&host);
        blocking(move || host.prepare_install(&activation, &preview_id)).await?
    };
    let approval = ticket.confirm(&app).await?;
    blocking(move || host.commit_install(approval)).await
}

/// Resolves a GitHub link and previews its newest release. `None` when the person cancels it.
#[tauri::command]
pub async fn plugin_resolve_link(
    window: WebviewWindow,
    state: State<'_, AppState>,
    url: String,
    request_id: String,
) -> BridgeResult<Option<InstallPreview>> {
    crate::require_main(window.label())?;
    let operation = admit(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    let host = Arc::clone(&state.plugins);
    let activation = activation(&state, session);
    host.resolve_link(&activation, &url, &request_id).await
}

/// Downloads a link plugin's offered (or newest) release as an update. `None` when cancelled.
#[tauri::command]
pub async fn plugin_fetch_update(
    window: WebviewWindow,
    state: State<'_, AppState>,
    id: String,
    request_id: String,
) -> BridgeResult<Option<InstallPreview>> {
    crate::require_main(window.label())?;
    let operation = admit(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    let host = Arc::clone(&state.plugins);
    let activation = activation(&state, session);
    host.fetch_update(&activation, &id, &request_id).await
}

/// Cancels a link request. Unknown and finished requests are ignored.
#[tauri::command]
pub async fn plugin_cancel_download(
    window: WebviewWindow,
    state: State<'_, AppState>,
    request_id: String,
) -> BridgeResult<()> {
    crate::require_main(window.label())?;
    let operation = admit(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    let host = Arc::clone(&state.plugins);
    let activation = activation(&state, session);
    blocking(move || host.cancel_download(&activation, &request_id)).await
}

/// **Check now** for a link plugin. Errors are returned to the caller.
#[tauri::command]
pub async fn plugin_check_updates(
    window: WebviewWindow,
    state: State<'_, AppState>,
    id: String,
) -> BridgeResult<PluginSummary> {
    crate::require_main(window.label())?;
    let operation = admit(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    let host = Arc::clone(&state.plugins);
    let activation = activation(&state, session);
    host.check_updates(&activation, &id).await
}

/// Turns a link plugin's update checks on or off.
#[tauri::command]
pub async fn plugin_set_update_checks(
    window: WebviewWindow,
    state: State<'_, AppState>,
    id: String,
    enabled: bool,
) -> BridgeResult<PluginSummary> {
    crate::require_main(window.label())?;
    let operation = admit(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    let host = Arc::clone(&state.plugins);
    let activation = activation(&state, session);
    blocking(move || host.set_update_checks(&activation, &id, enabled)).await
}

#[tauri::command]
pub async fn plugin_set_enabled(
    window: WebviewWindow,
    state: State<'_, AppState>,
    id: String,
    enabled: bool,
) -> BridgeResult<PluginSummary> {
    crate::require_main(window.label())?;
    let operation = admit(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    let host = Arc::clone(&state.plugins);
    let activation = activation(&state, session);
    blocking(move || host.set_enabled(&activation, &id, enabled)).await
}

#[tauri::command]
pub async fn plugin_reload(
    window: WebviewWindow,
    state: State<'_, AppState>,
    id: String,
) -> BridgeResult<PluginSummary> {
    crate::require_main(window.label())?;
    let operation = admit(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    let host = Arc::clone(&state.plugins);
    let activation = activation(&state, session);
    blocking(move || host.reload(&activation, &id)).await
}

#[tauri::command]
pub async fn plugin_remove(
    window: WebviewWindow,
    state: State<'_, AppState>,
    id: String,
) -> BridgeResult<()> {
    crate::require_main(window.label())?;
    let operation = admit(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    let host = Arc::clone(&state.plugins);
    let activation = activation(&state, session);
    blocking(move || host.remove(&activation, &id)).await
}

#[tauri::command]
pub async fn plugin_render(
    window: WebviewWindow,
    state: State<'_, AppState>,
    request: PluginSurfaceRequest,
) -> BridgeResult<PluginRenderResult> {
    crate::require_main(window.label())?;
    let operation = admit(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    let host = Arc::clone(&state.plugins);
    let activation = activation(&state, session);
    let locale = validate_locale(&request.locale)?;
    let plugin_id = request.plugin_id.clone();
    let render = context(
        request.surface,
        request.conversation_id,
        request.message_id,
        locale,
        request.theme,
    );
    blocking(move || host.render(&activation, &plugin_id, render)).await
}

#[tauri::command]
pub async fn plugin_action(
    window: WebviewWindow,
    state: State<'_, AppState>,
    request: PluginActionRequest,
) -> BridgeResult<PluginActionResult> {
    crate::require_main(window.label())?;
    let operation = admit(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    let host = Arc::clone(&state.plugins);
    let activation = activation(&state, session);
    let locale = validate_locale(&request.locale)?;
    let plugin_id = request.plugin_id.clone();
    let event: Option<UiEvent> = request.event;
    let action = context(
        request.surface,
        request.conversation_id,
        request.message_id,
        locale,
        request.theme,
    );
    blocking(move || {
        // The host reads the clicked message itself, scoped to its conversation. The plugin gets no
        // read permission for it; a missing or foreign message is refused in the host.
        let message = match (
            action.surface.kind == SurfaceKind::MessageAction,
            &action.conversation_id,
            &action.message_id,
        ) {
            (true, Some(conversation), Some(message)) => {
                SessionDataSource::new(Arc::clone(&activation.session))
                    .message(conversation, message)
                    .ok()
            }
            _ => None,
        };
        host.action(&activation, &plugin_id, action, message, event)
    })
    .await
}

#[cfg(test)]
mod request_context_tests {
    use super::*;

    fn surface() -> SurfaceRef {
        SurfaceRef {
            kind: SurfaceKind::View,
            id: "inbox".to_owned(),
        }
    }

    #[test]
    fn locale_accepts_a_short_language_tag() {
        assert_eq!(validate_locale("en-US").unwrap(), "en-US");
        assert_eq!(validate_locale("zh-Hant-TW").unwrap(), "zh-Hant-TW");
        assert!(validate_locale(&"a".repeat(35)).is_ok());
    }

    #[test]
    fn locale_refuses_empty_oversized_and_foreign_characters() {
        for bad in ["", "en_US", "en US", "é", "en/US", "en;x"] {
            assert_eq!(
                validate_locale(bad).unwrap_err().code,
                "invalid-request",
                "{bad:?} must be refused"
            );
        }
        assert_eq!(
            validate_locale(&"a".repeat(36)).unwrap_err().code,
            "invalid-request"
        );
    }

    #[test]
    fn render_context_carries_the_request_locale_and_theme() {
        let render = context(surface(), None, None, "fr".to_owned(), Theme::Dark);
        assert_eq!(render.locale, "fr");
        assert_eq!(render.theme, Theme::Dark);
    }
}
