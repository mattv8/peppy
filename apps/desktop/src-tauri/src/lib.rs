//! Peppy desktop native host. The webview only receives sanitized view models (`dto`) and
//! state-change hints; credentials, keys, passphrases, tokens and file paths stay in Rust.
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::PathBuf,
    str::FromStr,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Instant,
};
#[cfg(not(target_os = "windows"))]
use tauri::LogicalPosition;
#[cfg(target_os = "windows")]
use tauri::PhysicalPosition;
use tauri::{Emitter, Listener, Manager, RunEvent, State, WindowEvent};
#[cfg(not(target_os = "linux"))]
use tauri_plugin_autostart::ManagerExt as AutostartExt;
use tauri_plugin_opener::OpenerExt;
use unicode_general_category::{get_general_category, GeneralCategory};

mod account_access;
mod app_lock;
mod attachment_retention;
mod clipboard_image;
mod commands;
mod composer_scope;
mod contacts;
mod credentials;
mod devices;
mod diagnostics;
mod dialogs;
mod distribution;
mod dto;
mod emoji_picker;
mod enrollment;
mod error;
mod fsutil;
mod gateways;
mod head_palette;
mod heads;
mod heads_runtime;

#[cfg(test)]
mod activation_session_tests;
#[cfg(test)]
mod command_registry_tests;
mod connectors;
#[cfg(test)]
mod draft_command_tests;
mod hosted;
mod launch_progress;
mod lifecycle;
#[allow(dead_code)]
pub(crate) mod live_typing;
mod login_item;
mod material_state;
mod mcp;
mod media;
mod net;
mod notification_activation;
mod notification_icon;
mod notification_permission;
mod notification_persistence;
mod notifications;
mod one_time_code;
mod origin;
mod plugins;
mod purchases;
#[cfg(test)]
mod rcs_snapshot_tests;
mod recents;
#[cfg(test)]
mod recents_command_tests;
#[cfg(test)]
mod revision_fixture_tests;
#[cfg(test)]
mod scoped_snapshot_tests;
mod search_history;
mod secure_store;
#[cfg(test)]
mod security_tests;
mod sensitive_clipboard;
mod session;
mod snap_layout;
mod startup;
mod storekit;
mod sync;
#[cfg(test)]
mod tests;
mod tls;
mod tray;
mod tray_badge;
mod tray_label;
mod tray_mark_all_read;
#[cfg(all(feature = "self-update", any(target_os = "linux", test)))]
mod update_linux;
mod update_safety;
mod updates;
mod window_chrome;
mod window_geometry;
mod window_level;
mod window_placement;
mod windows;

use credentials::{
    apply_epoch_anchor, check_origin_binding, ensure_database_key, load_config,
    parse_anchored_import, save_config, store_import, HostConfig,
};
use dto::{
    DraftView, Head, HistoryPage, PublicCopyView, SendCancellationView, SendResultView, Snapshot,
};
use error::{core_error, BridgeError, BridgeResult};
use notifications::{NotificationPreferences, NotificationSettings, NotificationView};
use peppy_client_core::{
    AttachmentId, AttachmentInfo, ConversationFolder, ConversationId, DraftId, LocalSearchRequest,
    MessageId, NativePlaintextFile, NotificationDismissResult, NotificationTarget,
    OneTimeCodeTarget, SearchIndexState,
};
use peppy_desktop_api::compose::{self, DiscardDraftInput};
#[cfg(target_os = "macos")]
use secure_store::BundledStore;
use secure_store::{KeyringStore, SecretStore};
use session::{DeferredHydration, DraftInput, Notifier, Session, VaultSummary};
use sync::{blocking, fetch_vault, vault_header};

pub(crate) use commands::*;

#[cfg(target_os = "linux")]
static IMAGE_CLIPBOARD: std::sync::OnceLock<Mutex<Option<arboard::Clipboard>>> =
    std::sync::OnceLock::new();

pub const STATE_EVENT: &str = "peppy://state";
pub const DRAFT_EVENT: &str = "peppy://draft";
static TRAY_ACTIVE: AtomicBool = AtomicBool::new(false);
const MAX_OPEN_MEDIA_CAPABILITIES: usize = 8;
const MAX_OPEN_MEDIA_BYTES: u64 = 128 * 1024 * 1024;
const MAX_INLINE_MEDIA_BYTES: u64 = 32 * 1024 * 1024;
const MAX_MEDIA_RANGE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_CONCURRENT_MEDIA_READS: usize = 2;
const MAX_MEDIA_SYNC_ATTACHMENTS: usize = 32;

struct MediaReadBudget {
    available: Mutex<usize>,
}

impl MediaReadBudget {
    fn new(maximum: usize) -> Self {
        Self {
            available: Mutex::new(maximum),
        }
    }

    fn try_acquire(self: &Arc<Self>) -> Option<MediaReadPermit> {
        let mut available = self
            .available
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *available == 0 {
            return None;
        }
        *available -= 1;
        Some(MediaReadPermit {
            budget: self.clone(),
        })
    }
}

struct MediaReadPermit {
    budget: Arc<MediaReadBudget>,
}

impl Drop for MediaReadPermit {
    fn drop(&mut self) {
        if let Ok(mut available) = self.budget.available.lock() {
            *available += 1;
        }
    }
}

struct MediaCapability {
    session: Arc<Session>,
    attachment_id: AttachmentId,
    window_label: String,
    media_type: String,
    plaintext_bytes: u64,
    plaintext: NativePlaintextFile,
    opened_at: Instant,
}

struct MediaViewer {
    window: Option<tauri::WebviewWindow>,
    parent_label: String,
    conversation: ConversationId,
    session: Arc<Session>,
}

type ReleasedMediaCapabilities = Vec<(Arc<Session>, AttachmentId)>;
type StoredMediaCapability = (OpenMediaView, ReleasedMediaCapabilities);

const STAGED_COMPOSER_SNAPSHOT_TTL: std::time::Duration = std::time::Duration::from_secs(10);
const STAGED_COMPOSER_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
const MAX_STAGED_COMPOSER_SNAPSHOTS: usize = 16;
const DEFERRED_PANEL_STATE_EVENT_TIMEOUT: std::time::Duration =
    std::time::Duration::from_millis(250);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ConfigFileStamp {
    pub(crate) created: Option<std::time::SystemTime>,
    pub(crate) modified: Option<std::time::SystemTime>,
    pub(crate) len: u64,
    #[cfg(unix)]
    pub(crate) inode: u64,
}

pub(crate) fn config_file_stamp(path: &std::path::Path) -> Result<Option<ConfigFileStamp>, ()> {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => Ok(Some(ConfigFileStamp {
            created: meta.created().ok(),
            modified: meta.modified().ok(),
            len: meta.len(),
            #[cfg(unix)]
            inode: {
                use std::os::unix::fs::MetadataExt;
                meta.ino()
            },
        })),
        Ok(_) => Err(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(()),
    }
}

struct CachedConfig {
    path: PathBuf,
    stamp: Option<ConfigFileStamp>,
    config: HostConfig,
}

struct StagedComposerSnapshot {
    ticket: u64,
    session: Arc<Session>,
    conversation: ConversationId,
    session_invalidation: u64,
    staged_at: Instant,
    payload: (Snapshot, DeferredHydration),
}

#[derive(Default)]
struct StagedComposerStore {
    next_ticket: u64,
    pending: HashMap<String, (u64, tokio::sync::watch::Sender<bool>)>,
    entries: HashMap<String, StagedComposerSnapshot>,
    next_panel_registration: u64,
    panel_consumed: HashMap<String, (u64, tokio::sync::oneshot::Sender<()>)>,
}

impl StagedComposerStore {
    fn register_panel(&mut self, label: &str) -> DeferredPanelWaiter {
        self.next_panel_registration = self.next_panel_registration.wrapping_add(1).max(1);
        let id = self.next_panel_registration;
        let (sender, receiver) = tokio::sync::oneshot::channel();
        self.panel_consumed.insert(label.to_owned(), (id, sender));
        DeferredPanelWaiter {
            id,
            receiver,
            deadline: tokio::time::Instant::now() + DEFERRED_PANEL_STATE_EVENT_TIMEOUT,
        }
    }

    fn remove_panel_registration(&mut self, label: &str, id: u64) {
        if self
            .panel_consumed
            .get(label)
            .is_some_and(|entry| entry.0 == id)
        {
            self.panel_consumed.remove(label);
        }
    }

    fn evict_expired(&mut self, now: Instant) {
        self.entries.retain(|_, entry| {
            now.saturating_duration_since(entry.staged_at) <= STAGED_COMPOSER_SNAPSHOT_TTL
        });
    }

    fn reserve_ticket(&mut self, label: &str, now: Instant) -> Option<u64> {
        self.evict_expired(now);
        if self.pending.contains_key(label) || self.entries.contains_key(label) {
            return None;
        }
        self.next_ticket = self.next_ticket.wrapping_add(1).max(1);
        let ticket = self.next_ticket;
        if self.pending.len() >= MAX_STAGED_COMPOSER_SNAPSHOTS {
            return None;
        }
        let (sender, _) = tokio::sync::watch::channel(false);
        self.pending.insert(label.to_owned(), (ticket, sender));
        Some(ticket)
    }

    fn finish_stage(&mut self, label: &str, ticket: u64, entry: StagedComposerSnapshot) -> bool {
        if self.pending.get(label).map(|entry| entry.0) != Some(ticket) {
            return false;
        }
        self.evict_expired(entry.staged_at);
        if !self.entries.contains_key(label) && self.entries.len() >= MAX_STAGED_COMPOSER_SNAPSHOTS
        {
            if let Some(oldest_label) = self
                .entries
                .iter()
                .min_by_key(|(_, item)| item.staged_at)
                .map(|(key, _)| key.clone())
            {
                self.entries.remove(&oldest_label);
            }
        }
        self.entries.insert(label.to_owned(), entry);
        true
    }

    fn take_valid(
        &mut self,
        label: &str,
        session: &Arc<Session>,
        effective_conversation: ConversationId,
        now: Instant,
    ) -> Option<(Snapshot, DeferredHydration)> {
        let entry = self.entries.remove(label)?;
        if now.saturating_duration_since(entry.staged_at) > STAGED_COMPOSER_SNAPSHOT_TTL {
            return None;
        }
        if !Arc::ptr_eq(&entry.session, session) || session.cancel.is_cancelled() {
            return None;
        }
        if entry.conversation != effective_conversation {
            return None;
        }
        if entry.session_invalidation != session.staged_invalidation_generation() {
            return None;
        }
        Some(entry.payload)
    }

    fn purge_all(&mut self) {
        self.pending.clear();
        self.entries.clear();
    }

    fn purge_label(&mut self, label: &str) {
        self.pending.remove(label);
        self.entries.remove(label);
        self.panel_consumed.remove(label);
    }
}

pub(crate) struct DeferredPanelWaiter {
    id: u64,
    receiver: tokio::sync::oneshot::Receiver<()>,
    deadline: tokio::time::Instant,
}

struct StagedComposerGuard {
    store: Arc<Mutex<StagedComposerStore>>,
    label: String,
    ticket: u64,
}

impl Drop for StagedComposerGuard {
    fn drop(&mut self) {
        if let Ok(mut store) = self.store.lock() {
            if store.pending.get(&self.label).map(|entry| entry.0) == Some(self.ticket) {
                store.pending.remove(&self.label);
            }
        }
    }
}

fn reserve_staged_composer(state: &AppState, label: &str) -> Option<StagedComposerGuard> {
    let ticket = state
        .staged_composers
        .lock()
        .ok()?
        .reserve_ticket(label, Instant::now())?;
    Some(StagedComposerGuard {
        store: state.staged_composers.clone(),
        label: label.to_owned(),
        ticket,
    })
}

fn build_with_staged_reservation<T>(
    state: &AppState,
    label: &str,
    reserve: bool,
    build: impl FnOnce() -> BridgeResult<T>,
) -> BridgeResult<(T, Option<StagedComposerGuard>)> {
    let stage = reserve
        .then(|| reserve_staged_composer(state, label))
        .flatten();
    let window = build()?;
    Ok((window, stage))
}

pub struct AppState {
    root: PathBuf,
    config_path: PathBuf,
    store: Arc<dyn SecretStore>,
    config_lock: Mutex<()>,
    cached_config: Mutex<Option<CachedConfig>>,
    #[cfg(test)]
    config_cache_hits: AtomicU64,
    staged_composers: Arc<Mutex<StagedComposerStore>>,
    session: tokio::sync::Mutex<Option<Arc<Session>>>,
    /// Serializes session retirement and opening without holding `session` across a worker drain.
    session_open_lock: tokio::sync::Mutex<()>,
    pub(crate) composer_scopes: Mutex<HashMap<String, composer_scope::MovedScope>>,
    enrollment: Mutex<enrollment::Controller>,
    /// Serializes credential import and post-dialog credential export against configuration changes.
    import_lock: tokio::sync::Mutex<()>,
    notifier: Notifier,
    #[cfg(windows)]
    taskbar_authority_changed: std::sync::OnceLock<Notifier>,
    pub(crate) mark_all_read_in_flight: tray_mark_all_read::InFlight,
    pub(crate) launch_progress: Arc<launch_progress::LaunchTracker>,
    notifications: Arc<NotificationSettings>,
    notification_activation: notification_activation::ActivationState,
    lifecycle: std::sync::Mutex<lifecycle::Coordinator>,
    lifecycle_gate: std::sync::Mutex<lifecycle::TopologyGate>,
    head_generation: std::sync::Mutex<heads::GenerationFence>,
    recents: recents::RecentStore,
    allow_exit: AtomicBool,
    quit_requested: AtomicBool,
    app_locked: AtomicBool,
    app_lock_storage_available: AtomicBool,
    app_lock_checking: AtomicBool,
    app_lock_check_running: AtomicBool,
    app_lock_enabled: AtomicBool,
    app_lock_check_generation: AtomicU64,
    app_lock_attempts: Arc<app_lock::Attempts>,
    media_capabilities: Mutex<HashMap<String, MediaCapability>>,
    media_viewers: Mutex<HashMap<String, MediaViewer>>,
    next_media_viewer: AtomicU64,
    /// How long a retiring session's workers may take to release the shared store.
    session_drain_timeout: std::time::Duration,
    media_read_budget: Arc<MediaReadBudget>,
    update_safety: update_safety::SafetyGate,
    updates: updates::UpdateManager,
    plugins: Arc<plugins::lifecycle::Host>,
}

/// Commands a composer window may call (mirrors `capabilities/composer.json`).
pub const COMPOSER_COMMANDS: &[&str] = &[
    "load_state",
    "launch_progress",
    "account_access",
    "load_history",
    "open_external_url",
    "save_draft",
    "end_compose_intent",
    "send_draft",
    "send_again",
    "cancel_send",
    "react_to_message",
    "dismiss_reaction_request",
    "open_emoji_picker",
    "send_typing",
    "set_typing_sharing",
    "mark_seen",
    "copy_one_time_code",
    "pick_attachments",
    "prepare_pasted_attachment",
    "retry_attachment",
    "retry_rcs_media_download",
    "save_attachment",
    "request_attachment_download",
    "media_sync_request",
    "media_page",
    "media_page_around",
    "media_page_newer",
    "open_media",
    "load_media",
    "copy_attachment_image",
    "hydrate_media_preview",
    "close_media",
    "open_media_viewer",
    "search_contact_recipients",
    "close_composer",
    "close_head_panel",
    "acknowledge_lifecycle",
    "resolve_draft_conflict",
    "acknowledge_draft_notice",
];

#[cfg(test)]
#[test]
fn send_again_is_acl_granted_to_main_and_composer_windows() {
    const APP_MANIFEST: &str = include_str!("../build.rs");
    const MAIN_CAPABILITY: &str = include_str!("../capabilities/default.json");
    const COMPOSER_CAPABILITY: &str = include_str!("../capabilities/composer.json");

    assert!(APP_MANIFEST.contains("\"send_again\","));
    assert!(MAIN_CAPABILITY.contains("\"allow-send-again\""));
    assert!(COMPOSER_CAPABILITY.contains("\"allow-send-again\""));
    assert!(COMPOSER_COMMANDS.contains(&"send_again"));
}

#[cfg(test)]
#[test]
fn cancellation_command_is_acl_granted_to_main_and_composer_windows() {
    const APP_MANIFEST: &str = include_str!("../build.rs");
    const MAIN_CAPABILITY: &str = include_str!("../capabilities/default.json");
    const COMPOSER_CAPABILITY: &str = include_str!("../capabilities/composer.json");

    for command in [
        "send_typing",
        "set_typing_sharing",
        "cancel_send",
        "react_to_message",
        "dismiss_reaction_request",
        "open_emoji_picker",
    ] {
        assert!(
            APP_MANIFEST.contains(&format!("\"{command}\",")),
            "{command} must be declared in the app manifest"
        );

        let permission = format!("\"allow-{}\"", command.replace('_', "-"));
        assert!(
            MAIN_CAPABILITY.contains(&permission),
            "{command} must be granted to the main window"
        );
        assert!(
            COMPOSER_CAPABILITY.contains(&permission),
            "{command} must be granted to composer windows"
        );
        assert!(
            COMPOSER_COMMANDS.contains(&command),
            "{command} must be listed as a composer command"
        );
    }
}

fn window_error() -> BridgeError {
    BridgeError::new(
        "window-context",
        "This operation is only available in the main window.",
    )
}

pub(crate) fn admit_update_operation(
    state: &AppState,
) -> BridgeResult<update_safety::OperationGuard> {
    state
        .update_safety
        .enter()
        .map_err(|message| BridgeError::new("update-busy", message))
}

/// Runtime defense in depth behind the Tauri ACL: settings, import, unlock, publication,
/// composer creation and head commands are main-window only.
pub fn require_main(label: &str) -> BridgeResult<()> {
    if label == tray::MAIN {
        Ok(())
    } else {
        Err(window_error())
    }
}

/// Main window or a composer window; for commands both windows' capabilities grant.
fn require_main_or_composer(label: &str) -> BridgeResult<()> {
    if label == tray::MAIN || tray::composer_conversation(label).is_some() {
        Ok(())
    } else {
        Err(window_error())
    }
}

fn require_mark_all_read_window(
    label: &str,
    visible: bool,
    minimized: bool,
    focused: bool,
) -> BridgeResult<()> {
    require_main(label)?;
    if !visible || minimized || !focused {
        return Err(BridgeError::new(
            "window-not-visible",
            "Messages can only be marked read from a visible focused window.",
        ));
    }
    Ok(())
}

/// A composer may follow only a move that was returned to this same window in its active session.
fn effective_composer_conversation(
    state: &AppState,
    label: &str,
    session: &Arc<Session>,
    conversation: Option<&str>,
) -> BridgeResult<Option<ConversationId>> {
    let source = tray::composer_conversation(label).ok_or_else(window_error)?;
    let requested = conversation
        .and_then(|id| ConversationId::from_str(id).ok())
        .ok_or_else(window_error)?;
    let scopes = state
        .composer_scopes
        .lock()
        .map_err(|_| BridgeError::host_state())?;
    composer_scope::effective_conversation(source, scopes.get(label), &session.binding, requested)
        .map(Some)
        .ok_or_else(window_error)
}

/// A scoped composer learns where its draft moved only when that destination is already in its own
/// scope. Otherwise it gets the refusal a foreign draft gets, with no destination, draft or revision.
fn scoped_move_refusal(
    state: &AppState,
    label: &str,
    session: &Arc<Session>,
    error: BridgeError,
) -> BridgeError {
    if error.code != "draft-moved" {
        return error;
    }
    let within_scope = error
        .conversation_id
        .as_deref()
        .and_then(|id| ConversationId::from_str(id).ok())
        .is_some_and(|destination| {
            effective_composer_conversation(state, label, session, Some(&destination.to_string()))
                .ok()
                .flatten()
                == Some(destination)
        });
    if within_scope {
        error
    } else {
        BridgeError::new(
            "invalid-draft",
            "The draft does not belong to this conversation.",
        )
    }
}

/// Parses only labels minted by `open_media_viewer`: `media-<uuid>-<counter>`.
fn media_viewer_conversation(label: &str) -> Option<ConversationId> {
    let value = label.strip_prefix("media-")?;
    let (conversation, counter) = value.rsplit_once('-')?;
    if counter.is_empty() || !counter.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    counter.parse::<u64>().ok()?;
    ConversationId::from_str(conversation).ok()
}

fn require_media_viewer_parent(label: &str) -> BridgeResult<ConversationId> {
    tray::composer_conversation(label).ok_or_else(window_error)
}

#[cfg(test)]
mod media_viewer_tests;

fn media_viewer_scope(
    state: &AppState,
    label: &str,
    session: &Arc<Session>,
    conversation: ConversationId,
) -> BridgeResult<()> {
    if media_viewer_conversation(label) != Some(conversation) {
        return Err(window_error());
    }
    let viewers = state
        .media_viewers
        .lock()
        .map_err(|_| BridgeError::host_state())?;
    let viewer = viewers.get(label).ok_or_else(window_error)?;
    if viewer.conversation != conversation || !Arc::ptr_eq(&viewer.session, session) {
        return Err(window_error());
    }
    let parent = viewer.parent_label.clone();
    drop(viewers);
    (tray::composer_conversation(&parent).is_some()
        && effective_composer_conversation(
            state,
            &parent,
            session,
            Some(&conversation.to_string()),
        )? == Some(conversation))
    .then_some(())
    .ok_or_else(window_error)
}

fn window_conversation_scope(
    state: &AppState,
    label: &str,
    session: &Arc<Session>,
    conversation: ConversationId,
) -> BridgeResult<()> {
    if tray::composer_conversation(label).is_some() {
        return (effective_composer_conversation(
            state,
            label,
            session,
            Some(&conversation.to_string()),
        )? == Some(conversation))
        .then_some(())
        .ok_or_else(window_error);
    }
    media_viewer_scope(state, label, session, conversation)
}

fn scoped_window_conversation(
    state: &AppState,
    label: &str,
    session: &Arc<Session>,
) -> BridgeResult<ConversationId> {
    if let Some(source) = tray::composer_conversation(label) {
        let requested = state
            .composer_scopes
            .lock()
            .map_err(|_| BridgeError::host_state())?
            .get(label)
            .filter(|scope| scope.binding == session.binding)
            .map(|scope| scope.conversation)
            .unwrap_or(source);
        return effective_composer_conversation(
            state,
            label,
            session,
            Some(&requested.to_string()),
        )?
        .ok_or_else(window_error);
    }
    media_viewer_conversation(label).ok_or_else(window_error)
}

/// A draft notice may be changed from main, or from the composer bound to its conversation.
pub(crate) async fn require_draft_notice_window_scope(
    state: &AppState,
    label: &str,
    session: &Arc<Session>,
    draft_id: DraftId,
) -> BridgeResult<()> {
    if label == tray::MAIN {
        return Ok(());
    }
    let draft = blocking({
        let session = session.clone();
        move || session.client.compose_draft(draft_id).map_err(core_error)
    })
    .await?
    .ok_or_else(window_error)?;
    effective_composer_conversation(
        state,
        label,
        session,
        Some(&draft.conversation_id.to_string()),
    )?;
    Ok(())
}

pub(crate) fn close_media_viewers(
    app: &tauri::AppHandle,
    parent_label: Option<&str>,
    conversation: Option<ConversationId>,
) {
    let state = app.state::<AppState>();
    let viewers = state
        .media_viewers
        .lock()
        .map(|mut viewers| {
            let labels = viewers
                .iter()
                .filter_map(|(label, viewer)| {
                    (parent_label.is_none_or(|parent| viewer.parent_label == parent)
                        && conversation.is_none_or(|id| viewer.conversation == id))
                    .then_some(label.clone())
                })
                .collect::<Vec<_>>();
            for label in &labels {
                viewers.remove(label);
            }
            labels
        })
        .unwrap_or_default();
    for label in viewers {
        close_media_viewer(app, &label);
    }
}

fn close_media_viewer(app: &tauri::AppHandle, label: &str) {
    let state = app.state::<AppState>();
    if let Ok(mut viewers) = state.media_viewers.lock() {
        viewers.remove(label);
    }
    let released = take_window_media_capabilities(&state, label);
    if !released.is_empty() {
        let handle = app.clone();
        tauri::async_runtime::spawn(async move {
            release_media_capabilities(&handle.state::<AppState>(), released).await;
        });
    }
    if let Some(window) = app.get_webview_window(label) {
        let _ = window.destroy();
    }
}

pub(crate) fn close_media_viewers_for_parent(app: &tauri::AppHandle, parent_label: &str) {
    close_media_viewers(app, Some(parent_label), None);
}

pub(crate) fn sync_media_viewer_topmost(app: &tauri::AppHandle, parent_label: &str, atop: bool) {
    let state = app.state::<AppState>();
    let labels = state
        .media_viewers
        .lock()
        .map(|viewers| {
            viewers
                .iter()
                .filter(|(_, viewer)| viewer.parent_label == parent_label)
                .map(|(label, _)| label.clone())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    for label in labels {
        if let Some(window) = app.get_webview_window(&label) {
            let _ = window_level::set_floating(&window.as_ref().window(), atop);
        }
    }
}

fn media_viewer_position(
    window: &tauri::WebviewWindow,
    cascade: i32,
) -> Option<window_geometry::Placement> {
    let parent = window.outer_position().ok()?;
    let parent_size = window.outer_size().ok()?;
    let monitor = window
        .current_monitor()
        .ok()?
        .or_else(|| window.primary_monitor().ok().flatten())?;
    let work = monitor.work_area();
    window_placement::media_viewer_placement(
        window_geometry::Rect {
            x: parent.x,
            y: parent.y,
            width: parent_size.width,
            height: parent_size.height,
        },
        window_geometry::Rect {
            x: work.position.x,
            y: work.position.y,
            width: work.size.width,
            height: work.size.height,
        },
        monitor.scale_factor(),
        cascade,
    )
}

fn remember_composer_move(
    state: &AppState,
    label: &str,
    session: &Arc<Session>,
    error: &BridgeError,
) {
    if error.code != "draft-moved" || tray::composer_conversation(label).is_none() {
        return;
    }
    let Some(conversation) = error
        .conversation_id
        .as_deref()
        .and_then(|id| ConversationId::from_str(id).ok())
    else {
        return;
    };
    if let Ok(mut scopes) = state.composer_scopes.lock() {
        scopes.insert(
            label.to_owned(),
            composer_scope::MovedScope {
                binding: session.binding.clone(),
                conversation,
            },
        );
    }
    let app = state.media_viewers.lock().ok().and_then(|viewers| {
        viewers.values().find_map(|viewer| {
            (viewer.parent_label == label)
                .then(|| {
                    viewer
                        .window
                        .as_ref()
                        .map(|window| window.app_handle().clone())
                })
                .flatten()
        })
    });
    if let Some(app) = app {
        close_media_viewers_for_parent(&app, label);
    } else if let Ok(mut viewers) = state.media_viewers.lock() {
        viewers.retain(|_, viewer| viewer.parent_label != label);
    }
}

fn remember_composer_target(
    state: &AppState,
    label: &str,
    session: &Arc<Session>,
    conversation: &str,
) {
    if tray::composer_conversation(label).is_none() {
        return;
    }
    let Some(conversation) = ConversationId::from_str(conversation).ok() else {
        return;
    };
    if let Ok(mut scopes) = state.composer_scopes.lock() {
        scopes.insert(
            label.to_owned(),
            composer_scope::MovedScope {
                binding: session.binding.clone(),
                conversation,
            },
        );
    }
}

impl AppState {
    pub fn new(root: PathBuf, store: Arc<dyn SecretStore>, notifier: Notifier) -> Self {
        let notifications = Arc::new(NotificationSettings::load(&root));
        let recents = recents::RecentStore::new(&root);
        let staged_composers = Arc::new(Mutex::new(StagedComposerStore::default()));
        let notifier: Notifier = {
            let staged = staged_composers.clone();
            Arc::new(move || {
                if let Ok(mut store) = staged.lock() {
                    store.purge_all();
                }
                notifier();
            })
        };
        let state = Self {
            config_path: root.join("server.json"),
            root,
            store,
            config_lock: Mutex::new(()),
            cached_config: Mutex::new(None),
            #[cfg(test)]
            config_cache_hits: AtomicU64::new(0),
            staged_composers,
            session: tokio::sync::Mutex::new(None),
            session_open_lock: tokio::sync::Mutex::new(()),
            composer_scopes: Mutex::new(HashMap::new()),
            enrollment: Mutex::new(enrollment::Controller::default()),
            import_lock: tokio::sync::Mutex::new(()),
            notifier,
            #[cfg(windows)]
            taskbar_authority_changed: std::sync::OnceLock::new(),
            mark_all_read_in_flight: tray_mark_all_read::InFlight::default(),
            launch_progress: Arc::new(launch_progress::LaunchTracker::default()),
            notifications,
            notification_activation: notification_activation::ActivationState::default(),
            lifecycle: std::sync::Mutex::new(lifecycle::Coordinator::default()),
            lifecycle_gate: std::sync::Mutex::new(lifecycle::TopologyGate::default()),
            head_generation: std::sync::Mutex::new(heads::GenerationFence::default()),
            recents,
            allow_exit: AtomicBool::new(false),
            quit_requested: AtomicBool::new(false),
            app_locked: AtomicBool::new(true),
            app_lock_storage_available: AtomicBool::new(true),
            app_lock_checking: AtomicBool::new(true),
            app_lock_check_running: AtomicBool::new(false),
            app_lock_enabled: AtomicBool::new(false),
            app_lock_check_generation: AtomicU64::new(0),
            app_lock_attempts: Arc::new(app_lock::Attempts::default()),
            media_capabilities: Mutex::new(HashMap::new()),
            media_viewers: Mutex::new(HashMap::new()),
            next_media_viewer: AtomicU64::new(0),
            session_drain_timeout: std::time::Duration::from_secs(30),
            media_read_budget: Arc::new(MediaReadBudget::new(MAX_CONCURRENT_MEDIA_READS)),
            update_safety: update_safety::SafetyGate::default(),
            updates: updates::UpdateManager::new(env!("CARGO_PKG_VERSION").into()),
            plugins: Arc::new_cyclic(plugins::lifecycle::Host::new),
        };
        if let Err(error) = enrollment::computer::recover_computer_install_rollback(&state) {
            eprintln!(
                "peppy: pending computer enrollment rollback was not completed: {}",
                error.code
            );
        }
        state
    }

    pub(crate) fn app_lock_allows_tray_mutation(&self) -> bool {
        tray_mark_all_read::app_lock_allows(
            self.app_lock_checking.load(Ordering::Acquire),
            self.app_lock_storage_available.load(Ordering::Acquire),
            self.app_locked.load(Ordering::Acquire),
        )
    }

    pub(crate) fn notify_state(&self) {
        (self.notifier)();
    }

    #[cfg(windows)]
    fn notify_taskbar_authority_changed(&self) {
        if let Some(notify) = self.taskbar_authority_changed.get() {
            notify();
        }
    }

    fn load_config_locked(&self) -> BridgeResult<HostConfig> {
        match config_file_stamp(&self.config_path) {
            Ok(stamp) => {
                {
                    let cache = self
                        .cached_config
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner());
                    if let Some(cached) = cache.as_ref() {
                        if cached.path == self.config_path && cached.stamp == stamp {
                            #[cfg(test)]
                            self.config_cache_hits.fetch_add(1, Ordering::Relaxed);
                            return Ok(cached.config.clone());
                        }
                    }
                }
                let config = load_config(&self.config_path)?;
                let mut cache = self
                    .cached_config
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                *cache = Some(CachedConfig {
                    path: self.config_path.clone(),
                    stamp,
                    config: config.clone(),
                });
                Ok(config)
            }
            Err(()) => {
                self.clear_cached_config();
                load_config(&self.config_path)
            }
        }
    }

    pub(crate) fn clear_cached_config(&self) {
        *self
            .cached_config
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = None;
    }

    #[cfg(test)]
    pub(crate) fn config_cache_hit_count(&self) -> u64 {
        self.config_cache_hits.load(Ordering::Relaxed)
    }

    pub(crate) fn config(&self) -> BridgeResult<HostConfig> {
        let _guard = self
            .config_lock
            .lock()
            .map_err(|_| BridgeError::host_state())?;
        self.load_config_locked()
    }

    pub(crate) fn update_config(
        &self,
        update: impl FnOnce(&mut HostConfig),
    ) -> BridgeResult<HostConfig> {
        let guard = self
            .config_lock
            .lock()
            .map_err(|_| BridgeError::host_state())?;
        let mut config = self.load_config_locked()?;
        #[cfg(windows)]
        let previous_binding = config.active_binding().cloned();
        update(&mut config);
        save_config(&self.config_path, &config)?;
        let mut cache = self
            .cached_config
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        *cache = config_file_stamp(&self.config_path)
            .ok()
            .map(|stamp| CachedConfig {
                path: self.config_path.clone(),
                stamp,
                config: config.clone(),
            });
        drop(cache);
        drop(guard);
        #[cfg(windows)]
        if config.active_binding() != previous_binding.as_ref() {
            self.notify_taskbar_authority_changed();
        }
        Ok(config)
    }

    pub(crate) fn staged_purge_hook(&self) -> Arc<dyn Fn() + Send + Sync> {
        let staged = self.staged_composers.clone();
        Arc::new(move || {
            if let Ok(mut store) = staged.lock() {
                store.purge_all();
            }
        })
    }

    pub(crate) fn purge_staged_composer_snapshots(&self) {
        if let Ok(mut store) = self.staged_composers.lock() {
            store.purge_all();
        }
    }

    pub(crate) fn purge_staged_composer_snapshot(&self, label: &str) {
        if let Ok(mut store) = self.staged_composers.lock() {
            store.purge_label(label);
        }
    }

    async fn take_staged_composer_snapshot(
        &self,
        label: &str,
        session: &Arc<Session>,
        effective_conversation: ConversationId,
    ) -> Option<(Snapshot, DeferredHydration)> {
        if self.app_locked.load(Ordering::Acquire) {
            self.purge_staged_composer_snapshots();
            return None;
        }
        let (ticket, mut receiver) = {
            let mut store = self.staged_composers.lock().ok()?;
            if let Some(entry) =
                store.take_valid(label, session, effective_conversation, Instant::now())
            {
                return Some(entry);
            }
            let (ticket, sender) = store.pending.get(label)?;
            (*ticket, sender.subscribe())
        };
        let _ = tokio::time::timeout(STAGED_COMPOSER_WAIT, receiver.changed()).await;
        if self.app_locked.load(Ordering::Acquire) {
            self.purge_staged_composer_snapshots();
            return None;
        }
        let mut store = self.staged_composers.lock().ok()?;
        if store
            .pending
            .get(label)
            .is_some_and(|entry| entry.0 != ticket)
            || store
                .entries
                .get(label)
                .is_some_and(|entry| entry.ticket != ticket)
        {
            return None;
        }
        if store.pending.get(label).map(|entry| entry.0) == Some(ticket) {
            store.pending.remove(label);
        }
        store.take_valid(label, session, effective_conversation, Instant::now())
    }

    fn prestage_reserved_composer_snapshot(
        &self,
        label: &str,
        session: Arc<Session>,
        conversation: ConversationId,
        stage: StagedComposerGuard,
    ) -> BridgeResult<bool> {
        let ticket = stage.ticket;
        let operation = match admit_update_operation(self) {
            Ok(operation) => operation,
            Err(_) => return Ok(false),
        };
        let _work = (stage, operation);
        if self
            .staged_composers
            .lock()
            .map_err(|_| BridgeError::host_state())?
            .pending
            .get(label)
            .map(|entry| entry.0)
            != Some(ticket)
        {
            return Ok(false);
        }
        if self.app_locked.load(Ordering::Acquire) || session.cancel.is_cancelled() {
            return Ok(false);
        }
        session.bind_staged_purge(self.staged_purge_hook());
        let origin = self.config()?.origin;
        let invalidation = session.staged_invalidation_generation();
        if session
            .client
            .decoder_recovery_pending()
            .map_err(error::core_error)?
            .is_some()
        {
            return Ok(false);
        }
        let Some(preferences) = session
            .client
            .notification_preferences()
            .map_err(error::core_error)?
        else {
            return Ok(false);
        };
        if let Some(target) = session.redirected_conversation(conversation)? {
            if target != conversation {
                return Ok(false);
            }
        }
        let payload = session.snapshot_scoped_for_staging(
            &conversation.to_string(),
            head(),
            origin,
            preferences,
        )?;
        if self.app_locked.load(Ordering::Acquire)
            || session.cancel.is_cancelled()
            || session.staged_invalidation_generation() != invalidation
        {
            return Ok(false);
        }
        let stored = self
            .staged_composers
            .lock()
            .map_err(|_| BridgeError::host_state())?
            .finish_stage(
                label,
                ticket,
                StagedComposerSnapshot {
                    ticket,
                    session,
                    conversation,
                    session_invalidation: invalidation,
                    staged_at: Instant::now(),
                    payload,
                },
            );
        Ok(stored)
    }

    #[cfg(test)]
    pub(crate) fn staged_composer_snapshot_count(&self) -> usize {
        self.staged_composers
            .lock()
            .map(|store| store.entries.len())
            .unwrap_or(0)
    }

    #[cfg(test)]
    pub(crate) fn backdate_staged_composer_snapshot(&self, label: &str, age: std::time::Duration) {
        if let Ok(mut store) = self.staged_composers.lock() {
            if let Some(entry) = store.entries.get_mut(label) {
                entry.staged_at = Instant::now() - age;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn lock_app_and_purge_staged(&self) {
        self.app_locked.store(true, Ordering::Release);
        self.purge_staged_composer_snapshots();
    }

    async fn retire_session_preserving_heads(&self, preserve_heads: bool) -> bool {
        self.purge_staged_composer_snapshots();
        if let Ok(mut scopes) = self.composer_scopes.lock() {
            scopes.clear();
        }
        if !preserve_heads {
            if let Ok(mut generation) = self.head_generation.lock() {
                generation.invalidate();
            }
        }
        let session = {
            let mut current = self.session.lock().await;
            if let Some(session) = current.as_ref() {
                session.cancel_session();
            }
            current.take()
        };
        #[cfg(windows)]
        if session.is_some() {
            self.notify_taskbar_authority_changed();
        }
        self.revoke_media_capabilities();
        if let Some(session) = session {
            if !sync::drain(&session, self.session_drain_timeout).await {
                // Keep a cancelled session in the slot until its workers release the shared
                // store; otherwise a later opener could create a concurrent Session.
                let mut current = self.session.lock().await;
                if current.is_none() {
                    *current = Some(session);
                }
                return false;
            }
        }
        self.notification_activation.retire();
        true
    }

    async fn close_session_preserving_heads(&self, preserve_heads: bool) -> bool {
        let _opening = self.session_open_lock.lock().await;
        self.retire_session_preserving_heads(preserve_heads).await
    }

    async fn close_session(&self) {
        let _ = self.close_session_preserving_heads(false).await;
    }

    /// The session for the active binding, opened on demand. A session for any other binding is
    /// stopped first, so a client/key opened for one credential is never reused for another.
    pub async fn session(&self) -> BridgeResult<Option<Arc<Session>>> {
        let operation = self
            .update_safety
            .enter()
            .map_err(|message| BridgeError::new("update-busy", message))?;
        self.session_admitted(&operation).await
    }

    /// Opens the active session while an existing operation admission remains held.
    pub(crate) async fn session_admitted(
        &self,
        operation: &update_safety::OperationGuard,
    ) -> BridgeResult<Option<Arc<Session>>> {
        self.session_admitted_for_computer(operation, None).await
    }

    async fn session_admitted_for_computer(
        &self,
        _operation: &update_safety::OperationGuard,
        computer_attempt: Option<uuid::Uuid>,
    ) -> BridgeResult<Option<Arc<Session>>> {
        if computer_attempt.is_none() {
            if let Ok(_open_guard) = self.session_open_lock.try_lock() {
                if let Ok(current) = self.session.try_lock() {
                    if let Some(existing) = current.as_ref() {
                        if !existing.cancel.is_cancelled() && !existing.is_revoked() {
                            let config = self.config()?;
                            if config.active_binding() == Some(&existing.binding)
                                && enrollment::computer::check_computer_install_access(
                                    self,
                                    &existing.binding,
                                    None,
                                )
                                .is_ok()
                            {
                                return Ok(Some(existing.clone()));
                            }
                        }
                    }
                }
            }
        }
        let _opening = self.session_open_lock.lock().await;
        let config = self.config()?;
        let Some(binding) = config.active_binding().cloned() else {
            // Bind the taken session first: a guard in the `if let` scrutinee would stay locked
            // for the whole block and deadlock the timeout path below.
            let old = {
                let mut current = self.session.lock().await;
                if let Some(old) = current.as_ref() {
                    old.cancel_session();
                }
                current.take()
            };
            if let Some(old) = old {
                #[cfg(windows)]
                self.notify_taskbar_authority_changed();
                // Revoke before draining: a timeout below must not leave the old session's
                // plaintext reachable through media tokens.
                self.revoke_media_capabilities();
                if !sync::drain(&old, self.session_drain_timeout).await {
                    let mut current = self.session.lock().await;
                    if current.is_none() {
                        *current = Some(old);
                    }
                    return Ok(None);
                }
            }
            self.notification_activation.retire();
            self.revoke_media_capabilities();
            return Ok(None);
        };
        enrollment::computer::check_computer_install_access(self, &binding, computer_attempt)?;
        let retiring = {
            let mut current = self.session.lock().await;
            if let Some(existing) = current.as_ref() {
                if existing.binding == binding && existing.is_revoked() {
                    self.plugins.retire();
                    return Err(BridgeError::new(
                        "revoked",
                        "This device credential has been revoked.",
                    ));
                }
                if existing.binding == binding && !existing.cancel.is_cancelled() {
                    return Ok(Some(existing.clone()));
                }
            }
            if let Some(session) = current.as_ref() {
                session.cancel_session();
            }
            current.take()
        };
        if let Some(retiring) = retiring {
            #[cfg(windows)]
            self.notify_taskbar_authority_changed();
            self.notification_activation.retire();
            self.revoke_media_capabilities();
            if !sync::drain(&retiring, self.session_drain_timeout).await {
                // Keep the retiring session observable while its workers own
                // storage. `session_open_lock` serializes every opener, so a
                // timeout must never leave an empty slot that admits another.
                let mut current = self.session.lock().await;
                if current.is_none() {
                    *current = Some(retiring);
                }
                return Err(BridgeError::new(
                    "session-draining",
                    "Peppy is still finishing the previous account session.",
                ));
            }
            let current = self.session.lock().await.clone();
            if current.is_some() {
                return Ok(current);
            }
        }
        if let Ok(mut scopes) = self.composer_scopes.lock() {
            composer_scope::retain_for_binding(&mut scopes, &binding);
        }
        let epochs = config
            .known(&binding)
            .map(|known| known.cached_epochs.clone())
            .unwrap_or_default();
        let (root, store, notifier, opening_binding) = (
            self.root.clone(),
            self.store.clone(),
            self.notifier.clone(),
            binding.clone(),
        );
        let progress = self.launch_progress.clone();
        let session = match blocking(move || {
            session::open_session_with_progress(
                &root,
                &*store,
                &opening_binding,
                &epochs,
                notifier,
                Some(&progress),
            )
        })
        .await
        {
            Ok(session) => Arc::new(session),
            Err(error) => return Err(error),
        };
        session.bind_staged_purge(self.staged_purge_hook());
        sync::start(&session);
        let mut current = self.session.lock().await;
        *current = Some(session.clone());
        Ok(Some(session))
    }

    async fn require_session(&self) -> BridgeResult<Arc<Session>> {
        self.session().await?.ok_or_else(BridgeError::no_session)
    }

    async fn uncancelled_session(&self) -> Option<Arc<Session>> {
        self.session
            .lock()
            .await
            .clone()
            .filter(|session| !session.cancel.is_cancelled())
    }

    /// Every session retirement and binding change revokes session-derived capabilities. Plugin
    /// sandboxes are session-derived too, so they are torn down here.
    fn revoke_media_capabilities(&self) {
        self.purge_staged_composer_snapshots();
        self.plugins.retire();
        if let Ok(mut capabilities) = self.media_capabilities.lock() {
            capabilities.clear();
        }
        let windows = self
            .media_viewers
            .lock()
            .map(|mut viewers| {
                viewers
                    .drain()
                    .filter_map(|(_, viewer)| viewer.window)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for window in windows {
            let _ = window.destroy();
        }
    }

    async fn require_session_admitted(
        &self,
        operation: &update_safety::OperationGuard,
    ) -> BridgeResult<Arc<Session>> {
        self.session_admitted(operation)
            .await?
            .ok_or_else(BridgeError::no_session)
    }
}

/// Opens the current binding for state snapshots, preserving secure-store and session failures.
#[cfg(test)]
async fn snapshot_session(state: &AppState) -> BridgeResult<Option<Arc<Session>>> {
    state.session().await
}

async fn release_media_capabilities(state: &AppState, capabilities: ReleasedMediaCapabilities) {
    let Ok(_operation) = admit_update_operation(state) else {
        return;
    };
    for (session, attachment) in capabilities {
        let active = state.session.lock().await;
        let current = !state.app_locked.load(Ordering::Acquire)
            && active.as_ref().is_some_and(|candidate| {
                !candidate.cancel.is_cancelled()
                    && !session.cancel.is_cancelled()
                    && Arc::ptr_eq(candidate, &session)
            });
        drop(active);
        if current {
            let _ = blocking(move || {
                session
                    .client
                    .release_attachment_ciphertext(attachment)
                    .map_err(core_error)
            })
            .await;
        }
    }
}

fn take_window_media_capabilities(
    state: &AppState,
    window_label: &str,
) -> ReleasedMediaCapabilities {
    let Ok(mut capabilities) = state.media_capabilities.lock() else {
        return Vec::new();
    };
    let tokens: Vec<_> = capabilities
        .iter()
        .filter(|(_, capability)| capability.window_label == window_label)
        .map(|(token, _)| token.clone())
        .collect();
    tokens
        .into_iter()
        .filter_map(|token| {
            capabilities
                .remove(&token)
                .map(|capability| (capability.session, capability.attachment_id))
        })
        .collect()
}

fn head() -> Head {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let (enabled, capability, note) = (true, "available", None);
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let (enabled, capability, note) = (
        false,
        "unsupported",
        Some("Floating conversation heads are unavailable on this platform.".into()),
    );
    Head {
        enabled,
        capability,
        note,
        pinned_conversation_ids: None,
        panel: None,
    }
}

fn empty_snapshot(origin: Option<String>) -> Snapshot {
    let code = if origin.is_some() {
        "credentials-required"
    } else {
        "server-required"
    };
    Snapshot {
        version: "1",
        mode: "native",
        writes_paused: false,
        session_scope_id: None,
        connection: dto::Connection {
            state: "offline",
            origin,
            error_code: Some(code),
        },
        encryption: dto::Encryption {
            state: "locked",
            profile_fingerprint: None,
        },
        gateways: vec![],
        conversations: vec![],
        notifications: vec![],
        app_filters: vec![],
        notification_dismissal_blocks: vec![],
        notification_preferences: NotificationPreferences::default(),
        active_conversation_id: None,
        requested_redirect: None,
        draft: None,
        head: head(),
        desktop: None,
        device_role: None,
        owner_promotion_supported: None,
        pending_count: 0,
        quarantine_count: 0,
        contact_resolution: None,
        contact_name_conflicts: None,
        contact_books: None,
        contacts_pending_count: None,
        contact_sync: None,
        tone_overrides: None,
        sync_progress: None,
        rcs_status: None,
    }
}

fn locked_snapshot(checking: bool, storage_available: bool) -> Snapshot {
    let mut snapshot = empty_snapshot(None);
    snapshot.connection.error_code = Some(if checking {
        "app-lock-checking"
    } else if storage_available {
        "app-locked"
    } else {
        "secure-store-unavailable"
    });
    snapshot
}

fn revoked_snapshot(origin: Option<String>) -> Snapshot {
    let mut snapshot = empty_snapshot(origin);
    snapshot.connection.state = "error";
    snapshot.connection.error_code = Some("revoked");
    snapshot
}

#[derive(Debug, PartialEq, Eq)]
enum SnapshotFinalization {
    Locked,
    Revoked,
    Empty,
    Publish,
}

async fn finalize_snapshot(
    state: &AppState,
    session: &Arc<Session>,
) -> BridgeResult<SnapshotFinalization> {
    if state.app_locked.load(Ordering::Acquire) {
        return Ok(SnapshotFinalization::Locked);
    }
    let current = state.session.lock().await;
    if state.app_locked.load(Ordering::Acquire) {
        return Ok(SnapshotFinalization::Locked);
    }
    let _config = state
        .config_lock
        .lock()
        .map_err(|_| BridgeError::host_state())?;
    let active_binding = state.load_config_locked()?.active_binding().cloned();
    if state.app_locked.load(Ordering::Acquire) {
        return Ok(SnapshotFinalization::Locked);
    }
    let installed = current
        .as_ref()
        .is_some_and(|installed| Arc::ptr_eq(installed, session));
    let cancelled = session.cancel.is_cancelled();
    let status = session
        .status
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if installed && active_binding.as_ref() == Some(&session.binding) && status.revoked {
        return Ok(SnapshotFinalization::Revoked);
    }
    if installed && active_binding.as_ref() == Some(&session.binding) && !cancelled {
        Ok(SnapshotFinalization::Publish)
    } else {
        Ok(SnapshotFinalization::Empty)
    }
}

pub(crate) fn spawn_staged_composer_snapshot(
    app: &tauri::AppHandle,
    session: Arc<Session>,
    conversation: ConversationId,
    stage: StagedComposerGuard,
) {
    let label = format!("{}{}", tray::COMPOSER_PREFIX, conversation);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let _ = blocking(move || {
            let state = app.state::<AppState>();
            state.prestage_reserved_composer_snapshot(&label, session, conversation, stage)
        })
        .await;
    });
}

pub(crate) fn register_deferred_panel_state_event(
    app: &tauri::AppHandle,
    label: &str,
) -> DeferredPanelWaiter {
    let state = app.state::<AppState>();
    let waiter = match state.staged_composers.lock() {
        Ok(mut store) => store.register_panel(label),
        Err(_) => {
            let (_, receiver) = tokio::sync::oneshot::channel();
            DeferredPanelWaiter {
                id: 0,
                receiver,
                deadline: tokio::time::Instant::now() + DEFERRED_PANEL_STATE_EVENT_TIMEOUT,
            }
        }
    };
    waiter
}

pub(crate) fn spawn_deferred_panel_state_event(
    app: tauri::AppHandle,
    label: String,
    waiter: DeferredPanelWaiter,
) {
    tauri::async_runtime::spawn(async move {
        let DeferredPanelWaiter {
            id,
            receiver,
            deadline,
        } = waiter;
        tokio::select! {
            _ = receiver => {}
            _ = tokio::time::sleep_until(deadline) => {}
        }
        if let Some(state) = app.try_state::<AppState>() {
            if let Ok(mut store) = state.staged_composers.lock() {
                store.remove_panel_registration(&label, id);
            }
        }
        let _ = app.emit(STATE_EVENT, ());
    });
}

fn notify_panel_initial_load_complete(state: &AppState, label: &str, registration: Option<u64>) {
    let Some(registration) = registration else {
        return;
    };
    let sender = state.staged_composers.lock().ok().and_then(|mut store| {
        if store.panel_consumed.get(label).map(|entry| entry.0) == Some(registration) {
            store.panel_consumed.remove(label)
        } else {
            None
        }
    });
    if let Some((_, tx)) = sender {
        let _ = tx.send(());
    }
}

pub(crate) struct LoadStateOptions {
    pub(crate) conversation_id: Option<String>,
    pub(crate) history_from_message_id: Option<String>,
    pub(crate) origin: Option<String>,
    pub(crate) preferences: NotificationPreferences,
    pub(crate) metadata_only: bool,
    pub(crate) conversation_only: Option<bool>,
}

/// Loads a snapshot using the same window scope policy as the Tauri command.
#[cfg(test)]
async fn load_state_for_window(
    state: &AppState,
    label: &str,
    session: Arc<Session>,
    conversation_id: Option<String>,
    history_from_message_id: Option<String>,
    origin: Option<String>,
    preferences: NotificationPreferences,
) -> BridgeResult<(Snapshot, DeferredHydration)> {
    load_state_for_window_with_options(
        state,
        label,
        session,
        LoadStateOptions {
            conversation_id,
            history_from_message_id,
            origin,
            preferences,
            metadata_only: false,
            conversation_only: None,
        },
    )
    .await
}

pub(crate) async fn load_state_for_window_with_options(
    state: &AppState,
    label: &str,
    session: Arc<Session>,
    options: LoadStateOptions,
) -> BridgeResult<(Snapshot, DeferredHydration)> {
    let LoadStateOptions {
        conversation_id,
        history_from_message_id,
        origin,
        preferences,
        metadata_only,
        conversation_only,
    } = options;
    if label == tray::MAIN {
        if conversation_only == Some(true) {
            if let Some(requested) = conversation_id {
                return blocking(move || {
                    session.snapshot_conversation_only(
                        &requested,
                        history_from_message_id.as_deref(),
                        head(),
                        origin,
                        preferences,
                        metadata_only,
                    )
                })
                .await;
            }
        }
        return blocking(move || {
            session.snapshot_with_metadata_only(
                conversation_id.as_deref(),
                history_from_message_id.as_deref(),
                head(),
                origin,
                preferences,
                metadata_only,
            )
        })
        .await;
    }
    let source = tray::composer_conversation(label).ok_or_else(window_error)?;
    let redirected = blocking({
        let session = session.clone();
        move || session.redirected_conversation(source)
    })
    .await?;
    if let Some(target) = redirected {
        if conversation_id
            .as_deref()
            .and_then(|id| ConversationId::from_str(id).ok())
            .is_some_and(|id| id == source || id == target)
        {
            remember_composer_target(state, label, &session, &target.to_string());
        }
    }
    let requested_source = conversation_id
        .as_deref()
        .and_then(|id| ConversationId::from_str(id).ok())
        == Some(source);
    let conversation_id =
        effective_composer_conversation(state, label, &session, conversation_id.as_deref())?
            .expect("composer conversation");
    blocking(move || {
        let mut result = if metadata_only {
            session.snapshot_scoped_metadata_only(
                &conversation_id.to_string(),
                head(),
                origin,
                preferences,
            )?
        } else {
            session.snapshot_scoped(
                &conversation_id.to_string(),
                history_from_message_id.as_deref(),
                head(),
                origin,
                preferences,
            )?
        };
        if requested_source && source != conversation_id {
            result.0.requested_redirect = Some(peppy_desktop_api::RequestedRedirect {
                from: source.to_string(),
                to: conversation_id.to_string(),
            });
        }
        Ok(result)
    })
    .await
}

#[tauri::command]
async fn load_state(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    conversation_id: Option<String>,
    history_from_message_id: Option<String>,
    metadata_only: Option<bool>,
    conversation_only: Option<bool>,
) -> BridgeResult<Snapshot> {
    let panel_registration = state.staged_composers.lock().ok().and_then(|store| {
        store
            .panel_consumed
            .get(window.label())
            .map(|entry| entry.0)
    });
    let result = async {
        let operation = admit_update_operation(&state)?;
        if state.app_locked.load(Ordering::Acquire) {
            state.purge_staged_composer_snapshots();
            return Ok(locked_snapshot(
                state.app_lock_checking.load(Ordering::Acquire),
                state.app_lock_storage_available.load(Ordering::Acquire),
            ));
        }
        let origin = state.config()?.origin;
        let session = match state.session_admitted(&operation).await {
            Ok(Some(session)) => session,
            Ok(None) => return Ok(empty_snapshot(origin)),
            Err(error) if error.code == "revoked" => return Ok(revoked_snapshot(origin)),
            Err(error) => return Err(error),
        };
        state
            .launch_progress
            .enter(peppy_desktop_api::LaunchPhase::Loading);
        session.consume_deferred_follow_up();
        let metadata_only_flag = metadata_only.unwrap_or(false);
        let prestaged = if window.label() != tray::MAIN
            && !metadata_only_flag
            && history_from_message_id.is_none()
        {
            match effective_composer_conversation(
                &state,
                window.label(),
                &session,
                conversation_id.as_deref(),
            )
            .ok()
            .flatten()
            {
                Some(effective_conversation) => {
                    state
                        .take_staged_composer_snapshot(
                            window.label(),
                            &session,
                            effective_conversation,
                        )
                        .await
                }
                None => None,
            }
        } else {
            None
        };
        let (mut snapshot, deferred) = match prestaged {
            Some(staged) => staged,
            None => {
                let preferences = {
                    let session = session.clone();
                    let settings = state.notifications.clone();
                    blocking(move || session.notification_preferences(&settings)).await?
                };
                load_state_for_window_with_options(
                    &state,
                    window.label(),
                    session.clone(),
                    LoadStateOptions {
                        conversation_id,
                        history_from_message_id,
                        origin: origin.clone(),
                        preferences,
                        metadata_only: metadata_only_flag,
                        conversation_only,
                    },
                )
                .await?
            }
        };
        session.mark_first_snapshot_served();
        match finalize_snapshot(&state, &session).await? {
            SnapshotFinalization::Locked => {
                state.purge_staged_composer_snapshots();
                return Ok(locked_snapshot(
                    state.app_lock_checking.load(Ordering::Acquire),
                    state.app_lock_storage_available.load(Ordering::Acquire),
                ));
            }
            SnapshotFinalization::Revoked => return Ok(revoked_snapshot(origin)),
            SnapshotFinalization::Empty => return Ok(empty_snapshot(state.config()?.origin)),
            SnapshotFinalization::Publish => {}
        }
        let (pinned_conversation_ids, panel) = heads_runtime::snapshot(&app, window.label());
        snapshot.head.pinned_conversation_ids = Some(pinned_conversation_ids);
        snapshot.head.panel = Some(panel);
        snapshot.desktop = Some(dto::Desktop {
            tray_available: TRAY_ACTIVE.load(Ordering::Relaxed),
            #[cfg(target_os = "linux")]
            start_at_login: login_item::registration_status(&app) == login_item::StartupState::On,
            #[cfg(not(target_os = "linux"))]
            start_at_login: app.autolaunch().is_enabled().unwrap_or(false),
            startup_supported: cfg!(any(
                target_os = "macos",
                target_os = "windows",
                target_os = "linux"
            )),
            background: startup::background_requested(std::env::args()),
        });
        if session.schedule_deferred_follow_up(deferred) {
            session.notify_deferred_follow_up();
        }
        start_search_index_driver(app, session);
        notify_panel_initial_load_complete(&state, window.label(), panel_registration);
        Ok(snapshot)
    }
    .await;
    state.launch_progress.mark_ready();
    result
}

#[tauri::command]
fn launch_progress(state: State<'_, AppState>) -> peppy_desktop_api::LaunchProgress {
    state.launch_progress.snapshot()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SearchIndexDriverAction {
    Wait,
    Ready { notify: bool },
}

fn observe_search_index_state(
    session: &Session,
    prior_state: Option<SearchIndexState>,
    state: SearchIndexState,
) -> SearchIndexDriverAction {
    if prior_state == Some(SearchIndexState::Indexing) {
        session
            .index_driver_saw_indexing
            .store(true, Ordering::Release);
    }
    match state {
        SearchIndexState::Indexing => {
            session
                .index_driver_saw_indexing
                .store(true, Ordering::Release);
            SearchIndexDriverAction::Wait
        }
        SearchIndexState::Ready => SearchIndexDriverAction::Ready {
            notify: session
                .index_driver_saw_indexing
                .swap(false, Ordering::AcqRel),
        },
    }
}

async fn search_index_state(session: Arc<Session>) -> BridgeResult<SearchIndexState> {
    blocking(move || {
        session
            .client
            .search_local(LocalSearchRequest {
                query: String::new(),
                kind: None,
                cursor: None,
                limit: None,
            })
            .map(|page| page.index_state)
            .map_err(core_error)
    })
    .await
}

fn claim_search_index_driver(session: &Session) -> bool {
    !session.index_driver_ready.load(Ordering::Acquire)
        && session
            .index_driver_running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
}

async fn complete_search_index_batch(
    session: &Session,
    operation: update_safety::OperationGuard,
    action: SearchIndexDriverAction,
) -> bool {
    drop(operation);
    match action {
        SearchIndexDriverAction::Ready { notify } => {
            session.index_driver_ready.store(true, Ordering::Release);
            if notify {
                session.notify();
            }
            false
        }
        SearchIndexDriverAction::Wait => {
            tokio::select! {
                _ = session.cancel.cancelled() => false,
                _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => true,
            }
        }
    }
}

fn start_search_index_driver(app: tauri::AppHandle, session: Arc<Session>) {
    if !claim_search_index_driver(&session) {
        return;
    }
    let worker_session = session.clone();
    session.track_worker(tokio::spawn(async move {
        let session = worker_session;
        let mut initial_state = true;
        loop {
            let state = app.state::<AppState>();
            if state.app_locked.load(Ordering::Acquire)
                || session.cancel.is_cancelled()
                || !session_is_current(&state, &session).await
            {
                break;
            }
            let operation = match admit_update_operation(&state) {
                Ok(operation) => operation,
                Err(_) => break,
            };
            let prior_state = if initial_state {
                initial_state = false;
                match search_index_state(session.clone()).await {
                    Ok(state) => state,
                    Err(_) => break,
                }
            } else {
                SearchIndexState::Indexing
            };
            if state.app_locked.load(Ordering::Acquire)
                || session.cancel.is_cancelled()
                || !session_is_current(&state, &session).await
            {
                break;
            }
            if prior_state == SearchIndexState::Ready {
                let action = observe_search_index_state(&session, None, SearchIndexState::Ready);
                let _ = complete_search_index_batch(&session, operation, action).await;
                break;
            }
            let driver_session = session.clone();
            let progress = blocking(move || {
                driver_session
                    .client
                    .advance_search_index(Some(100))
                    .map_err(core_error)
            })
            .await;
            let Ok(progress) = progress else { break };
            if state.app_locked.load(Ordering::Acquire)
                || session.cancel.is_cancelled()
                || !session_is_current(&state, &session).await
            {
                break;
            }
            let action =
                observe_search_index_state(&session, Some(prior_state), progress.index_state);
            if !complete_search_index_batch(&session, operation, action).await {
                break;
            }
        }
        session.index_driver_running.store(false, Ordering::Release);
    }));
}

#[tauri::command]
async fn search_local(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    input: peppy_desktop_api::LocalSearchRequestView,
) -> BridgeResult<peppy_desktop_api::LocalSearchPageView> {
    let operation = admit_update_operation(&state)?;
    require_main(window.label())?;
    if state.app_locked.load(Ordering::Acquire) {
        return Err(BridgeError::new("app-locked", "Peppy is locked."));
    }
    let session = state.require_session_admitted(&operation).await?;
    let search_session = session.clone();
    let page = blocking(move || {
        let page = search_session
            .client
            .search_local_with_networks(input.into(), search_session.networks_shown())
            .map_err(core_error)?;
        contacts::search_page_view(&search_session, page)
    })
    .await?;
    if state.app_locked.load(Ordering::Acquire) || !session_is_current(&state, &session).await {
        return Err(BridgeError::new("app-locked", "Peppy is locked."));
    }
    Ok(page)
}

#[tauri::command]
async fn advance_search_index(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    input: Option<peppy_desktop_api::AdvanceSearchIndexInputView>,
) -> BridgeResult<peppy_desktop_api::SearchIndexProgressView> {
    let operation = admit_update_operation(&state)?;
    require_main(window.label())?;
    if state.app_locked.load(Ordering::Acquire) {
        return Err(BridgeError::new("app-locked", "Peppy is locked."));
    }
    let session = state.require_session_admitted(&operation).await?;
    let budget_rows = input.and_then(|input| input.budget_rows);
    let index_session = session.clone();
    let progress = blocking(move || {
        index_session
            .client
            .advance_search_index(budget_rows)
            .map(peppy_desktop_api::search_index_progress_view)
            .map_err(core_error)
    })
    .await?;
    if state.app_locked.load(Ordering::Acquire) || !session_is_current(&state, &session).await {
        return Err(BridgeError::new("app-locked", "Peppy is locked."));
    }
    Ok(progress)
}

#[tauri::command]
async fn load_message_window(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    input: peppy_desktop_api::MessageWindowRequestView,
) -> BridgeResult<peppy_desktop_api::MessageWindowView<dto::MessageView>> {
    let operation = admit_update_operation(&state)?;
    require_main(window.label())?;
    if state.app_locked.load(Ordering::Acquire) {
        return Err(BridgeError::new("app-locked", "Peppy is locked."));
    }
    let session = state.require_session_admitted(&operation).await?;
    let history_session = session.clone();
    let result = blocking(move || history_session.message_window(input)).await?;
    if state.app_locked.load(Ordering::Acquire) || !session_is_current(&state, &session).await {
        return Err(BridgeError::new("app-locked", "Peppy is locked."));
    }
    Ok(result)
}

fn invalid_url() -> BridgeError {
    BridgeError::new("invalid-request", "The URL is invalid.")
}

fn contains_forbidden_url_character(value: &str) -> bool {
    value.chars().any(|character| {
        matches!(
            get_general_category(character),
            GeneralCategory::Control | GeneralCategory::Format
        )
    })
}

const CURSOR_MCP_INSTALL_URL_PREFIX: &str = "cursor://anysphere.cursor-deeplink/mcp/install?";
const MCP_OAUTH_NATIVE_REDIRECT_SCHEMES: &[&str] = &[
    "vscode",
    "vscode-insiders",
    "cursor",
    "windsurf",
    "jetbrains",
];

/// Accepts only Cursor's MCP install deeplink: fixed scheme, host, and path, with a
/// non-empty query and no fragment. Userinfo and ports cannot appear because the
/// authority is fixed by the prefix.
fn validate_cursor_mcp_install_url(value: &str) -> BridgeResult<url::Url> {
    if value.len() <= CURSOR_MCP_INSTALL_URL_PREFIX.len() || value.contains('#') {
        return Err(invalid_url());
    }
    let url = url::Url::parse(value).map_err(|_| invalid_url())?;
    if url.scheme() != "cursor"
        || url.host_str() != Some("anysphere.cursor-deeplink")
        || url.path() != "/mcp/install"
        || url.query().is_none_or(str::is_empty)
        || url.fragment().is_some()
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(invalid_url());
    }
    Ok(url)
}

fn validate_external_url(value: &str) -> BridgeResult<url::Url> {
    if value.chars().count() > 4096
        || contains_forbidden_url_character(value)
        || value.contains('\\')
    {
        return Err(invalid_url());
    }
    let normalized = if value.starts_with("www.") {
        format!("https://{value}")
    } else {
        value.to_owned()
    };
    if normalized.starts_with(CURSOR_MCP_INSTALL_URL_PREFIX) {
        return validate_cursor_mcp_install_url(&normalized);
    }
    if !(normalized.starts_with("http://") || normalized.starts_with("https://")) {
        return Err(invalid_url());
    }
    let authority = normalized
        .split_once("://")
        .map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or_default())
        .unwrap_or_default();
    if authority.is_empty() || authority.ends_with(':') || authority.contains('@') {
        return Err(invalid_url());
    }
    let raw_host = authority
        .strip_prefix('[')
        .and_then(|authority| authority.split_once(']').map(|(host, _)| host))
        .unwrap_or_else(|| {
            authority
                .rsplit_once(':')
                .map_or(authority, |(host, port)| {
                    if port.chars().all(|character| character.is_ascii_digit()) {
                        host
                    } else {
                        authority
                    }
                })
        });
    if raw_host.is_empty()
        || (!authority.starts_with('[')
            && raw_host.split('.').any(|label| {
                label.is_empty()
                    || label.starts_with('-')
                    || label.ends_with('-')
                    || !label.chars().all(|character| {
                        character.is_alphanumeric()
                            || character == '-'
                            || matches!(character as u32, 0x0300..=0x036f | 0x1ab0..=0x1aff | 0x1dc0..=0x1dff | 0x20d0..=0x20ff | 0xfe20..=0xfe2f)
                    })
            }))
    {
        return Err(invalid_url());
    }
    let url = url::Url::parse(&normalized).map_err(|_| invalid_url())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(invalid_url());
    }
    if matches!(url.host(), Some(url::Host::Ipv4(_)))
        && raw_host != url.host_str().unwrap_or_default()
    {
        return Err(invalid_url());
    }
    Ok(url)
}

fn validate_mcp_oauth_redirect_url(value: &str) -> BridgeResult<url::Url> {
    if value.chars().count() > 4096
        || contains_forbidden_url_character(value)
        || value.contains('\\')
    {
        return Err(invalid_url());
    }
    let url = url::Url::parse(value).map_err(|_| invalid_url())?;
    if !MCP_OAUTH_NATIVE_REDIRECT_SCHEMES.contains(&url.scheme())
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid_url());
    }
    Ok(url)
}

fn has_url_credentials(url: &url::Url) -> bool {
    !url.username().is_empty() || url.password().is_some()
}

fn matches_origin(url: &url::Url, trusted: &url::Url) -> bool {
    !has_url_credentials(url)
        && !has_url_credentials(trusted)
        && url.scheme() == trusted.scheme()
        && url.host() == trusted.host()
        && url.port_or_known_default() == trusted.port_or_known_default()
}

fn allows_app_navigation(url: &url::Url, configured_dev_url: Option<&url::Url>) -> bool {
    let trusted_tauri_origin =
        url::Url::parse("tauri://localhost").expect("valid trusted asset origin");
    let trusted_windows_origin =
        url::Url::parse("http://tauri.localhost").expect("valid trusted asset origin");
    matches_origin(url, &trusted_tauri_origin)
        || matches_origin(url, &trusted_windows_origin)
        || (cfg!(debug_assertions)
            && configured_dev_url.is_some_and(|dev_url| matches_origin(url, dev_url)))
}

#[tauri::command]
fn open_external_url(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    url: String,
) -> BridgeResult<()> {
    if state.app_locked.load(Ordering::Acquire) {
        return Err(BridgeError::new("app-locked", "Peppy is locked."));
    }
    let _operation = admit_update_operation(&state)?;
    require_main_or_composer(window.label())?;
    let url = validate_external_url(&url)?;
    app.opener()
        .open_url(url.as_str(), None::<String>)
        .map_err(|_| BridgeError::new("open-failed", "Could not open the URL."))
}

#[tauri::command]
fn open_mcp_oauth_redirect(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    url: String,
) -> BridgeResult<()> {
    if state.app_locked.load(Ordering::Acquire) {
        return Err(BridgeError::new("app-locked", "Peppy is locked."));
    }
    let _operation = admit_update_operation(&state)?;
    require_main_or_composer(window.label())?;
    let url = validate_external_url(&url).or_else(|_| validate_mcp_oauth_redirect_url(&url))?;
    app.opener()
        .open_url(url.as_str(), None::<String>)
        .map_err(|_| BridgeError::new("open-failed", "Could not open the URL."))
}

async fn session_is_current(state: &AppState, session: &Arc<Session>) -> bool {
    state.session.lock().await.as_ref().is_some_and(|current| {
        !current.cancel.is_cancelled()
            && !session.cancel.is_cancelled()
            && Arc::ptr_eq(current, session)
    })
}

#[tauri::command]
async fn account_access(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> BridgeResult<peppy_desktop_api::account_access::AccountAccessResult> {
    require_main_or_composer(window.label())?;
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    account_access::status(session).await
}

#[tauri::command]
async fn attachment_retention_status(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> BridgeResult<peppy_desktop_api::attachment_retention::AttachmentRetentionStatusResult> {
    require_main(window.label())?;
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    attachment_retention::status(session).await
}

#[tauri::command]
async fn attachment_retention_state(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    attachment_id: String,
) -> BridgeResult<peppy_desktop_api::attachment_retention::AttachmentRetentionStateDto> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    check_attachment_window_scope(&state, &session, &window, &attachment_id).await?;
    let attachment_id = AttachmentId::from_str(&attachment_id)
        .map_err(|_| BridgeError::new("invalid-request", "The attachment ID is invalid."))?;
    let client = session.client.clone();
    let result = blocking(move || {
        client
            .attachment_retention_state(attachment_id)
            .map_err(core_error)
    })
    .await?;
    Ok(peppy_desktop_api::attachment_retention::attachment_retention_state_dto(result))
}

#[tauri::command]
async fn load_history(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    conversation_id: String,
    before_message_id: String,
) -> BridgeResult<HistoryPage> {
    let operation = admit_update_operation(&state)?;
    if state.app_locked.load(Ordering::Acquire) {
        return Err(BridgeError::new("app-locked", "Peppy is locked."));
    }
    let session = state.require_session_admitted(&operation).await?;
    let scoped_conversation = if window.label() == tray::MAIN {
        ConversationId::from_str(&conversation_id)
            .map_err(|_| BridgeError::new("invalid-request", "The conversation ID is invalid."))?
    } else {
        effective_composer_conversation(&state, window.label(), &session, Some(&conversation_id))?
            .expect("composer conversation")
    };
    let history_session = session.clone();
    let page = blocking(move || {
        history_session.history_page(&scoped_conversation.to_string(), &before_message_id)
    })
    .await?;
    if state.app_locked.load(Ordering::Acquire) || !session_is_current(&state, &session).await {
        return Err(BridgeError::new("app-locked", "Peppy is locked."));
    }
    Ok(page)
}

#[tauri::command]
async fn configure_server(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    origin: String,
) -> BridgeResult<()> {
    let operation = admit_update_operation(&state)?;
    require_main(window.label())?;
    let origin = origin::validate_origin(&origin)?;
    let _import = state.import_lock.lock().await;
    let previous = state.config()?;
    let switching = previous.origin.as_deref() != Some(origin.as_str());
    let permit = if switching {
        Some(lifecycle::prepare_switch(&app).await?)
    } else {
        None
    };
    // Credentials bound to another origin are deactivated (kept in secure storage, never sent to
    // the new origin); a binding previously imported for this origin is reactivated.
    let updated = state.update_config(|config| config.select_origin(&origin))?;
    let switched = switching || previous.active_binding() != updated.active_binding();
    let preserve_heads = previous.active_binding() == updated.active_binding();
    state.close_session_preserving_heads(preserve_heads).await;
    if let Err(error) = state.session_admitted(&operation).await {
        let rollback = previous.clone();
        let _ = state.update_config(|config| *config = rollback);
        state.close_session_preserving_heads(preserve_heads).await;
        let _ = state.session_admitted(&operation).await;
        return Err(error);
    }
    if switched {
        diagnostics::wipe_on_device_removal(&*state.store).await;
    }
    if let Some(permit) = permit {
        permit.finish().await?;
    }
    (state.notifier)();
    Ok(())
}

/// Activates a credential produced by a native enrollment flow. Its origin is selected first so
/// the existing origin-binding, verification, and activation checks apply unchanged; the previous
/// configuration is restored if any step fails.
async fn activate_native_credential(
    app: &tauri::AppHandle,
    state: &AppState,
    operation: &update_safety::OperationGuard,
    bytes: zeroize::Zeroizing<Vec<u8>>,
) -> BridgeResult<()> {
    let (credential, anchor) = parse_anchored_import(&bytes)?;
    let credential = Arc::new(credential);
    drop(bytes);
    let _import = state.import_lock.lock().await;
    let previous = state.config()?;
    let switched_binding = previous.active_binding() != Some(&credential.binding());
    let permit = if switched_binding {
        Some(lifecycle::prepare_switch(app).await?)
    } else {
        None
    };
    let result = async {
        state.update_config(|config| config.select_origin(&credential.origin))?;
        verify_import(state, &credential, None).await?;
        activate_anchored_locked(state, credential.clone(), anchor, Some(operation), None).await
    }
    .await;
    if let Err(error) = result {
        let rollback = previous.clone();
        let _ = state.update_config(|config| *config = rollback);
        return Err(error);
    }
    if switched_binding {
        diagnostics::wipe_on_device_removal(&*state.store).await;
    }
    if let Some(permit) = permit {
        permit.finish().await?;
    }
    (state.notifier)();
    Ok(())
}

/// Shared by tests: proves the credential at its own origin,
/// then activates it under the import lock.
#[cfg(test)]
async fn verify_and_activate_test_credential(
    state: &AppState,
    credential: Arc<credentials::ImportedCredential>,
) -> BridgeResult<()> {
    verify_import(state, &credential, None).await?;
    activate_import(state, credential).await
}

async fn verify_import(
    state: &AppState,
    credential: &Arc<credentials::ImportedCredential>,
    computer_attempt: Option<uuid::Uuid>,
) -> BridgeResult<()> {
    // Refuse before any network use: the token must never be sent to a non-configured origin.
    check_configured_origin(state, credential)?;
    enrollment::computer::check_computer_install_access(
        state,
        &credential.binding(),
        computer_attempt,
    )?;
    let (store, check) = (state.store.clone(), credential.clone());
    blocking(move || check_origin_binding(&*store, &check)).await?;
    let api = net::Api::new(&credential.origin, &credential.device_token)?;
    fetch_vault(&api, &credential.vault_id, &credential.device_id).await?;
    Ok(())
}

fn check_configured_origin(
    state: &AppState,
    credential: &credentials::ImportedCredential,
) -> BridgeResult<()> {
    match state.config()?.origin {
        Some(origin) if origin != credential.origin => Err(BridgeError::new(
            "origin-binding",
            "This credential belongs to a different server. Configure that server URL first; credentials are never sent to another origin.",
        )),
        _ => Ok(()),
    }
}

/// Serialized activation of an already verified credential: the origin binding is re-checked,
/// an existing database key is preserved (never replaced), the credential is stored, the config
/// activated, and any session for the binding is replaced so a rotated token takes effect.
#[cfg(test)]
async fn activate_import(
    state: &AppState,
    credential: Arc<credentials::ImportedCredential>,
) -> BridgeResult<()> {
    let _import = state.import_lock.lock().await;
    activate_anchored_locked(state, credential, None, None, None).await
}

/// Test-only: activates an import that may carry a v2 epoch anchor.
#[cfg(test)]
async fn activate_anchored_import(
    state: &AppState,
    credential: Arc<credentials::ImportedCredential>,
    anchor: Option<credentials::EpochAnchorImport>,
) -> BridgeResult<()> {
    let _import = state.import_lock.lock().await;
    activate_anchored_locked(state, credential, anchor, None, None).await
}

/// Activates an import. A v2 anchor is persisted in the local database before the first unlock.
async fn activate_anchored_locked(
    state: &AppState,
    credential: Arc<credentials::ImportedCredential>,
    anchor: Option<credentials::EpochAnchorImport>,
    operation: Option<&update_safety::OperationGuard>,
    computer_attempt: Option<uuid::Uuid>,
) -> BridgeResult<()> {
    // Re-checked under the lock: the origin may have changed while the credential was verified.
    check_configured_origin(state, &credential)?;
    let binding = credential.binding();
    enrollment::computer::check_computer_install_access(state, &binding, computer_attempt)?;
    let previous = state.config()?;
    let preserve_heads = previous.active_binding() == Some(&binding);
    let (store, root, keyed, stored) = (
        state.store.clone(),
        state.root.clone(),
        binding.clone(),
        credential.clone(),
    );
    blocking(move || {
        check_origin_binding(&*store, &stored)?;
        let database = keyed.database_path(&root);
        let key = ensure_database_key(&*store, &keyed, &database)?;
        if let Some(anchor) = &anchor {
            apply_epoch_anchor(&keyed, &database, &key, anchor)?;
        }
        store_import(&*store, &stored, anchor.as_ref())
    })
    .await?;
    state.update_config(|config| {
        config.select_origin(&binding.origin);
        config.remember(&binding);
        config.active = Some(binding.clone());
    })?;
    let closed = state.close_session_preserving_heads(preserve_heads).await;
    let open_session = if !closed {
        Err(BridgeError::new(
            "session-draining",
            "Peppy is still finishing the previous account session.",
        ))
    } else {
        match operation {
            Some(operation) => {
                state
                    .session_admitted_for_computer(operation, computer_attempt)
                    .await
            }
            None => state.session().await,
        }
    };
    if let Err(error) = open_session {
        let rollback = previous.clone();
        let _ = state.update_config(|config| *config = rollback);
        state.close_session_preserving_heads(preserve_heads).await;
        let _ = match operation {
            Some(operation) => state.session_admitted(operation).await,
            None => state.session().await,
        };
        return Err(error);
    }
    Ok(())
}

#[tauri::command]
async fn unlock_sync(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> BridgeResult<()> {
    let operation = admit_update_operation(&state)?;
    require_main(window.label())?;
    let session = state.require_session_admitted(&operation).await?;
    let vault = fetch_vault(
        &session.api,
        &session.binding.vault_id,
        &session.binding.device_id,
    )
    .await?;
    session.set_status(|status| status.owner_promotion_supported = vault.owner_promotion);
    let (profile, header) = vault_header(&vault)?;
    let Some(passphrase) = dialogs::passphrase(&app, dialogs::PassphrasePurpose::Unlock).await?
    else {
        return Ok(());
    };
    let verified_passphrase = passphrase.clone();
    let result = unlock_with(
        &state,
        &session,
        profile,
        header,
        passphrase,
        vault.profile_fingerprint,
    )
    .await;
    if result.is_ok() {
        if let Ok(current) = state.require_session_admitted(&operation).await {
            if Arc::ptr_eq(&current, &session) && current.binding == session.binding {
                let _ = enrollment::save_verified_vault_secret_if_empty(
                    &*state.store,
                    &session.binding.vault_secret_account(),
                    &verified_passphrase,
                );
            }
        }
    }
    session.notify();
    result
}

impl AppState {
    /// Records a conversation as recently active. Persistence failures are logged and never
    /// change the caller's result.
    pub(crate) fn record_recent(&self, binding: &credentials::Binding, conversation_id: &str) {
        if let Err(error) = self
            .recents
            .touch(binding, conversation_id, unix_timestamp())
        {
            eprintln!("peppy: could not save recent conversation: {error}");
        }
    }
}

#[tauri::command]
async fn mark_seen(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    visible_message_ids: Vec<String>,
) -> BridgeResult<()> {
    let operation = admit_update_operation(&state)?;
    // A composer must never acknowledge another conversation's messages. The
    // UI supplies message IDs rather than a conversation ID, so resolve each
    // one through the scoped native session before applying the acknowledgement.
    if !window.is_visible().unwrap_or(false)
        || window.is_minimized().unwrap_or(true)
        || !window.is_focused().unwrap_or(false)
    {
        return Err(BridgeError::new(
            "window-not-visible",
            "Messages can only be marked seen from a visible focused window.",
        ));
    }
    let session = state.require_session_admitted(&operation).await?;
    let conversation = if window.label() == tray::MAIN {
        None
    } else {
        let source = tray::composer_conversation(window.label()).ok_or_else(window_error)?;
        effective_composer_conversation(
            &state,
            window.label(),
            &session,
            Some(&source.to_string()),
        )?
    };
    blocking(move || session.mark_seen_scoped(&visible_message_ids, conversation)).await
}

/// Copies a one-time code and then marks its item read. The code is re-derived natively; the
/// renderer never supplies it. Clipboard failure leaves the item unread.
#[tauri::command]
async fn copy_one_time_code(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    target: OneTimeCodeTarget,
) -> BridgeResult<()> {
    let operation = admit_update_operation(&state)?;
    one_time_code::require_target_window(&target, window.label())?;
    if !window.is_visible().unwrap_or(false)
        || window.is_minimized().unwrap_or(true)
        || !window.is_focused().unwrap_or(false)
    {
        return Err(BridgeError::new(
            "window-not-visible",
            "One-time codes can only be copied from a visible focused window.",
        ));
    }
    let session = state.require_session_admitted(&operation).await?;
    let conversation = if window.label() == tray::MAIN
        || matches!(target, OneTimeCodeTarget::Notification { .. })
    {
        None
    } else {
        let source = tray::composer_conversation(window.label()).ok_or_else(window_error)?;
        effective_composer_conversation(
            &state,
            window.label(),
            &session,
            Some(&source.to_string()),
        )?
    };
    blocking(move || one_time_code::copy_and_mark(&session, &target, conversation)).await
}

#[tauri::command]
async fn mark_all_read(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> BridgeResult<String> {
    require_mark_all_read_window(
        window.label(),
        window.is_visible().unwrap_or(false),
        window.is_minimized().unwrap_or(true),
        window.is_focused().unwrap_or(false),
    )?;
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    blocking(move || session.mark_all_read()).await
}

#[tauri::command]
async fn list_contact_books(state: State<'_, AppState>) -> BridgeResult<Vec<serde_json::Value>> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    blocking(move || contacts::list_books(&session)).await
}

#[tauri::command]
async fn list_devices(state: State<'_, AppState>) -> BridgeResult<devices::DeviceRosterView> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    devices::list(&session).await
}

#[tauri::command]
async fn revoke_device(state: State<'_, AppState>, device_id: String) -> BridgeResult<()> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    connectors::refuse_connector_device(&session, &device_id).await?;
    let is_self = uuid::Uuid::from_str(device_id.trim()).ok()
        == uuid::Uuid::from_str(&session.binding.device_id).ok();
    let result = devices::revoke(&session, &device_id).await;
    if is_self
        && (matches!(&result, Ok(()))
            || matches!(&result, Err(err) if err.code == "invalid_bearer"))
    {
        diagnostics::wipe_on_device_removal(&*state.store).await;
    }
    result
}

#[tauri::command]
async fn rename_device(
    state: State<'_, AppState>,
    device_id: String,
    name: String,
) -> BridgeResult<()> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    devices::rename(&session, &device_id, &name).await
}

#[tauri::command]
async fn list_contacts_page(
    state: State<'_, AppState>,
    book_id: String,
    request: serde_json::Value,
) -> BridgeResult<serde_json::Value> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    blocking(move || contacts::list_contacts_page(&session, &book_id, &request)).await
}

#[tauri::command]
async fn list_contacts(
    state: State<'_, AppState>,
    book_id: String,
    query: Option<String>,
    offset: Option<u32>,
    sort: Option<serde_json::Value>,
) -> BridgeResult<Vec<serde_json::Value>> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    blocking(move || {
        contacts::list_contacts(&session, &book_id, query.as_deref(), offset, sort.as_ref())
    })
    .await
}

/// Display-only recipient discovery: phone numbers of matching contacts (addresses, not IDs).
#[tauri::command]
async fn search_contact_recipients(
    state: State<'_, AppState>,
    query: String,
    source_device_id: Option<String>,
) -> BridgeResult<Vec<serde_json::Value>> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    blocking(move || contacts::search_recipients(&session, &query, source_device_id.as_deref()))
        .await
}

/// Latches a contact projection repair; the live loop runs one fenced snapshot.
#[tauri::command]
async fn request_contact_repair(state: State<'_, AppState>) -> BridgeResult<serde_json::Value> {
    let operation = admit_update_operation(&state)?;
    let session = state.require_session_admitted(&operation).await?;
    blocking(move || contacts::request_repair(&session)).await
}

async fn new_composer(app: tauri::AppHandle, conversation: Option<String>) -> BridgeResult<()> {
    let operation = admit_update_operation(&app.state::<AppState>())?;
    let _window_permit = lifecycle::permit_window_creation(&app)?;
    let state = app.state::<AppState>();
    let (conversation, session) = match conversation {
        Some(id) => {
            let conv = ConversationId::from_str(&id).map_err(|_| {
                BridgeError::new("invalid-conversation", "The conversation ID is invalid.")
            })?;
            let sess = state.session_admitted(&operation).await.ok().flatten();
            (conv, sess)
        }
        None => {
            let session = state.require_session_admitted(&operation).await?;
            let conv = blocking({
                let session = session.clone();
                move || {
                    session
                        .client
                        .recipientless_compose_draft()
                        .map_err(core_error)
                }
            })
            .await?
            .conversation_id;
            (conv, Some(session))
        }
    };
    tray::open_composer(&app, conversation, session)?;
    Ok(())
}

/// Explicit user action only (main window or tray). `None` starts a new conversation draft.
#[tauri::command]
async fn open_composer(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    conversation_id: Option<String>,
) -> BridgeResult<()> {
    let _operation = admit_update_operation(&app.state::<AppState>())?;
    require_main(window.label())?;
    new_composer(app, conversation_id).await
}

/// Records up to 100 dismissals through the shared core policy and reports each target's outcome.
/// The phone applies them when it next synchronizes; this command never claims that its
/// Android notification-center item was already removed.
#[tauri::command]
async fn dismiss_notifications(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    targets: Vec<NotificationTarget>,
) -> BridgeResult<Vec<NotificationDismissResult>> {
    let operation = admit_update_operation(&state)?;
    require_main(window.label())?;
    let session = state.require_session_admitted(&operation).await?;
    let s = session.clone();
    let results =
        blocking(move || s.client.dismiss_notifications(targets).map_err(core_error)).await?;
    session.notify();
    Ok(results)
}

#[tauri::command]
async fn set_app_muted(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    source_device_id: String,
    package_name: String,
    app_name: String,
    muted: bool,
) -> BridgeResult<()> {
    let operation = admit_update_operation(&state)?;
    require_main(window.label())?;
    let session = state.require_session_admitted(&operation).await?;
    let s = session.clone();
    blocking(move || {
        s.client
            .set_app_muted(&source_device_id, &package_name, &app_name, muted)
            .map_err(core_error)
    })
    .await?;
    session.notify();
    Ok(())
}

#[tauri::command]
async fn set_conversation_pinned(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    conversation_id: String,
    pinned: bool,
) -> BridgeResult<()> {
    let operation = admit_update_operation(&state)?;
    require_main(window.label())?;
    let conversation_id = ConversationId::from_str(&conversation_id)
        .map_err(|_| BridgeError::new("invalid-request", "The conversation ID is invalid."))?;
    let session = state.require_session_admitted(&operation).await?;
    let writer = session.clone();
    blocking(move || writer.set_visible_conversation_pinned(conversation_id, pinned)).await?;
    session.notify();
    Ok(())
}

#[tauri::command]
async fn set_conversation_nickname(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    conversation_id: String,
    nickname: Option<String>,
) -> BridgeResult<()> {
    let operation = admit_update_operation(&state)?;
    require_main(window.label())?;
    let session = state.require_session_admitted(&operation).await?;
    blocking(move || session.set_conversation_nickname(&conversation_id, nickname)).await
}

#[tauri::command]
async fn request_sender_unblock(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    conversation_id: String,
) -> BridgeResult<()> {
    let operation = admit_update_operation(&state)?;
    require_main(window.label())?;
    let conversation_id = ConversationId::from_str(&conversation_id)
        .map_err(|_| BridgeError::new("invalid-request", "The conversation ID is invalid."))?;
    let session = state.require_session_admitted(&operation).await?;
    let client = session.client.clone();
    blocking(move || {
        client
            .request_sender_unblock(conversation_id)
            .map_err(core_error)
    })
    .await?;
    session.notify();
    Ok(())
}

#[tauri::command]
async fn set_conversation_folder(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    conversation_id: String,
    folder: String,
) -> BridgeResult<()> {
    let operation = admit_update_operation(&state)?;
    require_main(window.label())?;
    let conversation_id = ConversationId::from_str(&conversation_id)
        .map_err(|_| BridgeError::new("invalid-request", "The conversation ID is invalid."))?;
    let folder = parse_conversation_folder(&folder)?;
    let session = state.require_session_admitted(&operation).await?;
    let writer = session.clone();
    blocking(move || writer.set_visible_conversation_folder(conversation_id, folder)).await?;
    session.notify();
    Ok(())
}

fn parse_conversation_folder(value: &str) -> BridgeResult<ConversationFolder> {
    match value {
        "inbox" => Ok(ConversationFolder::Inbox),
        "archived" => Ok(ConversationFolder::Archived),
        "spam" => Ok(ConversationFolder::Spam),
        _ => Err(BridgeError::new(
            "invalid-request",
            "The conversation folder is invalid.",
        )),
    }
}

#[cfg(test)]
mod conversation_folder_tests;

#[tauri::command]
async fn set_conversation_tone(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    seed: String,
    palette_index: Option<u8>,
) -> BridgeResult<()> {
    let operation = admit_update_operation(&state)?;
    require_main(window.label())?;
    let session = state.require_session_admitted(&operation).await?;
    let client = session.client.clone();
    blocking(move || {
        client
            .set_conversation_tone(&seed, palette_index)
            .map_err(core_error)
    })
    .await?;
    session.notify();
    Ok(())
}

#[tauri::command]
async fn mark_notifications_seen(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    targets: Vec<NotificationTarget>,
) -> BridgeResult<()> {
    let operation = admit_update_operation(&state)?;
    require_main(window.label())?;
    let session = state.require_session_admitted(&operation).await?;
    blocking(move || {
        session
            .client
            .mark_notifications_seen(targets)
            .map_err(core_error)
    })
    .await?;
    Ok(())
}

#[tauri::command]
async fn set_notification_preferences(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    preferences: NotificationPreferences,
) -> BridgeResult<()> {
    let operation = admit_update_operation(&state)?;
    require_main(window.label())?;
    let session = state.require_session_admitted(&operation).await?;
    let client = session.client.clone();
    blocking(move || {
        client
            .set_notification_preferences(preferences)
            .map_err(core_error)
    })
    .await?;
    state.notification_activation.invalidate_quick_reply();
    session.notify();
    (state.notifier)();
    Ok(())
}

/// Main-window context is a routing hint for native banner suppression. Composer windows never
/// overwrite it, and focus is checked by the native backend before any future banner post.
#[tauri::command]
fn set_notification_context(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    view: NotificationView,
    conversation_id: Option<String>,
) -> BridgeResult<()> {
    let _operation = admit_update_operation(&state)?;
    require_main(window.label())?;
    state.notifications.set_context(view, conversation_id);
    if let Some(conversation_id) = state.notifications.viewed_conversation() {
        heads_runtime::conversation_viewed(window.app_handle(), &conversation_id);
    }
    Ok(())
}

/// Reads OS notification authorization and posts a fixed, content-free test banner unless the OS
/// reports Peppy as blocked.
#[tauri::command]
async fn request_notification_permission(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
) -> BridgeResult<notification_permission::NotificationCheck> {
    // Admit then release at once: the guard must not be held across the up-to-60s OS prompt.
    drop(admit_update_operation(&app.state::<AppState>())?);
    require_main(window.label())?;
    blocking(move || Ok(notification_permission::check(&app))).await
}

/// Opens Peppy's page in the OS notification settings. Main window only.
#[tauri::command]
fn open_notification_settings(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
) -> BridgeResult<()> {
    let _operation = admit_update_operation(&app.state::<AppState>())?;
    require_main(window.label())?;
    let url = notification_permission::current_settings_url(&app).ok_or_else(|| {
        BridgeError::new(
            "unsupported",
            "Notification settings are unavailable on this platform.",
        )
    })?;
    app.opener()
        .open_url(url, None::<String>)
        .map_err(|_| BridgeError::new("open-failed", "Could not open notification settings."))
}

/// OS registration is authoritative. This command is main-window-only and no
/// registration is attempted during setup or tests.
#[tauri::command]
fn get_notification_sound(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> BridgeResult<bool> {
    let _operation = admit_update_operation(&state)?;
    require_main(window.label())?;
    Ok(state.notifications.sound_enabled())
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct NotificationPersistenceSettings {
    seconds: Option<u16>,
    supported: bool,
    platform: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    macos_style: Option<notification_permission::MacosStyle>,
}

#[tauri::command]
async fn get_notification_persistence(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> BridgeResult<NotificationPersistenceSettings> {
    let _operation = admit_update_operation(&state)?;
    require_main(window.label())?;
    let persistence = state.notifications.persistence();
    #[cfg(target_os = "macos")]
    let macos_style =
        Some(blocking(|| Ok(notification_permission::macos::persistence_style())).await?);
    #[cfg(not(target_os = "macos"))]
    let macos_style = None;
    Ok(NotificationPersistenceSettings {
        seconds: persistence.seconds,
        supported: notification_persistence::settings_supported(),
        platform: notification_persistence::platform(),
        macos_style,
    })
}

#[tauri::command]
async fn set_notification_persistence(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    value: notification_persistence::NotificationPersistence,
) -> BridgeResult<()> {
    let _operation = admit_update_operation(&state)?;
    require_main(window.label())?;
    let settings = state.notifications.clone();
    blocking(move || settings.set_persistence(value)).await
}

#[tauri::command]
async fn set_notification_sound(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    enabled: bool,
) -> BridgeResult<()> {
    let _operation = admit_update_operation(&state)?;
    require_main(window.label())?;
    let settings = state.notifications.clone();
    blocking(move || settings.set_sound_enabled(enabled)).await
}

/// Explicit user action only. Native head rendering failure leaves the normal
/// composer reachable; this command owns that fallback to prevent duplicate UI.
#[tauri::command]
async fn popout_conversation(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    conversation_id: String,
) -> BridgeResult<heads_runtime::PopoutResult> {
    let operation = admit_update_operation(&state)?;
    require_main(window.label())?;
    let _window_permit = lifecycle::permit_window_creation(&app)?;
    let conversation = ConversationId::from_str(&conversation_id)
        .map_err(|_| BridgeError::new("invalid-conversation", "The conversation ID is invalid."))?;
    let _ = state.require_session_admitted(&operation).await?;
    heads_runtime::popout(&app, conversation).await
}

#[tauri::command]
async fn hide_head(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    conversation_id: String,
) -> BridgeResult<()> {
    let _operation = admit_update_operation(&app.state::<AppState>())?;
    require_main(window.label())?;
    let _conversation = ConversationId::from_str(&conversation_id)
        .map_err(|_| BridgeError::new("invalid-conversation", "The conversation ID is invalid."))?;
    heads_runtime::dismiss(&app, &conversation_id).await
}

#[tauri::command]
fn acknowledge_lifecycle(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    id: String,
    ok: bool,
    reason: Option<String>,
) -> BridgeResult<()> {
    lifecycle::acknowledge(&app, window.label(), &id, ok, reason.as_deref())
}

#[tauri::command]
fn close_composer(window: tauri::WebviewWindow) -> BridgeResult<()> {
    if tray::composer_conversation(window.label()).is_none() {
        return Err(BridgeError::new(
            "composer-context",
            "This command is only available in a composer window.",
        ));
    }
    if let Some(state) = window.app_handle().try_state::<AppState>() {
        state.purge_staged_composer_snapshot(window.label());
    }
    let action = if heads_runtime::is_panel(window.app_handle(), window.label()) {
        lifecycle::Action::Collapse
    } else {
        lifecycle::Action::Close
    };
    lifecycle::request_window(window.app_handle(), window.label(), action)
}

/// Synchronous so Win32 calls run on the UI thread in invoke order.
#[tauri::command]
fn set_maximize_button_region(
    window: tauri::WebviewWindow,
    region: Option<snap_layout::MaximizeButtonRegion>,
) -> BridgeResult<()> {
    if window.label() != tray::MAIN {
        return Ok(());
    }
    snap_layout::set_region(window, region)
}

/// Closes (rather than collapses) the floating conversation associated with
/// this composer window. The label is the authority for both conversation and
/// panel ownership; callers never supply an ID.
#[tauri::command]
async fn close_head_panel(window: tauri::WebviewWindow, app: tauri::AppHandle) -> BridgeResult<()> {
    let _operation = admit_update_operation(&app.state::<AppState>())?;
    let conversation = tray::composer_conversation(window.label()).ok_or_else(|| {
        BridgeError::new(
            "composer-context",
            "This command is only available in a composer window.",
        )
    })?;
    if !heads_runtime::is_panel(&app, window.label()) {
        return Err(BridgeError::new(
            "composer-context",
            "This command is only available in a floating conversation panel.",
        ));
    }
    let generation = heads_runtime::head_generation(&app, &conversation.to_string())?;
    let _window_permit = lifecycle::permit_window_creation(&app)?;
    app.state::<AppState>()
        .purge_staged_composer_snapshot(window.label());
    lifecycle::request_window_and_wait(&app, window.label(), lifecycle::Action::Close).await?;
    heads_runtime::dismiss_generation(&app, &conversation.to_string(), generation).await
}

#[tauri::command]
fn update_status(state: State<'_, AppState>) -> updates::types::UpdateStatus {
    state.updates.status()
}

#[tauri::command]
async fn check_for_updates(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> BridgeResult<updates::types::UpdateStatus> {
    require_main(window.label())?;
    #[cfg(feature = "self-update")]
    return state.updates.check(&app).await;
    #[cfg(not(feature = "self-update"))]
    {
        let _ = app;
        Ok(state.updates.status())
    }
}

#[tauri::command]
fn set_automatic_updates(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    enabled: bool,
) -> BridgeResult<updates::types::UpdateStatus> {
    require_main(window.label())?;
    state.updates.set_automatic(enabled)
}

#[tauri::command]
fn defer_update(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> BridgeResult<updates::types::UpdateStatus> {
    require_main(window.label())?;
    state.updates.defer()
}

#[tauri::command]
fn report_update_activity(window: tauri::WebviewWindow, state: State<'_, AppState>, active: bool) {
    state.updates.report_activity(window.label(), active);
}

#[tauri::command]
async fn restart_for_update(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> BridgeResult<updates::types::UpdateStatus> {
    require_main(window.label())?;
    #[cfg(not(feature = "self-update"))]
    {
        let _ = app;
        return Ok(state.updates.status());
    }
    #[cfg(feature = "self-update")]
    {
        if state.updates.status().distribution == distribution::Distribution::AppStore {
            return Ok(state.updates.status());
        }
        if let Some(version) = state.updates.installed_pending() {
            state.updates.clear_attempted()?;
            let never = restart_into_installed(
                &app,
                &state,
                &version,
                restart_in_background(main_window_visible(&app)),
                true,
            )
            .await?;
            match never {}
        }
        install_staged_update(&app, &state, updates::install::InstallIntent::User).await
    }
}

#[cfg(feature = "self-update")]
fn record_install_attempt_or_cleanup(
    updates: &updates::UpdateManager,
    root: &std::path::Path,
    record_attempt: impl FnOnce() -> BridgeResult<()>,
    emit: impl FnOnce(),
) -> BridgeResult<()> {
    if let Err(error) = record_attempt() {
        updates::install::clear_restart_marker(root);
        updates.install_failed("Could not record the update installation.");
        emit();
        return Err(error);
    }
    Ok(())
}

#[cfg(feature = "self-update")]
async fn install_staged_update(
    app: &tauri::AppHandle,
    state: &AppState,
    intent: updates::install::InstallIntent,
) -> BridgeResult<updates::types::UpdateStatus> {
    // Check the staged payload before entering lifecycle exclusion, so a refusal never exits with an unchecked payload.
    let status = state.updates.status();
    if !status.can_restart {
        return Err(BridgeError::new(
            "update-not-ready",
            "No verified update is ready to restart.",
        ));
    }
    let Some(staged) = state.updates.staged() else {
        return Err(BridgeError::new(
            "update-not-ready",
            "No verified update payload is staged.",
        ));
    };
    if let Err(error) = updates::install::preflight(&status.package_kind, intent) {
        if error.code == "update-authorization-required" {
            state.updates.set_authorization_required();
            state.updates.emit(app);
        }
        return Err(error);
    }
    let bytes = state.updates.verify_staged(&staged)?;
    let permit =
        lifecycle::prepare_update(app, intent == updates::install::InstallIntent::User).await?;
    state.updates.set_installing(&staged.update.version)?;
    state.updates.emit(app);
    if !sync::drain_all(std::time::Duration::from_secs(30)).await {
        // Keep the reservation until every active and retired supervisor has completed.
        // Releasing it earlier would permit a new session while old storage work remains live.
        let app = app.clone();
        tauri::async_runtime::spawn(wait_for_background_work(
            app,
            permit,
            "Waiting for background work before restarting the update.",
            "Background work finished. Restart the verified update when ready.",
        ));
        return Err(BridgeError::new(
            "update-busy",
            "Peppy is still finishing background work.",
        ));
    }
    if let Err(error) = updates::install::write_restart_marker(
        &state.root,
        &staged.update.version,
        restart_in_background(main_window_visible(app)),
    ) {
        state
            .updates
            .install_failed("Could not record the update restart state.");
        state.updates.emit(app);
        return Err(error);
    }
    record_install_attempt_or_cleanup(
        &state.updates,
        &state.root,
        || state.updates.record_install_attempt(&staged.update.version),
        || state.updates.emit(app),
    )?;
    let install_guard = permit.commit();
    #[cfg(target_os = "linux")]
    if matches!(status.package_kind.as_str(), "deb" | "rpm") {
        return install_linux_system_package(app, state, staged, install_guard, intent).await;
    }
    // `install` verifies the bytes again. On Windows it exits only after the updater launches;
    // on other supported bundles it replaces the payload before the immediate relaunch.
    if staged.update.install(bytes).is_err() {
        updates::install::clear_restart_marker(&state.root);
        state
            .updates
            .install_failed("Could not install the verified update.");
        state.updates.emit(app);
        return Err(BridgeError::new(
            "update-install",
            "Could not install the verified update.",
        ));
    }
    // Do not release the update reservation or tell windows that draft editing is safe until the
    // installer has completed its recoverable work. A failed installation drops `install_guard`,
    // which restores the captured UI and admission gates.
    install_guard.finish();
    state.allow_exit.store(true, Ordering::Release);
    app.restart();
}

#[cfg(feature = "self-update")]
async fn wait_for_background_work(
    app: tauri::AppHandle,
    permit: lifecycle::UpdatePermit,
    waiting_message: &'static str,
    final_message: &'static str,
) {
    let state = app.state::<AppState>();
    loop {
        state.updates.set_installing_message(waiting_message);
        state.updates.emit(&app);
        if sync::drain_all(std::time::Duration::from_secs(30)).await {
            state.updates.install_failed(final_message);
            state.updates.emit(&app);
            drop(permit);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    }
}

#[cfg(all(feature = "self-update", target_os = "linux"))]
async fn install_linux_system_package(
    app: &tauri::AppHandle,
    state: &AppState,
    staged: updates::StagedUpdate,
    install_guard: lifecycle::UpdateInstallGuard,
    intent: updates::install::InstallIntent,
) -> BridgeResult<updates::types::UpdateStatus> {
    use update_linux::{InstallOutcome, LinuxPackageInstaller, ZbusPackageKit};

    let expected_version = staged.update.version.clone();
    let backend = match ZbusPackageKit::connect().await {
        Ok(backend) => backend,
        Err(_) => {
            updates::install::clear_restart_marker(&state.root);
            state
                .updates
                .install_failed("PackageKit is unavailable on this Linux installation.");
            state.updates.emit(app);
            return Err(BridgeError::new(
                "update-packagekit",
                "PackageKit is unavailable on this Linux installation.",
            ));
        }
    };
    let installer = LinuxPackageInstaller::new(backend);
    match installer
        .install_verified(
            &staged.path,
            &expected_version,
            intent == updates::install::InstallIntent::User,
        )
        .await
    {
        InstallOutcome::Success { .. } => {
            if let Err(error) = state.updates.finish_external_update(&expected_version) {
                updates::install::clear_restart_marker(&state.root);
                state
                    .updates
                    .install_failed("Could not finalize the installed system update.");
                state.updates.emit(app);
                return Err(error);
            }
            install_guard.finish();
            state.allow_exit.store(true, Ordering::Release);
            app.restart();
        }
        InstallOutcome::CompletionUnknown { message: _ } => {
            let reconcile_app = app.clone();
            tauri::async_runtime::spawn(async move {
                // Keep this installer (and its private PackageKit transaction identity) alive.
                // Installed-version metadata alone cannot release the lifecycle fence.
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                    match installer.reconcile_pending(&expected_version).await {
                        Some(InstallOutcome::Success { .. }) => {
                            let state = reconcile_app.state::<AppState>();
                            if state
                                .updates
                                .finish_external_update(&expected_version)
                                .is_err()
                            {
                                updates::install::clear_restart_marker(&state.root);
                                state.updates.install_failed(
                                    "Could not finalize the installed system update.",
                                );
                                state.updates.emit(&reconcile_app);
                            } else {
                                install_guard.finish();
                                state.allow_exit.store(true, Ordering::Release);
                                reconcile_app.restart();
                            }
                            break;
                        }
                        Some(InstallOutcome::CompletionUnknown { .. }) | None => continue,
                        Some(outcome) => {
                            let state = reconcile_app.state::<AppState>();
                            updates::install::clear_restart_marker(&state.root);
                            state.updates.install_failed(&packagekit_message(outcome));
                            state.updates.emit(&reconcile_app);
                            break;
                        }
                    }
                }
            });
            // The lifecycle guard and manager installation claim both remain held
            // until this exact PackageKit transaction reaches a typed terminal state.
            state.updates.emit(app);
            Err(BridgeError::new(
                "update-packagekit-pending",
                "PackageKit completion is still being verified.",
            ))
        }
        outcome => {
            updates::install::clear_restart_marker(&state.root);
            if matches!(outcome, InstallOutcome::AuthorizationRequired) {
                state.updates.set_authorization_required();
                state.updates.emit(app);
                return Err(BridgeError::new(
                    "update-packagekit",
                    "PackageKit authorization is required.",
                ));
            }
            let message = packagekit_message(outcome);
            state.updates.install_failed(&message);
            state.updates.emit(app);
            Err(BridgeError::new("update-packagekit", message))
        }
    }
}

#[cfg(all(feature = "self-update", target_os = "linux"))]
fn packagekit_message(outcome: update_linux::InstallOutcome) -> String {
    use update_linux::InstallOutcome;

    match outcome {
        InstallOutcome::Unsupported { message } | InstallOutcome::Failed { message } => message,
        InstallOutcome::AuthorizationRequired => "PackageKit authorization is required.".into(),
        InstallOutcome::Cancelled => "PackageKit authorization was cancelled.".into(),
        InstallOutcome::Locked => "PackageKit is busy with another transaction.".into(),
        InstallOutcome::CompletionUnknown { message } => message,
        InstallOutcome::SettledUnknown { message } => message,
        InstallOutcome::Success { .. } => "PackageKit completed unexpectedly.".into(),
    }
}

#[cfg(feature = "self-update")]
async fn restart_into_installed(
    app: &tauri::AppHandle,
    state: &AppState,
    version: &str,
    background: bool,
    wait_foroperations: bool,
) -> BridgeResult<std::convert::Infallible> {
    let permit = lifecycle::prepare_update(app, wait_foroperations).await?;
    state.updates.set_restarting_installed(version)?;
    state.updates.emit(app);
    if !sync::drain_all(std::time::Duration::from_secs(30)).await {
        let app = app.clone();
        tauri::async_runtime::spawn(wait_for_background_work(
            app,
            permit,
            "Waiting for background work before restarting the installed update.",
            "Background work finished. Restart the installed update when ready.",
        ));
        return Err(BridgeError::new(
            "update-busy",
            "Peppy is still finishing background work.",
        ));
    }
    if let Err(error) = updates::install::write_restart_marker(&state.root, version, background) {
        state
            .updates
            .install_failed("Could not record the update restart state.");
        state.updates.emit(app);
        return Err(error);
    }
    let guard = permit.commit();
    if let Err(error) = state.updates.finish_external_update(version) {
        updates::install::clear_restart_marker(&state.root);
        state
            .updates
            .install_failed("Could not finalize the installed update.");
        state.updates.emit(app);
        return Err(error);
    }
    guard.finish();
    state.allow_exit.store(true, Ordering::Release);
    app.restart();
}

#[cfg(all(feature = "self-update", target_os = "linux"))]
async fn restart_after_external_package_update(
    app: &tauri::AppHandle,
    state: &AppState,
) -> BridgeResult<()> {
    use update_linux::{LinuxPackageInstaller, ZbusPackageKit};

    let backend = ZbusPackageKit::connect()
        .await
        .map_err(|_| BridgeError::new("update-packagekit", "PackageKit is unavailable."))?;
    let installer = LinuxPackageInstaller::new(backend);
    let Some(installed) = installer.installed_version().await else {
        return Ok(());
    };
    if !installer.daemon_is_idle().await || !state.updates.should_restart_external(app, &installed)
    {
        return Ok(());
    }
    restart_into_installed(
        app,
        state,
        &installed,
        restart_in_background(main_window_visible(app)),
        false,
    )
    .await
    .map(|never| match never {})
}

fn activate_main(app: &tauri::AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tray::show_main(&app);
        #[cfg(target_os = "macos")]
        #[cfg(feature = "self-update")]
        if let Some(state) = app.try_state::<AppState>() {
            let current_version = state.updates.status().current_version;
            if let updates::installed::Installed::Differs(version) = updates::installed::compare(
                &current_version,
                updates::installed::running_bundle_version(&app).as_deref(),
            ) {
                if state.updates.note_installed(&version) {
                    state.updates.emit(&app);
                }
                if state.updates.activation_should_restart(&version) {
                    match restart_into_installed(&app, &state, &version, false, false).await {
                        Ok(never) => match never {},
                        Err(error) => {
                            eprintln!("peppy: installed-update restart failed: {}", error.code)
                        }
                    }
                }
            }
        }
    });
}

#[cfg(feature = "self-update")]
fn main_window_visible(app: &tauri::AppHandle) -> bool {
    app.get_webview_window(tray::MAIN)
        .and_then(|window| window.is_visible().ok())
        // An unavailable visibility query must not turn a foreground restart
        // into a hidden launch.
        .unwrap_or(true)
}

#[cfg(any(feature = "self-update", test))]
fn restart_in_background(main_visible: bool) -> bool {
    !main_visible
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let builder = tauri::Builder::default()
        .register_asynchronous_uri_scheme_protocol("peppy-media", |context, request, responder| {
            let app = context.app_handle().clone();
            let label = context.webview_label().to_owned();
            let state = app.state::<AppState>();
            let Some(admission) = state.media_read_budget.try_acquire() else {
                responder.respond(
                    tauri::http::Response::builder()
                        .status(503)
                        .header(tauri::http::header::RETRY_AFTER, "1")
                        .header(tauri::http::header::CACHE_CONTROL, "no-store")
                        .body(Vec::new())
                        .unwrap(),
                );
                return;
            };
            std::thread::spawn(move || {
                responder.respond(media_protocol_response(app, label, request, admission))
            });
        })
        .on_page_load(|webview, payload| {
            if payload.event() != tauri::webview::PageLoadEvent::Finished {
                return;
            }
            if webview.label() != tray::MAIN
                && tray::composer_conversation(webview.label()).is_none()
                && media_viewer_conversation(webview.label()).is_none()
            {
                return;
            }
            let head_panel = payload
                .url()
                .query_pairs()
                .any(|(key, value)| key == "head" && value == "1");
            window_chrome::sync_webview(webview, head_panel);
            window_chrome::page_loaded(webview);
        })
        .plugin(
            tauri::plugin::Builder::<tauri::Wry, ()>::new("external-navigation-deny")
                .on_navigation(|webview, url| {
                    allows_app_navigation(url, webview.app_handle().config().build.dev_url.as_ref())
                })
                .build(),
        )
        // Must precede setup: a second manual launch activates the resident
        // main window before it can open another database/session.
        .plugin(tauri_plugin_single_instance::init(|app, args, _| {
            if !startup::background_requested(args) {
                activate_main(app);
            }
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init());
    #[cfg(not(target_os = "linux"))]
    let builder = builder.plugin(tauri_plugin_autostart::init(
        tauri_plugin_autostart::MacosLauncher::LaunchAgent,
        Some(vec![startup::LOGIN_ARGUMENT]),
    ));
    #[cfg(feature = "self-update")]
    let builder = if distribution::Distribution::detect() == distribution::Distribution::Direct {
        builder.plugin(tauri_plugin_updater::Builder::new().build())
    } else {
        builder
    };
    let builder = builder
        .setup(|app| {
            let root = app
                .path()
                .app_data_dir()
                .map_err(|_| "native app data unavailable")?;
            std::fs::create_dir_all(&root).map_err(|_| "could not create native app data")?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))
                    .map_err(|_| "could not protect native app data")?;
            }
            live_typing::install_events(app.handle());
            diagnostics::install(app.handle());
            let revocation_handle = app.handle().clone();
            // Repeated state notifications for one revoked session must not erase new logs.
            let last_revoked = Arc::new(tokio::sync::Mutex::new(std::sync::Weak::<Session>::new()));
            app.listen(STATE_EVENT, move |_| {
                let handle = revocation_handle.clone();
                let last_revoked = last_revoked.clone();
                tauri::async_runtime::spawn(async move {
                    let Some(state) = handle.try_state::<AppState>() else {
                        return;
                    };
                    let mut previous = last_revoked.lock().await;
                    let Some(session) = state.session.lock().await.clone() else {
                        return;
                    };
                    if !previous.ptr_eq(&Arc::downgrade(&session))
                        && session
                            .status
                            .lock()
                            .unwrap_or_else(|poison| poison.into_inner())
                            .revoked
                    {
                        diagnostics::wipe_on_device_removal(&*state.store).await;
                        *previous = Arc::downgrade(&session);
                    }
                });
            });
            notification_icon::recover_at_startup(app.handle());
            let handle = app.handle().clone();
            // State hints only; no payload, no focus or window changes.
            let notifier: Notifier = Arc::new(move || {
                let _ = handle.emit(STATE_EVENT, ());
                let _ = handle.emit_to(tray::MAIN, notification_activation::EVENT, ());
                if let Some(state) = handle.try_state::<AppState>() {
                    state.notification_activation.wake();
                }
            });
            let secure_store = KeyringStore::new(app.config().identifier.clone());
            #[cfg(target_os = "macos")]
            app.manage(AppState::new(
                root.clone(),
                Arc::new(BundledStore::new(secure_store, root.join("secrets.lock"))),
                notifier.clone(),
            ));
            #[cfg(not(target_os = "macos"))]
            app.manage(AppState::new(
                root.clone(),
                Arc::new(secure_store),
                notifier,
            ));
            window_placement::install(app.handle(), &root);
            notification_activation::install(app.handle());
            if let Some(main) = app.get_webview_window(tray::MAIN) {
                window_placement::restore_initial(&main);
            }
            let state = app.state::<AppState>();
            state.plugins.bind_app(app.handle().clone());
            let handle = app.handle().clone();
            // Tauri emit takes internal locks and can invoke native listeners synchronously.
            // Keep it off the decoder recovery callback, which holds the core Store lock.
            let (progress_tx, progress_rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                while let Ok(progress) = progress_rx.recv() {
                    let _ = handle.emit(launch_progress::EVENT, progress);
                }
            });
            state.launch_progress.set_emitter(Arc::new(move |progress| {
                let _ = progress_tx.send(progress);
            }));
            // Install the locked tray before anything can read protected storage.
            let installed = tray::install(
                app.handle(),
                |app| {
                    let app = app.clone();
                    tauri::async_runtime::spawn(async move {
                        if new_composer(app.clone(), None).await.is_err() {
                            tray::show_main(&app);
                        }
                    });
                },
                tray_mark_all_read::trigger,
                heads_runtime::open_recent_from_tray,
                |app| {
                    #[cfg(not(feature = "self-update"))]
                    {
                        tray::show_main(app);
                        return;
                    }
                    #[cfg(feature = "self-update")]
                    {
                        if app.state::<AppState>().app_locked.load(Ordering::Acquire) {
                            tray::show_main(app);
                            return;
                        }
                        let app = app.clone();
                        tauri::async_runtime::spawn(async move {
                            let state = app.state::<AppState>();
                            let installed = state.updates.installed_pending();
                            let result = if let Some(version) = installed.as_deref() {
                                match state.updates.clear_attempted() {
                                    Ok(()) => restart_into_installed(
                                        &app,
                                        &state,
                                        version,
                                        restart_in_background(main_window_visible(&app)),
                                        true,
                                    )
                                    .await
                                    .map(|never| match never {}),
                                    Err(error) => Err(error),
                                }
                            } else {
                                install_staged_update(
                                    &app,
                                    &state,
                                    updates::install::InstallIntent::User,
                                )
                                .await
                                .map(|_| ())
                            };
                            if let Err(error) = result {
                                tray::show_main(&app);
                                if installed.is_none() || error.code != "update-busy" {
                                    dialogs::inform(
                                        &app,
                                        "Could not restart for update",
                                        &error.message,
                                    );
                                }
                            }
                        });
                    }
                },
                |app| {
                    if let Err(error) = lifecycle::request_quit(app) {
                        tray::show_main(app);
                        dialogs::inform(app, "Could not quit Peppy", &error.message);
                    }
                },
            );
            TRAY_ACTIVE.store(installed, Ordering::Relaxed);
            if installed {
                tray_badge::apply_initial_locked(app.handle());
            }
            if installed || cfg!(windows) {
                tray_badge::install(app.handle());
            }
            start_app_lock_check(app.handle().clone());
            state
                .updates
                .initialize(app.handle(), &root)
                .map_err(|error| error.message)?;
            #[cfg(feature = "self-update")]
            let restart_marker = updates::install::confirm_restart_marker(
                &root,
                &state.updates.status().current_version,
            );
            #[cfg(not(feature = "self-update"))]
            let restart_marker = None;
            app.manage(hosted::HostedState::default());
            diagnostics::start_background_worker(app.handle().clone());
            purchases::start(app.handle().clone());
            #[cfg(feature = "self-update")]
            if updates::should_start_update_loops(distribution::Distribution::detect()) {
                let updates = state.updates.clone();
                let update_handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(updates::STARTUP_DELAY_SECS))
                        .await;
                    loop {
                        if updates.check_due() {
                            let _ = updates.check_automatic(&update_handle).await;
                        }
                        tokio::time::sleep(updates.next_check_delay()).await;
                    }
                });
                let updates = state.updates.clone();
                let update_handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    loop {
                        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                        let state = update_handle.state::<AppState>();
                        if updates.should_auto_restart(&update_handle) {
                            let _ = install_staged_update(
                                &update_handle,
                                &state,
                                updates::install::InstallIntent::Automatic,
                            )
                            .await;
                        }
                    }
                });
                #[cfg(target_os = "linux")]
                {
                    let status = state.updates.status();
                    if status.channel != updates::types::UpdateChannel::Disabled
                        && matches!(status.package_kind.as_str(), "deb" | "rpm")
                    {
                        let update_handle = app.handle().clone();
                        tauri::async_runtime::spawn(async move {
                            loop {
                                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                                let state = update_handle.state::<AppState>();
                                let _ =
                                    restart_after_external_package_update(&update_handle, &state)
                                        .await;
                            }
                        });
                    }
                }
            }
            #[cfg(all(feature = "self-update", target_os = "macos"))]
            {
                let update_handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    let mut poll = updates::installed::StablePoll::default();
                    loop {
                        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                        let state = update_handle.state::<AppState>();
                        let current_version = state.updates.status().current_version;
                        let installed = updates::installed::compare(
                            &current_version,
                            updates::installed::running_bundle_version(&update_handle).as_deref(),
                        );
                        let Some(version) = poll.observe(installed) else {
                            continue;
                        };
                        if state.updates.note_installed(&version) {
                            state.updates.emit(&update_handle);
                        }
                        if state.updates.should_auto_restart_installed(&update_handle) {
                            match restart_into_installed(
                                &update_handle,
                                &state,
                                &version,
                                restart_in_background(main_window_visible(&update_handle)),
                                false,
                            )
                            .await
                            {
                                Err(error) => eprintln!(
                                    "peppy: installed-update restart failed: {}",
                                    error.code
                                ),
                                Ok(never) => match never {},
                            }
                        }
                    }
                });
            }
            // The state hint is emitted after normal live applies and snapshot work alike. Core's
            // queue contains only live first-insert candidates, so this native drain cannot turn
            // history/snapshot replay into banners.
            let banner_handle = app.handle().clone();
            app.listen(STATE_EVENT, move |_| {
                let settings = banner_handle.state::<AppState>().notifications.clone();
                if !settings.request_banner_drain() {
                    return;
                }
                let handle = banner_handle.clone();
                tauri::async_runtime::spawn(async move {
                    loop {
                        let state = handle.state::<AppState>();
                        if state.app_lock_checking.load(Ordering::Acquire)
                            || !state.app_lock_storage_available.load(Ordering::Acquire)
                        {
                            if !settings.finish_banner_drain() {
                                break;
                            }
                            continue;
                        }
                        let more = match admit_update_operation(&state) {
                            Ok(operation) => match state.session_admitted(&operation).await {
                                Ok(Some(session)) => {
                                    let drain_handle = handle.clone();
                                    let settings = settings.clone();
                                    blocking(move || {
                                        notifications::drain_banner_candidates(
                                            &drain_handle,
                                            &session,
                                            &settings,
                                        )
                                    })
                                    .await
                                }
                                _ => Ok(false),
                            },
                            Err(_) => Ok(false),
                        };
                        // `true` means this bounded drain acknowledged candidates and more remain.
                        if let Err(error) = &more {
                            eprintln!("peppy: notification banner drain failed: {}", error.code);
                        }
                        if matches!(more, Ok(true)) {
                            let _ = handle.emit(STATE_EVENT, ());
                        }
                        if !settings.finish_banner_drain() {
                            break;
                        }
                    }
                });
            });
            let _ = tray::set_update_status(app.handle(), &state.updates.status());
            let tray_handle = app.handle().clone();
            app.listen(updates::STATE_EVENT, move |_| {
                let state = tray_handle.state::<AppState>();
                let _ = tray::set_update_status(&tray_handle, &state.updates.status());
            });
            heads_runtime::install(app.handle()).map_err(|e| e.message)?;
            let config = state.config().map_err(|error| error.message)?;
            let arguments = std::env::args().collect::<Vec<_>>();
            let background_requested = startup::background_requested(arguments.clone());
            #[cfg(target_os = "linux")]
            let legacy_registration = false;
            #[cfg(not(target_os = "linux"))]
            let legacy_registration = app.autolaunch().is_enabled().unwrap_or(false);
            let legacy_background_login =
                startup::legacy_background_is_login(legacy_registration, background_requested);
            let login_launch = startup::login_requested(arguments.clone())
                || startup::login_launch().unwrap_or(false);
            let login_launch = login_launch || legacy_background_login;
            login_item::migrate_startup_registration(app.handle());
            if startup::hide_initial_main(
                startup::initial_background(
                    restart_marker,
                    config.open_in_background,
                    login_launch,
                    background_requested && !legacy_background_login,
                ),
                installed,
            ) {
                startup::background_main(app.handle()).map_err(|e| e.message)?;
            } else {
                tray::show_main(app.handle());
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            window_placement::window_event(window, event);
            let draft_sync_backgrounded = matches!(
                event,
                WindowEvent::Focused(false) | WindowEvent::CloseRequested { .. }
            ) && (window.label() == tray::MAIN
                || tray::composer_conversation(window.label()).is_some());
            if draft_sync_backgrounded {
                let app = window.app_handle().clone();
                tauri::async_runtime::spawn(async move {
                    let state = app.state::<AppState>();
                    if let Some(session) = state.uncancelled_session().await {
                        sync::wake_draft_sync_if_pending(session).await;
                    }
                });
            }
            if matches!(event, WindowEvent::Focused(true)) && window.label() == tray::MAIN {
                let viewed = window
                    .app_handle()
                    .try_state::<AppState>()
                    .and_then(|state| state.notifications.viewed_conversation());
                if let Some(conversation_id) = viewed {
                    heads_runtime::conversation_viewed(window.app_handle(), &conversation_id);
                }
            }
            if matches!(event, WindowEvent::Destroyed) {
                window_chrome::forget_material(window.label());
                if let Some(state) = window.app_handle().try_state::<AppState>() {
                    state.purge_staged_composer_snapshot(window.label());
                    if let Ok(mut scopes) = state.composer_scopes.lock() {
                        scopes.remove(window.label());
                    }
                    if tray::composer_conversation(window.label()).is_some() {
                        close_media_viewers_for_parent(window.app_handle(), window.label());
                    }
                    if media_viewer_conversation(window.label()).is_some() {
                        if let Ok(mut viewers) = state.media_viewers.lock() {
                            viewers.remove(window.label());
                        }
                    }
                    let released = take_window_media_capabilities(&state, window.label());
                    if !released.is_empty() {
                        let app = window.app_handle().clone();
                        tauri::async_runtime::spawn(async move {
                            release_media_capabilities(&app.state::<AppState>(), released).await;
                        });
                    }
                }
            }
            heads_runtime::panel_window_event(window, event);
            if matches!(
                event,
                WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. }
            ) && (window.label() == tray::MAIN
                || tray::composer_conversation(window.label()).is_some()
                || media_viewer_conversation(window.label()).is_some())
            {
                if let Some(webview_window) = window.app_handle().get_webview_window(window.label())
                {
                    window_chrome::sync_webview_window(
                        &webview_window,
                        heads_runtime::is_panel(window.app_handle(), window.label()),
                    );
                }
            }
            if let WindowEvent::CloseRequested { api, .. } = event {
                let is_main = window.label() == tray::MAIN;
                if is_main || tray::composer_conversation(window.label()).is_some() {
                    api.prevent_close();
                    if is_main {
                        window_placement::flush(window.app_handle());
                    } else if let Some(state) = window.app_handle().try_state::<AppState>() {
                        state.purge_staged_composer_snapshot(window.label());
                    }
                    let operation = lifecycle::close_operation(
                        is_main,
                        TRAY_ACTIVE.load(Ordering::Relaxed),
                        heads_runtime::is_panel(window.app_handle(), window.label()),
                    );
                    match operation {
                        lifecycle::Operation::Window(action) => {
                            if let Err(error) = lifecycle::request_window(
                                window.app_handle(),
                                window.label(),
                                action,
                            ) {
                                if tray::composer_conversation(window.label()).is_some() {
                                    if let Some(webview_window) =
                                        window.app_handle().get_webview_window(window.label())
                                    {
                                        let _ = window_chrome::recover_window(&webview_window);
                                    }
                                } else {
                                    let _ = window.show();
                                    let _ = window.set_focus();
                                }
                                dialogs::inform(
                                    window.app_handle(),
                                    "Could not close window",
                                    &error.message,
                                );
                            }
                        }
                        lifecycle::Operation::Quit => {
                            if let Err(error) = lifecycle::request_quit(window.app_handle()) {
                                let _ = window.show();
                                let _ = window.set_focus();
                                dialogs::inform(
                                    window.app_handle(),
                                    "Could not quit Peppy",
                                    &error.message,
                                );
                            }
                        }
                        lifecycle::Operation::Switch | lifecycle::Operation::Update => {
                            unreachable!(
                                "close cannot initiate account switching or update restart"
                            )
                        }
                    }
                }
            }
        });
    macro_rules! command_handler {
        ($($extra:path,)*) => { tauri::generate_handler![
        load_state,
        load_history,
        search_local,
        advance_search_index,
        search_history::get_history_search,
        search_history::start_history_search,
        search_history::cancel_history_search,
        load_message_window,
        open_external_url,
        open_mcp_oauth_redirect,
        configure_server,
        unlock_sync,
        get_app_lock_status,
        retry_app_lock_check,
        unlock_app,
        set_app_lock,
        save_draft,
        discard_draft,
        begin_compose_intent,
        end_compose_intent,
        request_group_member_change,
        dismiss_group_member_change,
        request_group_name_change,
        dismiss_group_name_change,
        resolve_draft_conflict,
        acknowledge_draft_notice,
        send_draft,
        send_again,
        cancel_send,
        react_to_message,
        dismiss_reaction_request,
        emoji_picker::open_emoji_picker,
        live_typing::send_typing,
        live_typing::set_typing_sharing,
        mark_seen,
        copy_one_time_code,
        mark_all_read,
        pick_attachments,
        prepare_pasted_attachment,
        retry_attachment,
        retry_rcs_media_download,
        save_attachment,
        request_attachment_download,
        hydrate_media_preview,
        copy_attachment_image,
        media_sync_request,
        media_page,
        media_page_around,
        media_page_newer,
        open_media,
        load_media,
        close_media,
        open_media_viewer,
        publish_attachment,
        open_composer,
        dismiss_notifications,
        set_app_muted,
        set_conversation_pinned,
        set_conversation_nickname,
        request_sender_unblock,
        set_conversation_folder,
        set_conversation_tone,
        mark_notifications_seen,
        set_notification_preferences,
        set_notification_context,
        request_notification_permission,
        open_notification_settings,
        get_notification_persistence,
        set_notification_persistence,
        list_devices,
        revoke_device,
        rename_device,
        list_contact_books,
        list_contacts,
        list_contacts_page,
        forget_contact_book,
        delete_contact_book,
        set_contact_book_lookup,
        list_contact_name_candidates,
        set_contact_name_pin,
        clear_contact_name_pin,
        submit_contact_edit,
        list_contact_edits,
        pick_contact_photo,
        search_contact_recipients,
        request_contact_repair,
        request_contact_sync,
        get_contact_sync_request,
        list_restorable_contacts,
        restore_contact,
        get_notification_sound,
        set_notification_sound,
        popout_conversation,
        hide_head,
        close_composer,
        set_maximize_button_region,
        close_head_panel,
        login_item::startup_status,
        launch_progress,
        login_item::set_start_at_login,
        login_item::set_open_in_background,
        login_item::open_login_items,
        update_status,
        check_for_updates,
        restart_for_update,
        defer_update,
        set_automatic_updates,
        report_update_activity,
        acknowledge_lifecycle,
        diagnostics::get_diagnostics_state,
        diagnostics::clear_diagnostics_log,
        diagnostics::export_diagnostics_log,
        diagnostics::send_diagnostics_report,
        diagnostics::set_diagnostics_auto_share,
        $($extra,)*
    ] };
    }
    let builder = builder.invoke_handler(move |invoke: tauri::ipc::Invoke| {
        let command = invoke.message.command();
        let webview = invoke.message.webview();
        let state = webview.app_handle().state::<AppState>();
        let allowed = matches!(
            command,
            "load_state"
                | "load_history"
                | "get_app_lock_status"
                | "retry_app_lock_check"
                | "update_status"
                | "report_update_activity"
                | "unlock_app"
                | "acknowledge_lifecycle"
                | "peek_notification_activation"
                | "ack_notification_activation"
        );
        if state.app_locked.load(Ordering::Acquire) && !allowed {
            invoke
                .resolver
                .reject(BridgeError::new("app-locked", "Peppy is locked."));
            return true;
        }
        let handler: fn(tauri::ipc::Invoke) -> bool = command_handler!(
            notification_activation::peek_notification_activation,
            notification_activation::ack_notification_activation,
            notification_activation::quick_reply::get_notification_quick_reply,
            notification_activation::quick_reply::set_notification_quick_reply,
            notification_activation::quick_reply::notification_reply_recoveries,
            notification_activation::quick_reply::claim_notification_reply_restore,
            notification_activation::quick_reply::release_notification_reply_restore,
            notification_activation::quick_reply::ack_notification_reply_restore,
            notification_activation::quick_reply::discard_notification_reply,
            hosted::hosted_account,
            hosted::hosted_session_renew,
            hosted::hosted_origin_url,
            hosted::hosted_sign_in,
            hosted::hosted_sign_out,
            hosted::hosted_open_billing,
            hosted::hosted_provision,
            hosted::hosted_delete_account,
            hosted::hosted_deletion_status,
            hosted::hosted_cancel_account_deletion,
            purchases::purchase_options,
            purchases::store_products,
            purchases::store_purchase,
            purchases::store_restore,
            purchases::open_store_subscriptions,
            purchases::open_play_subscriptions,
            purchases::billing_summary,
            account_access,
            attachment_retention_status,
            attachment_retention_state,
            enrollment::enrollment_discover,
            enrollment::enrollment_start_over,
            enrollment::enrollment_create_owner,
            enrollment::enrollment_sign_in,
            enrollment::enrollment_connect_shared_secret,
            enrollment::enrollment_begin_vault_request,
            enrollment::enrollment_vault_request_status,
            enrollment::enrollment_create_vault,
            enrollment::computer::enrollment_begin_computer_claimant,
            enrollment::computer::enrollment_computer_claimant_status,
            enrollment::computer::enrollment_confirm_computer_claimant,
            enrollment::computer::enrollment_cancel_computer_claimant,
            enrollment::computer::enrollment_discard_computer_claimant,
            enrollment::enrollment_add_phone,
            enrollment::enrollment_rotate_phone,
            enrollment::enrollment_cancel_phone,
            enrollment::reveal_vault_secret,
            enrollment::enrollment_approve,
            enrollment::enrollment_promote_owner,
            enrollment::enrollment_status,
            enrollment::enrollment_cancel,
            enrollment::enrollment_sign_out,
            mcp::mcp_status,
            mcp::mcp_enable,
            mcp::mcp_grants,
            mcp::mcp_revoke_grant,
            mcp::webhooks_list,
            mcp::webhook_create,
            mcp::webhook_update,
            mcp::webhook_delete,
            mcp::webhook_reveal_secret,
            mcp::webhook_rotate_secret,
            mcp::webhook_test,
            mcp::mcp_authorization,
            mcp::mcp_approve_authorization,
            mcp::mcp_deny_authorization,
            connectors::connectors_status,
            connectors::connector_enable,
            connectors::connector_disable,
            connectors::connector_login_start,
            connectors::connector_login_input,
            connectors::connector_login_cancel,
            connectors::connector_login_steps,
            connectors::connector_accounts,
            connectors::connector_logout,
            plugins::commands::plugins_list,
            plugins::commands::plugin_phone_rules,
            plugins::commands::plugins_developer_folders_status,
            plugins::commands::plugins_set_developer_folders,
            plugins::commands::plugin_pick_package,
            plugins::commands::plugin_install,
            plugins::commands::plugin_resolve_link,
            plugins::commands::plugin_fetch_update,
            plugins::commands::plugin_cancel_download,
            plugins::commands::plugin_check_updates,
            plugins::commands::plugin_set_update_checks,
            plugins::commands::plugin_set_enabled,
            plugins::commands::plugin_reload,
            plugins::commands::plugin_remove,
            plugins::commands::plugin_render,
            plugins::commands::plugin_action,
        );
        handler(invoke)
    });
    let app = builder
        .build(tauri::generate_context!())
        .expect("error while building Peppy desktop");
    app.run(|app, event| match event {
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { .. } => activate_main(app),
        RunEvent::ExitRequested { api, .. } => {
            if let Some(state) = app.try_state::<AppState>() {
                if !state.allow_exit.load(Ordering::Acquire) {
                    api.prevent_exit();
                    if let Err(error) = lifecycle::request_quit(app) {
                        tray::show_main(app);
                        dialogs::inform(app, "Could not quit Peppy", &error.message);
                    }
                }
            }
        }
        RunEvent::Exit => {
            app.state::<AppState>().notification_activation.shutdown();
            window_placement::flush(app);
            heads_runtime::clear_on_exit(app);
        }
        _ => {}
    });
}
