//! Tray/background behavior and the single conversation-composer window factory.
use std::sync::{Mutex, OnceLock};

use crate::{
    distribution::Distribution,
    error::{BridgeError, BridgeResult},
    heads::PanelLayout,
    updates::types::{UpdatePhase, UpdateStatus},
};
use peppy_client_core::ConversationId;
use tauri::{
    image::Image,
    menu::{IsMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu},
    tray::TrayIconBuilder,
    AppHandle, Manager, WebviewUrl, WebviewWindowBuilder,
};

pub const MAIN: &str = "main";
pub const COMPOSER_PREFIX: &str = "composer-";
const TRAY_ID: &str = "peppy";
const HEAD_OPEN_PREFIX: &str = "head-open:";
const HEAD_DISMISS_PREFIX: &str = "head-dismiss:";
pub const RECENT_OPEN_PREFIX: &str = "recent-open:";
const MENU_CONTENTION_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(50);
const PROGRESS_INSTALL_ACK_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(50);
const MAX_MENU_CONTENTION_RETRIES: u8 = 3;
const RECENT_HEADING_ID: &str = "recent-heading";
const RECENT_MENU_LIMIT: usize = 5;
const UPDATE_ID: &str = "update";
const MARK_ALL_READ_DISABLED_ID: &str = "mark-all-read";
const MARK_ALL_READ_PREFIX: &str = "mark-all-read:";
const PANEL_WIDTH: f64 = 340.0;
const PANEL_HEIGHT: f64 = 440.0;
const PANEL_GAP: f64 = 8.0;

#[derive(Clone, PartialEq, Eq)]
struct UpdateItem {
    label: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LockMenu {
    Verified,
    #[default]
    Checking,
    Locked,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MarkAllReadMenu {
    pub session_generation: String,
    pub unread_count: u64,
    pub vault_epoch: Option<u32>,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct MenuState {
    heads: Vec<(String, String)>,
    recents: Vec<(String, String)>,
    update: Option<UpdateItem>,
    lock: LockMenu,
    mark_all_read: Option<MarkAllReadMenu>,
    in_flight_generation: Option<String>,
    dirty: bool,
    revision: u64,
    retry_scheduled: bool,
}

impl MenuState {
    fn set_lock_and_mark_all_read(
        &mut self,
        lock: LockMenu,
        mark_all_read: Option<MarkAllReadMenu>,
    ) -> bool {
        let mark_all_read = if lock == LockMenu::Verified {
            mark_all_read
        } else {
            None
        };
        let in_flight = self.in_flight_generation.clone().filter(|generation| {
            lock == LockMenu::Verified
                && mark_all_read
                    .as_ref()
                    .is_some_and(|item| item.session_generation == *generation)
        });
        let changed = self.lock != lock
            || self.mark_all_read != mark_all_read
            || self.in_flight_generation != in_flight;
        self.lock = lock;
        self.mark_all_read = mark_all_read;
        self.in_flight_generation = in_flight;
        if changed {
            self.changed();
        }
        changed || self.dirty
    }

    fn set_lock(&mut self, lock: LockMenu) -> bool {
        self.set_lock_and_mark_all_read(
            lock,
            if lock == LockMenu::Verified {
                self.mark_all_read.clone()
            } else {
                None
            },
        )
    }

    fn begin_mark_all_read_in_flight(&mut self, generation: &str) -> bool {
        if self.lock != LockMenu::Verified
            || !self
                .mark_all_read
                .as_ref()
                .is_some_and(|item| item.session_generation == generation && item.unread_count > 0)
        {
            return false;
        }
        let changed = self.in_flight_generation.as_deref() != Some(generation);
        if changed {
            self.in_flight_generation = Some(generation.to_owned());
            self.changed();
        }
        changed || self.dirty
    }

    fn clear_mark_all_read_in_flight(&mut self, generation: &str) -> bool {
        if self.in_flight_generation.as_deref() == Some(generation) {
            self.in_flight_generation = None;
            self.changed();
            true
        } else {
            self.dirty
        }
    }

    fn changed(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.dirty = true;
    }

    fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    fn mark_applied(&mut self, revision: u64) {
        if self.revision == revision {
            self.dirty = false;
        }
    }

    fn try_schedule_retry(&mut self) -> bool {
        if self.retry_scheduled || !self.dirty {
            return false;
        }
        self.retry_scheduled = true;
        true
    }

    fn finish_retry(&mut self) {
        self.retry_scheduled = false;
    }

    fn should_continue_retry(&self, retries: u8) -> bool {
        self.dirty && (retries < MAX_MENU_CONTENTION_RETRIES || self.in_flight_generation.is_some())
    }
}

fn menu_state() -> &'static Mutex<MenuState> {
    static STATE: OnceLock<Mutex<MenuState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(MenuState::default()))
}

fn fence_snapshot_for_install(state: &mut MenuState, live_allowed: bool) {
    if !live_allowed {
        state.mark_all_read = None;
        state.in_flight_generation = None;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LiveMenuFenceOutcome {
    Allowed,
    Denied { contended: bool },
}

/// Runs `on_result` while the session slot, read authority, and status are all held, so the
/// menu install cannot interleave with a session change or a vault epoch transition.
fn with_live_menu_fence<R>(
    state: &crate::AppState,
    expected: &MarkAllReadMenu,
    on_result: impl FnOnce(LiveMenuFenceOutcome) -> R,
) -> R {
    if !state.app_lock_allows_tray_mutation() {
        return on_result(LiveMenuFenceOutcome::Denied { contended: false });
    }
    let Ok(current) = state.session.try_lock() else {
        return on_result(LiveMenuFenceOutcome::Denied { contended: true });
    };
    let Some(session) = current.as_ref() else {
        return on_result(LiveMenuFenceOutcome::Denied { contended: false });
    };
    if session.generation != expected.session_generation {
        return on_result(LiveMenuFenceOutcome::Denied { contended: false });
    }
    let Ok(_authority) = session.try_lock_read_authority() else {
        return on_result(LiveMenuFenceOutcome::Denied { contended: true });
    };
    if session.cancel.is_cancelled() || session.mismatch.load(std::sync::atomic::Ordering::Acquire)
    {
        return on_result(LiveMenuFenceOutcome::Denied { contended: false });
    }
    let Ok(status) = session.status.try_lock() else {
        return on_result(LiveMenuFenceOutcome::Denied { contended: true });
    };
    let revoked = status.revoked;
    let vault_epoch = status.vault.as_ref().map(|vault| vault.epoch);
    drop(status);
    if revoked || vault_epoch != expected.vault_epoch {
        return on_result(LiveMenuFenceOutcome::Denied { contended: false });
    }
    on_result(LiveMenuFenceOutcome::Allowed)
}

#[cfg(any(target_os = "macos", test))]
const MACOS_TRAY_ICON: &[u8] = include_bytes!("../icons/tray/macos-template.png");
#[cfg(any(target_os = "windows", test))]
pub(crate) const WINDOWS_TRAY_ICON: &[u8] = include_bytes!("../icons/tray/windows-color.png");
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
const DEFAULT_TRAY_ICON: &[u8] = include_bytes!("../icons/icon.png");

fn tray_icon() -> tauri::Result<Image<'static>> {
    #[cfg(target_os = "macos")]
    return Image::from_bytes(MACOS_TRAY_ICON);
    #[cfg(target_os = "windows")]
    return Image::from_bytes(WINDOWS_TRAY_ICON);
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    Image::from_bytes(DEFAULT_TRAY_ICON)
}

pub(crate) fn icon(app: &AppHandle) -> Option<tauri::tray::TrayIcon<tauri::Wry>> {
    app.tray_by_id(TRAY_ID)
}

/// Builds the tray; returns false when the platform/session offers no tray.
pub fn install(
    app: &AppHandle,
    on_compose: impl Fn(&AppHandle) + Send + Sync + 'static,
    on_mark_all_read: impl Fn(&AppHandle, &str) + Send + Sync + 'static,
    on_recent: impl Fn(&AppHandle, &str) + Send + Sync + 'static,
    on_update: impl Fn(&AppHandle) + Send + Sync + 'static,
    on_quit: impl Fn(&AppHandle) + Send + Sync + 'static,
) -> bool {
    let build = || -> tauri::Result<()> {
        let menu = build_menu(app)?;
        TrayIconBuilder::with_id(TRAY_ID)
            .icon_templated(tray_icon()?)
            .tooltip("Peppy")
            .menu(&menu)
            .show_menu_on_left_click(true)
            .on_menu_event(move |app, event| {
                let id = event.id().as_ref();
                if id == "open" {
                    show_main(app);
                } else if id == "compose" {
                    on_compose(app);
                } else if let Some(session_generation) = id.strip_prefix(MARK_ALL_READ_PREFIX) {
                    on_mark_all_read(app, session_generation);
                } else if let Some(conversation_id) = id.strip_prefix(RECENT_OPEN_PREFIX) {
                    on_recent(app, conversation_id);
                } else if id == UPDATE_ID {
                    on_update(app);
                } else if id == "quit" {
                    on_quit(app);
                } else if let Some(conversation_id) = id.strip_prefix(HEAD_OPEN_PREFIX) {
                    crate::heads_runtime::activate_from_tray(app, conversation_id);
                } else if let Some(conversation_id) = id.strip_prefix(HEAD_DISMISS_PREFIX) {
                    crate::heads_runtime::dismiss_from_tray(app, conversation_id);
                }
            })
            .build(app)?;
        Ok(())
    };
    build().is_ok()
}

fn build_menu(app: &AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let state = menu_state()
        .lock()
        .expect("tray menu state poisoned")
        .clone();
    build_menu_from_state(app, &state)
}

fn build_menu_from_state(app: &AppHandle, state: &MenuState) -> tauri::Result<Menu<tauri::Wry>> {
    let heads = visible_conversation_entries(state.lock, &state.heads);
    let recents = visible_conversation_entries(state.lock, &state.recents);
    build_menu_with(
        app,
        heads,
        recents,
        state.update.as_ref(),
        state.lock,
        state.mark_all_read.as_ref(),
        state.in_flight_generation.as_deref(),
    )
}

fn mark_all_read_menu_item(
    lock: LockMenu,
    mark_all_read: Option<&MarkAllReadMenu>,
    in_flight_generation: Option<&str>,
) -> (String, String, bool) {
    let disabled = || {
        (
            MARK_ALL_READ_DISABLED_ID.into(),
            "Mark all read".into(),
            false,
        )
    };
    let Some(item) = mark_all_read.filter(|_| lock == LockMenu::Verified) else {
        return disabled();
    };
    if in_flight_generation == Some(item.session_generation.as_str()) {
        (
            MARK_ALL_READ_DISABLED_ID.into(),
            "Marking all read…".into(),
            false,
        )
    } else if item.unread_count > 0 {
        (
            format!("{MARK_ALL_READ_PREFIX}{}", item.session_generation),
            format!("Mark all read ({})", item.unread_count),
            true,
        )
    } else {
        disabled()
    }
}

fn visible_conversation_entries(
    lock: LockMenu,
    entries: &[(String, String)],
) -> &[(String, String)] {
    if lock == LockMenu::Verified {
        entries
    } else {
        &[]
    }
}

fn build_menu_with(
    app: &AppHandle,
    heads: &[(String, String)],
    recents: &[(String, String)],
    update: Option<&UpdateItem>,
    lock: LockMenu,
    mark_all_read: Option<&MarkAllReadMenu>,
    in_flight_generation: Option<&str>,
) -> tauri::Result<Menu<tauri::Wry>> {
    let (status, open_label) = match lock {
        LockMenu::Verified => (None, "Open Peppy"),
        LockMenu::Checking => (Some("Checking lock…"), "Open Peppy"),
        LockMenu::Locked => (Some("Locked"), "Open Peppy to Unlock"),
        LockMenu::Unavailable => (Some("Lock check failed"), "Open Peppy to Try Again"),
    };
    let verified = lock == LockMenu::Verified;
    let open = MenuItem::with_id(app, "open", open_label, true, None::<&str>)?;
    let status = status
        .map(|label| MenuItem::with_id(app, "lock-status", label, false, None::<&str>))
        .transpose()?;
    let update = update
        .map(|item| MenuItem::with_id(app, UPDATE_ID, &item.label, true, None::<&str>))
        .transpose()?;
    let compose = MenuItem::with_id(app, "compose", "New message", verified, None::<&str>)?;
    let (id, label, enabled) = mark_all_read_menu_item(lock, mark_all_read, in_flight_generation);
    let mark_all_read = MenuItem::with_id(app, id, label, enabled, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, "quit", "Quit Peppy", true, None::<&str>)?;

    let recent_rows = recent_menu_rows(recents);
    let recent_top_separator = PredefinedMenuItem::separator(app)?;
    let recent_bottom_separator = PredefinedMenuItem::separator(app)?;
    let recent_heading = MenuItem::with_id(app, RECENT_HEADING_ID, "Recent", false, None::<&str>)?;
    let recent_items = recent_rows
        .iter()
        .map(|(conversation_id, label)| {
            MenuItem::with_id(
                app,
                format!("{RECENT_OPEN_PREFIX}{conversation_id}"),
                label,
                verified,
                None::<&str>,
            )
        })
        .collect::<tauri::Result<Vec<_>>>()?;

    let mut head_items = Vec::with_capacity(heads.len() * 2);
    for (conversation_id, open_label, dismiss_label) in floating_menu_rows(heads) {
        head_items.push(MenuItem::with_id(
            app,
            format!("{HEAD_OPEN_PREFIX}{conversation_id}"),
            open_label,
            verified,
            None::<&str>,
        )?);
        head_items.push(MenuItem::with_id(
            app,
            format!("{HEAD_DISMISS_PREFIX}{conversation_id}"),
            dismiss_label,
            verified,
            None::<&str>,
        )?);
    }
    let head_refs = head_items
        .iter()
        .map(|item| item as &dyn IsMenuItem<tauri::Wry>)
        .collect::<Vec<_>>();
    let floating = Submenu::with_id_and_items(
        app,
        "floating-conversations",
        "Floating conversations",
        verified && !heads.is_empty(),
        &head_refs,
    )?;

    let mut items: Vec<&dyn IsMenuItem<tauri::Wry>> = Vec::new();
    if let Some(status) = status.as_ref() {
        items.push(status);
    }
    items.push(&open);
    if let Some(update) = update.as_ref() {
        items.push(update);
    }
    items.push(&compose);
    items.push(&mark_all_read);
    if verified && !recent_items.is_empty() {
        items.push(&recent_top_separator);
        items.push(&recent_heading);
        items.extend(
            recent_items
                .iter()
                .map(|item| item as &dyn IsMenuItem<tauri::Wry>),
        );
        items.push(&recent_bottom_separator);
    }
    items.push(&floating);
    items.push(&separator);
    items.push(&quit);
    Menu::with_items(app, &items)
}

/// Sanitized `(conversation id, label)` rows for the Recent section, newest
/// first and capped. An empty result means the section is omitted entirely.
fn recent_menu_rows(recents: &[(String, String)]) -> Vec<(String, String)> {
    recents
        .iter()
        .take(RECENT_MENU_LIMIT)
        .map(|(conversation_id, name)| (conversation_id.clone(), menu_name(name)))
        .collect()
}

fn floating_menu_rows(heads: &[(String, String)]) -> Vec<(String, String, String)> {
    heads
        .iter()
        .map(|(id, name)| {
            let name = menu_name(name);
            (
                id.clone(),
                format!("Open {name}"),
                format!("Dismiss {name}"),
            )
        })
        .collect()
}

fn menu_name(name: &str) -> String {
    let cleaned = crate::tray_label::clean(name);
    if cleaned.is_empty() {
        "conversation".into()
    } else {
        cleaned.replace('&', "&&")
    }
}

/// Rebuilds only the tray menu. Names are resolved from the current local
/// session and are never persisted in the pin file.
pub fn set_floating_conversations(app: &AppHandle, heads: &[(String, String)]) -> bool {
    if let Ok(mut state) = menu_state().lock() {
        state.heads = heads.to_vec();
        state.changed();
    }
    apply_menu(app)
}

/// Rebuilds the Recent section from the caller's newest-first list. Names are
/// display-only and are never persisted by the tray.
pub fn set_recent_conversations(app: &AppHandle, recents: &[(String, String)]) -> bool {
    if let Ok(mut state) = menu_state().lock() {
        state.recents = recents.to_vec();
        state.changed();
    }
    apply_menu(app)
}

pub fn set_lock_menu(app: &AppHandle, lock: LockMenu) -> bool {
    if let Ok(mut state) = menu_state().lock() {
        if !state.set_lock(lock) {
            return true;
        }
    }
    apply_menu(app)
}

pub(crate) fn set_lock_and_mark_all_read_on_main(
    app: &AppHandle,
    lock: LockMenu,
    mark_all_read: Option<MarkAllReadMenu>,
) -> bool {
    if let Ok(mut state) = menu_state().lock() {
        if !state.set_lock_and_mark_all_read(lock, mark_all_read) {
            return true;
        }
    }
    install_menu_on_main(app, true) == MenuInstallOutcome::Applied
}

pub(crate) fn begin_mark_all_read_in_flight(app: &AppHandle, session_generation: &str) -> bool {
    if let Ok(mut state) = menu_state().lock() {
        if !state.begin_mark_all_read_in_flight(session_generation) {
            return true;
        }
    }
    apply_menu_and_wait(app, PROGRESS_INSTALL_ACK_TIMEOUT)
}

pub(crate) fn clear_mark_all_read_in_flight(app: &AppHandle, session_generation: &str) -> bool {
    if let Ok(mut state) = menu_state().lock() {
        if !state.clear_mark_all_read_in_flight(session_generation) {
            return true;
        }
    }
    apply_menu(app)
}

pub fn set_update_status(app: &AppHandle, status: &UpdateStatus) -> bool {
    if let Ok(mut state) = menu_state().lock() {
        state.update = update_item(status);
        state.changed();
    }
    apply_menu(app)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuInstallOutcome {
    Applied,
    Contended,
    Failed,
}

fn install_menu_on_main(app: &AppHandle, already_fenced: bool) -> MenuInstallOutcome {
    let mut state = menu_state()
        .lock()
        .expect("tray menu state poisoned")
        .clone();
    let revision = state.revision;
    let expected = if already_fenced || state.lock != LockMenu::Verified {
        None
    } else {
        state.mark_all_read.clone()
    };
    let (applied, contended) = match expected {
        None => install_menu_state(app, &mut state, LiveMenuFenceOutcome::Allowed),
        Some(expected) => match app.try_state::<crate::AppState>() {
            Some(app_state) => with_live_menu_fence(&app_state, &expected, |outcome| {
                install_menu_state(app, &mut state, outcome)
            }),
            None => install_menu_state(
                app,
                &mut state,
                LiveMenuFenceOutcome::Denied { contended: false },
            ),
        },
    };
    let outcome = if contended {
        MenuInstallOutcome::Contended
    } else if applied {
        MenuInstallOutcome::Applied
    } else {
        MenuInstallOutcome::Failed
    };
    if let Ok(mut current) = menu_state().lock() {
        if outcome == MenuInstallOutcome::Applied {
            current.mark_applied(revision);
        } else {
            current.mark_dirty();
        }
    }
    if !applied {
        eprintln!("peppy: tray menu update failed");
    }
    outcome
}

/// Builds and installs `state` while the caller holds any live-menu fence. Returns whether the
/// tray accepted the menu and whether the install was contended (kept dirty for a retry).
fn install_menu_state(
    app: &AppHandle,
    state: &mut MenuState,
    outcome: LiveMenuFenceOutcome,
) -> (bool, bool) {
    let contended = match outcome {
        LiveMenuFenceOutcome::Allowed => false,
        LiveMenuFenceOutcome::Denied { contended } => {
            fence_snapshot_for_install(state, false);
            contended
        }
    };
    let applied = build_menu_from_state(app, state).ok().is_some_and(|menu| {
        app.tray_by_id(TRAY_ID)
            .is_some_and(|tray| tray.set_menu(Some(menu)).is_ok())
    });
    (applied, contended)
}

fn apply_menu(app: &AppHandle) -> bool {
    let app = app.clone();
    let dispatched = app.clone().run_on_main_thread(move || {
        if install_menu_on_main(&app, false) == MenuInstallOutcome::Contended {
            schedule_contended_retry(&app);
        }
    });
    if dispatched.is_err() {
        if let Ok(mut state) = menu_state().lock() {
            state.mark_dirty();
        }
        eprintln!("peppy: tray menu update dispatch failed");
        return false;
    }
    true
}

/// Dispatches the menu install and waits up to `timeout` for the main thread to acknowledge it,
/// so a progress label can be shown before the caller starts its writes.
fn apply_menu_and_wait(app: &AppHandle, timeout: std::time::Duration) -> bool {
    let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
    let main_app = app.clone();
    let dispatched = app.run_on_main_thread(move || {
        if install_menu_on_main(&main_app, false) == MenuInstallOutcome::Contended {
            schedule_contended_retry(&main_app);
        }
        let _ = tx.send(());
    });
    if dispatched.is_err() {
        if let Ok(mut state) = menu_state().lock() {
            state.mark_dirty();
        }
        eprintln!("peppy: tray menu update dispatch failed");
        return false;
    }
    let _ = rx.recv_timeout(timeout);
    true
}

struct RetryGuard;

impl Drop for RetryGuard {
    fn drop(&mut self) {
        if let Ok(mut state) = menu_state().lock() {
            state.finish_retry();
        }
    }
}

/// Coalesced background retry for menu installs that were contended by a live
/// fence, so a dirty menu is not left redacted for the whole action.
fn schedule_contended_retry(app: &AppHandle) {
    let scheduled = menu_state()
        .lock()
        .map(|mut state| state.try_schedule_retry())
        .unwrap_or(false);
    if !scheduled {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let _guard = RetryGuard;
        let mut retries: u8 = 0;
        loop {
            if !menu_state()
                .lock()
                .map(|state| state.should_continue_retry(retries))
                .unwrap_or(false)
            {
                break;
            }
            tokio::time::sleep(MENU_CONTENTION_RETRY_DELAY).await;
            if !menu_state()
                .lock()
                .map(|state| state.should_continue_retry(retries))
                .unwrap_or(false)
            {
                break;
            }
            let (tx, rx) = tokio::sync::oneshot::channel();
            let main_app = app.clone();
            if app
                .run_on_main_thread(move || {
                    let _ = tx.send(install_menu_on_main(&main_app, false));
                })
                .is_err()
            {
                break;
            }
            match rx.await {
                Ok(MenuInstallOutcome::Contended) => retries = retries.saturating_add(1),
                _ => break,
            }
        }
    });
}

fn update_item(status: &UpdateStatus) -> Option<UpdateItem> {
    if status.distribution == Distribution::AppStore {
        return None;
    }
    match status.phase {
        UpdatePhase::Ready if status.can_restart => Some(UpdateItem {
            label: "Update ready — Restart Peppy".into(),
        }),
        UpdatePhase::Deferred if status.can_restart => Some(UpdateItem {
            label: "Update ready — Restart Peppy".into(),
        }),
        UpdatePhase::Installed if status.can_restart => Some(UpdateItem {
            label: "Update installed — Restart Peppy".into(),
        }),
        UpdatePhase::AuthorizationRequired => Some(UpdateItem {
            label: "Update requires authorization".into(),
        }),
        _ => None,
    }
}

/// User-initiated only (tray/dock).
pub fn show_main(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    {
        let _ = app.set_activation_policy(tauri::ActivationPolicy::Regular);
    }
    if let Some(window) = app.get_webview_window(MAIN) {
        crate::window_placement::recover_before_show(app);
        crate::window_chrome::prepare_material(&window, false);
        let _ = crate::window_chrome::show_when_ready(&window);
    }
}

pub fn composer_conversation(label: &str) -> Option<ConversationId> {
    label
        .strip_prefix(COMPOSER_PREFIX)
        .and_then(|id| id.parse().ok())
}

pub fn composer_url(conversation: ConversationId, head_panel: bool) -> String {
    let head = if head_panel { "&head=1" } else { "" };
    format!("index.html?window=composer&conversationId={conversation}{head}")
}

/// Opens or converts the one composer window for a conversation. This is an
/// explicit action and therefore focuses the resulting editable window.
/// Returns `Ok(true)` when a brand-new `WebviewWindow` was created (`Ok(false)` if reused).
pub fn open_composer_mode(
    app: &AppHandle,
    conversation: ConversationId,
    head_panel: bool,
    session: Option<std::sync::Arc<crate::session::Session>>,
) -> BridgeResult<bool> {
    let effective_panel =
        head_panel || crate::heads_runtime::conversation_is_panel(app, &conversation.to_string());
    let label = format!("{COMPOSER_PREFIX}{conversation}");
    if let Some(window) = app.get_webview_window(&label) {
        configure_composer(&window, effective_panel);
        crate::window_chrome::show_when_ready(&window)
            .map_err(|_| BridgeError::new("window", "Could not show the composer window."))?;
        return Ok(false);
    }
    let config = composer_window_config(conversation, effective_panel);
    let builder = WebviewWindowBuilder::from_config(app, &config)
        .map_err(|_| BridgeError::new("window", "Could not open the composer window."))?;
    let state = app.state::<crate::AppState>();
    let (window, stage) =
        crate::build_with_staged_reservation(&state, &label, session.is_some(), || {
            builder
                .build()
                .map_err(|_| BridgeError::new("window", "Could not open the composer window."))
        })?;
    if let (Some(session), Some(stage)) = (session, stage) {
        crate::spawn_staged_composer_snapshot(app, session, conversation, stage);
    }
    #[cfg(target_os = "macos")]
    let _ = crate::window_level::set_floating(&window.as_ref().window(), effective_panel);
    crate::window_chrome::prepare_material(&window, effective_panel);
    crate::window_chrome::show_when_ready(&window)
        .map_err(|_| BridgeError::new("window", "Could not show the composer window."))?;
    Ok(true)
}

pub fn open_composer(
    app: &AppHandle,
    conversation: ConversationId,
    session: Option<std::sync::Arc<crate::session::Session>>,
) -> BridgeResult<bool> {
    open_composer_mode(app, conversation, false, session)
}

pub fn open_head_panel(
    app: &AppHandle,
    conversation: ConversationId,
    session: Option<std::sync::Arc<crate::session::Session>>,
) -> BridgeResult<bool> {
    open_composer_mode(app, conversation, true, session)
}

pub fn set_head_panel(app: &AppHandle, conversation_id: &str, panel: bool) {
    let label = format!("{COMPOSER_PREFIX}{conversation_id}");
    if let Some(window) = app.get_webview_window(&label) {
        configure_composer(&window, panel);
    }
}

fn composer_size(head_panel: bool) -> (f64, f64) {
    if head_panel {
        (PANEL_WIDTH, PANEL_HEIGHT)
    } else {
        (420.0, 560.0)
    }
}

fn composer_window_config(
    conversation: ConversationId,
    head_panel: bool,
) -> tauri::utils::config::WindowConfig {
    let (width, height) = composer_size(head_panel);
    tauri::utils::config::WindowConfig {
        label: format!("{COMPOSER_PREFIX}{conversation}"),
        url: WebviewUrl::App(composer_url(conversation, head_panel).into()),
        title: "Peppy message".into(),
        width,
        height,
        min_width: Some(320.0),
        min_height: Some(360.0),
        decorations: cfg!(target_os = "macos"),
        #[cfg(target_os = "macos")]
        title_bar_style: tauri::utils::TitleBarStyle::Overlay,
        #[cfg(target_os = "macos")]
        hidden_title: true,
        resizable: true,
        visible: false,
        focus: true,
        transparent: false,
        // macOS sets AppKit's floating level after creation (window_level::set_floating).
        always_on_top: head_panel && cfg!(not(target_os = "macos")),
        // An inactive floating panel would spend its first click activating itself.
        accept_first_mouse: head_panel,
        ..Default::default()
    }
}

fn configure_composer(window: &tauri::WebviewWindow, head_panel: bool) {
    let saved = composer_conversation(window.label())
        .and_then(|id| crate::heads_runtime::panel_layout(window.app_handle(), &id.to_string()));
    if !head_panel || saved.is_none() {
        let (width, height) = composer_size(head_panel);
        if let (Ok(position), Ok(scale)) = (window.outer_position(), window.scale_factor()) {
            crate::heads_runtime::record_panel_geometry(
                window.app_handle(),
                window.label(),
                crate::heads_runtime::PhysicalRect {
                    x: position.x,
                    y: position.y,
                    width: (width * scale).round() as u32,
                    height: (height * scale).round() as u32,
                },
            );
        }
        let _ = window.set_size(tauri::Size::Logical(tauri::LogicalSize::new(width, height)));
    }
    let _ = crate::window_level::set_floating(&window.as_ref().window(), head_panel);
    crate::sync_media_viewer_topmost(window.app_handle(), window.label(), head_panel);
    crate::window_chrome::prepare_material(window, head_panel);
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PanelRect {
    x: f64,
    y: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PanelGeometry {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

/// Restores a logical saved layout against the head's current work area. The
/// monitor name is advisory: HeadFrame is already the native-selected monitor.
fn clamp_saved_panel(
    frame: &crate::windows::HeadFrame,
    layout: &PanelLayout,
    logical: bool,
) -> PanelGeometry {
    let scale = if frame.scale_factor.is_finite() {
        frame.scale_factor.max(1.0)
    } else {
        1.0
    };
    let unit = if logical { scale } else { 1.0 };
    let size_scale = if logical { 1.0 } else { scale };
    let (work_x, work_y, work_width, work_height) = (
        frame.work_x / unit,
        frame.work_y / unit,
        frame.work_width / unit,
        frame.work_height / unit,
    );
    let width =
        (layout.width * size_scale)
            .min(work_width)
            .max(if work_width < 320.0 * size_scale {
                work_width
            } else {
                320.0 * size_scale
            });
    let height =
        (layout.height * size_scale)
            .min(work_height)
            .max(if work_height < 360.0 * size_scale {
                work_height
            } else {
                360.0 * size_scale
            });
    let x = (frame.x / unit + layout.offset_x * size_scale)
        .clamp(work_x, (work_x + work_width - width).max(work_x));
    let y = (frame.y / unit + layout.offset_y * size_scale)
        .clamp(work_y, (work_y + work_height - height).max(work_y));
    PanelGeometry {
        x,
        y,
        width,
        height,
    }
}

fn follow_saved_panel(
    frame: &crate::windows::HeadFrame,
    layout: &PanelLayout,
    logical: bool,
) -> PanelGeometry {
    let clamped = clamp_saved_panel(frame, layout, logical);
    let unit = if logical {
        frame.scale_factor.max(1.0)
    } else {
        1.0
    };
    let head_x = frame.x / unit;
    let head_y = frame.y / unit;
    let head_width = frame.width / unit;
    let head_height = frame.height / unit;
    if clamped.x <= head_x
        && clamped.y <= head_y
        && clamped.x + clamped.width >= head_x + head_width
        && clamped.y + clamped.height >= head_y + head_height
    {
        let flipped = panel_rect(frame, logical);
        let scale = if logical {
            frame.scale_factor.max(1.0)
        } else {
            1.0
        };
        let work_x = frame.work_x / scale;
        let work_y = frame.work_y / scale;
        let work_width = frame.work_width / scale;
        let work_height = frame.work_height / scale;
        PanelGeometry {
            x: flipped
                .x
                .clamp(work_x, (work_x + work_width - clamped.width).max(work_x)),
            y: flipped
                .y
                .clamp(work_y, (work_y + work_height - clamped.height).max(work_y)),
            ..clamped
        }
    } else {
        clamped
    }
}

fn panel_rect(frame: &crate::windows::HeadFrame, logical: bool) -> PanelRect {
    let scale = if frame.scale_factor.is_finite() {
        frame.scale_factor.max(1.0)
    } else {
        1.0
    };
    let unit = if logical { scale } else { 1.0 };
    let x0 = frame.x / unit;
    let y0 = frame.y / unit;
    let head_height = frame.height / unit;
    let work_x = frame.work_x / unit;
    let work_y = frame.work_y / unit;
    let work_width = frame.work_width / unit;
    let work_height = frame.work_height / unit;
    let size_scale = if logical { 1.0 } else { scale };
    let width = PANEL_WIDTH * size_scale;
    let height = PANEL_HEIGHT * size_scale;
    let gap = PANEL_GAP * size_scale;
    let max_x = (work_x + work_width - width).max(work_x);
    let x = x0.clamp(work_x, max_x);
    let below = y0 + head_height + gap;
    let above = y0 - gap - height;
    let max_y = (work_y + work_height - height).max(work_y);
    let y = if below <= max_y {
        below
    } else if above >= work_y {
        above
    } else {
        y0.clamp(work_y, max_y)
    };
    PanelRect { x, y }
}

/// Follows the backend-authoritative physical frame without changing logical
/// panel mode or size on every pointer movement.
pub fn place_head_panel(app: &AppHandle, conversation_id: &str, frame: &crate::windows::HeadFrame) {
    let label = format!("{COMPOSER_PREFIX}{conversation_id}");
    let Some(window) = app.get_webview_window(&label) else {
        return;
    };
    if !crate::heads_runtime::is_panel(app, &label) {
        return;
    }
    let saved = crate::heads_runtime::panel_layout(app, conversation_id);
    #[cfg(target_os = "macos")]
    {
        let rect = saved
            .as_ref()
            .map(|saved| follow_saved_panel(frame, saved, true))
            .unwrap_or_else(|| {
                let rect = panel_rect(frame, true);
                PanelGeometry {
                    x: rect.x,
                    y: rect.y,
                    width: PANEL_WIDTH,
                    height: PANEL_HEIGHT,
                }
            });
        crate::heads_runtime::record_panel_geometry(
            app,
            &label,
            crate::heads_runtime::PhysicalRect {
                x: (rect.x * frame.scale_factor).round() as i32,
                y: (rect.y * frame.scale_factor).round() as i32,
                width: (rect.width * frame.scale_factor).round() as u32,
                height: (rect.height * frame.scale_factor).round() as u32,
            },
        );
        let _ = window.set_size(tauri::Size::Logical(tauri::LogicalSize::new(
            rect.width,
            rect.height,
        )));
        let _ = window.set_position(tauri::Position::Logical(tauri::LogicalPosition::new(
            rect.x, rect.y,
        )));
    }
    #[cfg(not(target_os = "macos"))]
    {
        let rect = saved
            .as_ref()
            .map(|saved| follow_saved_panel(frame, saved, false))
            .unwrap_or_else(|| {
                let rect = panel_rect(frame, false);
                PanelGeometry {
                    x: rect.x,
                    y: rect.y,
                    width: PANEL_WIDTH * frame.scale_factor,
                    height: PANEL_HEIGHT * frame.scale_factor,
                }
            });
        crate::heads_runtime::record_panel_geometry(
            app,
            &label,
            crate::heads_runtime::PhysicalRect {
                x: rect.x.round() as i32,
                y: rect.y.round() as i32,
                width: rect.width.round() as u32,
                height: rect.height.round() as u32,
            },
        );
        let _ = window.set_size(tauri::Size::Physical(tauri::PhysicalSize::new(
            rect.width.round() as u32,
            rect.height.round() as u32,
        )));
        let _ = window.set_position(tauri::Position::Physical(tauri::PhysicalPosition::new(
            rect.x.round() as i32,
            rect.y.round() as i32,
        )));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::HeadFrame;
    use image::{Rgba, RgbaImage};

    fn decoded_icon(bytes: &[u8]) -> RgbaImage {
        image::load_from_memory(bytes).unwrap().into_rgba8()
    }

    fn assert_transparent_outer_edges(icon: &RgbaImage) {
        let width = icon.width();
        let height = icon.height();
        for x in 0..width {
            assert_eq!(icon.get_pixel(x, 0)[3], 0);
            assert_eq!(icon.get_pixel(x, height - 1)[3], 0);
        }
        for y in 0..height {
            assert_eq!(icon.get_pixel(0, y)[3], 0);
            assert_eq!(icon.get_pixel(width - 1, y)[3], 0);
        }
    }

    fn assert_antialiased_visible_pixels(icon: &RgbaImage) {
        assert!(icon.pixels().any(|pixel| pixel[3] == 255));
        assert!(icon.pixels().any(|pixel| (1..255).contains(&pixel[3])));
    }

    fn assert_images_match(image: &Image<'_>, expected: &RgbaImage) {
        assert_eq!(image.width(), expected.width());
        assert_eq!(image.height(), expected.height());
        assert_eq!(image.rgba(), expected.as_raw());
    }

    fn frame(x: f64, y: f64, work_width: f64, work_height: f64, scale: f64) -> HeadFrame {
        HeadFrame {
            x,
            y,
            width: 56.0 * scale,
            height: 56.0 * scale,
            work_x: 0.0,
            work_y: 0.0,
            work_width,
            work_height,
            scale_factor: scale,
        }
    }

    #[test]
    fn composer_labels_require_a_uuid() {
        let id = ConversationId::new();
        assert_eq!(composer_conversation(&format!("composer-{id}")), Some(id));
        assert_eq!(composer_conversation("composer-../../etc"), None);
        assert_eq!(composer_conversation("main"), None);
    }

    fn assert_composer_creation_config(
        config: &tauri::utils::config::WindowConfig,
        conversation: ConversationId,
        head_panel: bool,
    ) {
        let (width, height) = if head_panel {
            (340.0, 440.0)
        } else {
            (420.0, 560.0)
        };
        assert_eq!(config.label, format!("composer-{conversation}"));
        assert_eq!(
            config.url,
            WebviewUrl::App(composer_url(conversation, head_panel).into())
        );
        assert_eq!(config.title, "Peppy message");
        assert_eq!((config.width, config.height), (width, height));
        assert_eq!(
            (config.min_width, config.min_height),
            (Some(320.0), Some(360.0))
        );
        assert!(!config.center);
        assert_eq!((config.x, config.y), (None, None));
        assert!(config.resizable);
        assert!(!config.visible);
        assert!(config.focus);
        assert!(!config.transparent);
        assert_eq!(
            config.always_on_top,
            head_panel && cfg!(not(target_os = "macos"))
        );
        assert_eq!(config.accept_first_mouse, head_panel);

        #[cfg(target_os = "macos")]
        {
            assert!(
                config.decorations,
                "macOS composers require a titled native frame"
            );
            assert_eq!(config.title_bar_style, tauri::utils::TitleBarStyle::Overlay);
            assert!(config.hidden_title);
        }
        #[cfg(not(target_os = "macos"))]
        assert!(!config.decorations);
    }

    #[test]
    fn standalone_composer_creation_config_requires_an_opaque_titled_macos_frame() {
        let conversation = ConversationId::new();
        let config = composer_window_config(conversation, false);
        assert_composer_creation_config(&config, conversation, false);
    }

    #[test]
    fn panel_composer_creation_config_requires_an_opaque_titled_macos_frame() {
        let conversation = ConversationId::new();
        let config = composer_window_config(conversation, true);
        assert_composer_creation_config(&config, conversation, true);
    }

    #[test]
    fn panel_anchors_below_when_it_fits() {
        assert_eq!(
            panel_rect(&frame(20.0, 10.0, 1000.0, 800.0, 1.0), false),
            PanelRect { x: 20.0, y: 74.0 }
        );
    }

    #[test]
    fn panel_anchors_above_near_bottom_edge() {
        assert_eq!(
            panel_rect(&frame(20.0, 700.0, 1000.0, 800.0, 1.0), false),
            PanelRect { x: 20.0, y: 252.0 }
        );
    }

    #[test]
    fn panel_clamps_at_right_edge() {
        assert_eq!(
            panel_rect(&frame(980.0, 10.0, 1000.0, 800.0, 1.0), false).x,
            660.0
        );
    }

    #[test]
    fn panel_uses_work_area_origin_when_area_is_tiny() {
        assert_eq!(
            panel_rect(&frame(80.0, 80.0, 200.0, 200.0, 1.0), false),
            PanelRect { x: 0.0, y: 0.0 }
        );
    }

    #[test]
    fn saved_panel_clamps_size_and_offset_to_current_work_area() {
        let layout = PanelLayout {
            monitor: Some("removed".into()),
            width: 800.0,
            height: 700.0,
            offset_x: -100.0,
            offset_y: -50.0,
        };
        assert_eq!(
            clamp_saved_panel(&frame(20.0, 10.0, 500.0, 300.0, 1.0), &layout, false),
            PanelGeometry {
                x: 0.0,
                y: 0.0,
                width: 500.0,
                height: 300.0
            }
        );
    }

    #[test]
    fn saved_panel_applies_scale_to_logical_geometry() {
        let layout = PanelLayout {
            monitor: None,
            width: 340.0,
            height: 440.0,
            offset_x: 20.0,
            offset_y: 64.0,
        };
        let rect = clamp_saved_panel(&frame(200.0, 100.0, 2000.0, 1600.0, 2.0), &layout, false);
        assert_eq!(
            rect,
            PanelGeometry {
                x: 240.0,
                y: 228.0,
                width: 680.0,
                height: 880.0
            }
        );
    }

    #[test]
    fn follow_flips_when_clamped_panel_covers_the_head() {
        let layout = PanelLayout {
            monitor: None,
            width: 340.0,
            height: 440.0,
            offset_x: -20.0,
            offset_y: -20.0,
        };
        let frame = frame(20.0, 700.0, 1000.0, 800.0, 1.0);
        let followed = follow_saved_panel(&frame, &layout, false);
        assert_eq!(followed.y, 252.0);
    }

    #[test]
    fn panel_geometry_scales_in_physical_pixels() {
        assert_eq!(
            panel_rect(&frame(1900.0, 10.0, 2000.0, 1600.0, 2.0), false),
            PanelRect {
                x: 1320.0,
                y: 138.0
            }
        );
    }

    #[test]
    fn macos_logical_panel_coordinates_divide_global_physical_frame_by_scale() {
        assert_eq!(
            panel_rect(&frame(1900.0, 20.0, 2000.0, 1600.0, 2.0), true),
            PanelRect { x: 660.0, y: 74.0 }
        );
    }

    #[test]
    fn macos_template_asset_is_a_padded_black_antialiased_icon() {
        let icon = decoded_icon(MACOS_TRAY_ICON);
        assert_eq!(icon.dimensions(), (36, 36));
        assert_transparent_outer_edges(&icon);
        assert_antialiased_visible_pixels(&icon);
        assert!(icon
            .pixels()
            .filter(|pixel| pixel[3] != 0)
            .all(|pixel| { pixel[0] == 0 && pixel[1] == 0 && pixel[2] == 0 }));
    }

    #[test]
    fn windows_color_asset_is_a_padded_coral_antialiased_icon() {
        let icon = decoded_icon(WINDOWS_TRAY_ICON);
        assert_eq!(icon.dimensions(), (32, 32));
        assert_transparent_outer_edges(&icon);
        assert_antialiased_visible_pixels(&icon);
        assert!(icon
            .pixels()
            .filter(|pixel| pixel[3] == 255)
            .all(|pixel| color_is_close_to_coral(*pixel)));
    }

    fn color_is_close_to_coral(pixel: Rgba<u8>) -> bool {
        const CORAL: [u8; 3] = [229, 83, 61];
        const TOLERANCE: u8 = 2;
        pixel.0[..3]
            .iter()
            .zip(CORAL)
            .all(|(channel, expected)| channel.abs_diff(expected) <= TOLERANCE)
    }

    #[test]
    fn tray_icon_uses_the_current_platform_asset() {
        let icon = tray_icon().unwrap();
        #[cfg(target_os = "macos")]
        assert_images_match(&icon, &decoded_icon(MACOS_TRAY_ICON));
        #[cfg(target_os = "windows")]
        assert_images_match(&icon, &decoded_icon(WINDOWS_TRAY_ICON));
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        assert_images_match(&icon, &decoded_icon(DEFAULT_TRAY_ICON));
    }

    #[test]
    fn tray_names_normalize_controls_and_escape_ampersands_without_truncation() {
        assert_eq!(menu_name(" Alice\n  Example "), "Alice Example");
        assert_eq!(menu_name("\n\t"), "conversation");
        let label = format!("{} (and 4 others) 2", "x".repeat(48));
        assert_eq!(menu_name(&label), label);
        assert_eq!(menu_name("A & B"), "A && B");
    }

    #[test]
    fn lock_menu_hides_conversation_names_without_discarding_them() {
        let entries = vec![("id".into(), "Private conversation".into())];
        assert!(visible_conversation_entries(LockMenu::Checking, &entries).is_empty());
        assert!(visible_conversation_entries(LockMenu::Locked, &entries).is_empty());
        assert!(visible_conversation_entries(LockMenu::Unavailable, &entries).is_empty());
        assert_eq!(
            visible_conversation_entries(LockMenu::Verified, &entries),
            entries.as_slice()
        );
    }

    #[test]
    fn contended_retry_coalesces_and_is_bounded() {
        let mut state = MenuState {
            dirty: true,
            ..Default::default()
        };
        assert!(state.try_schedule_retry());
        assert!(!state.try_schedule_retry());
        state.finish_retry();
        assert!(state.try_schedule_retry());

        state.dirty = false;
        assert!(!state.should_continue_retry(0));

        state.dirty = true;
        state.in_flight_generation = Some("session".into());
        assert!(state.should_continue_retry(MAX_MENU_CONTENTION_RETRIES));
        state.in_flight_generation = None;
        assert!(!state.should_continue_retry(MAX_MENU_CONTENTION_RETRIES));
        assert!(state.should_continue_retry(MAX_MENU_CONTENTION_RETRIES - 1));
    }

    #[test]
    fn install_fence_redacts_private_snapshot() {
        let mut state = MenuState {
            lock: LockMenu::Verified,
            mark_all_read: Some(MarkAllReadMenu {
                session_generation: "session".into(),
                unread_count: 7,
                vault_epoch: None,
            }),
            in_flight_generation: Some("session".into()),
            ..Default::default()
        };
        fence_snapshot_for_install(&mut state, true);
        assert!(state.mark_all_read.is_some());
        fence_snapshot_for_install(&mut state, false);
        assert!(state.mark_all_read.is_none());
        assert!(state.in_flight_generation.is_none());
        assert_eq!(
            mark_all_read_menu_item(
                state.lock,
                state.mark_all_read.as_ref(),
                state.in_flight_generation.as_deref()
            ),
            ("mark-all-read".into(), "Mark all read".into(), false)
        );
    }

    #[tokio::test]
    async fn live_menu_fence_checks_session_and_contention() {
        use crate::session::VaultSummary;
        use std::sync::{atomic::Ordering, Arc};
        let fixture = crate::tests::fixture_at("http://127.0.0.1:9");
        let state = crate::AppState::new(
            fixture.dir.path().to_path_buf(),
            Arc::new(crate::secure_store::MemoryStore::default()),
            crate::tests::noop(),
        );
        state
            .app_lock_storage_available
            .store(true, Ordering::Release);
        state.app_lock_checking.store(false, Ordering::Release);
        state.app_locked.store(false, Ordering::Release);
        let menu = |generation: &str, vault_epoch: Option<u32>| MarkAllReadMenu {
            session_generation: generation.into(),
            unread_count: 1,
            vault_epoch,
        };
        let fence =
            |expected: &MarkAllReadMenu| with_live_menu_fence(&state, expected, |outcome| outcome);
        assert_eq!(
            fence(&menu("missing", None)),
            LiveMenuFenceOutcome::Denied { contended: false }
        );
        let session = Arc::new(crate::tests::open(&fixture, &fixture.binding, &[]));
        *state.session.lock().await = Some(session.clone());
        let generation = session.generation.clone();
        let expected = menu(&generation, None);
        assert_eq!(fence(&expected), LiveMenuFenceOutcome::Allowed);
        assert_eq!(
            fence(&menu("other", None)),
            LiveMenuFenceOutcome::Denied { contended: false }
        );
        state.app_locked.store(true, Ordering::Release);
        assert_eq!(
            fence(&expected),
            LiveMenuFenceOutcome::Denied { contended: false }
        );
        state.app_locked.store(false, Ordering::Release);
        {
            let _slot = state.session.lock().await;
            assert_eq!(
                fence(&expected),
                LiveMenuFenceOutcome::Denied { contended: true }
            );
        }
        {
            let mut status = session.status.lock().unwrap();
            assert_eq!(
                fence(&expected),
                LiveMenuFenceOutcome::Denied { contended: true }
            );
            status.revoked = true;
        }
        assert_eq!(
            fence(&expected),
            LiveMenuFenceOutcome::Denied { contended: false }
        );
        session.status.lock().unwrap().revoked = false;
        {
            let _authority = session
                .try_lock_read_authority()
                .expect("read authority is free");
            assert_eq!(
                fence(&expected),
                LiveMenuFenceOutcome::Denied { contended: true }
            );
        }
        assert_eq!(fence(&expected), LiveMenuFenceOutcome::Allowed);
        session.mismatch.store(true, Ordering::Release);
        assert_eq!(
            fence(&expected),
            LiveMenuFenceOutcome::Denied { contended: false }
        );
        session.mismatch.store(false, Ordering::Release);
        let active = session
            .client
            .key_status()
            .ok()
            .and_then(|keys| keys.active_epoch)
            .unwrap_or(0);
        session.set_security_status(|status| {
            status.vault = Some(VaultSummary {
                epoch: active + 1,
                fingerprint: String::new(),
            });
        });
        assert_eq!(
            fence(&expected),
            LiveMenuFenceOutcome::Denied { contended: false }
        );
        assert_eq!(
            fence(&menu(&generation, Some(active + 1))),
            LiveMenuFenceOutcome::Allowed
        );
        session.cancel.cancel();
        assert_eq!(
            fence(&menu(&generation, Some(active + 1))),
            LiveMenuFenceOutcome::Denied { contended: false }
        );
    }

    #[test]
    fn mark_all_read_item_respects_lock_count_and_in_flight() {
        for lock in [
            LockMenu::Checking,
            LockMenu::Locked,
            LockMenu::Unavailable,
            LockMenu::Verified,
        ] {
            for count in [0, 7] {
                for in_flight in [None, Some("session"), Some("other")] {
                    let item = MarkAllReadMenu {
                        session_generation: "session".into(),
                        unread_count: count,
                        vault_epoch: None,
                    };
                    let expected = if lock != LockMenu::Verified {
                        ("mark-all-read".into(), "Mark all read".into(), false)
                    } else if in_flight == Some("session") {
                        ("mark-all-read".into(), "Marking all read…".into(), false)
                    } else if count > 0 {
                        (
                            "mark-all-read:session".into(),
                            "Mark all read (7)".into(),
                            true,
                        )
                    } else {
                        ("mark-all-read".into(), "Mark all read".into(), false)
                    };
                    assert_eq!(
                        mark_all_read_menu_item(lock, Some(&item), in_flight),
                        expected
                    );
                }
            }
        }
        assert_eq!(
            mark_all_read_menu_item(LockMenu::Verified, None, None),
            ("mark-all-read".into(), "Mark all read".into(), false)
        );
    }

    #[test]
    fn menu_state_tracks_changes_and_clears_private_counts() {
        let mut state = MenuState::default();
        let item = MarkAllReadMenu {
            session_generation: "a".into(),
            unread_count: 7,
            vault_epoch: None,
        };
        assert!(!state.set_lock_and_mark_all_read(LockMenu::Checking, Some(item.clone())));
        assert!(!state.begin_mark_all_read_in_flight("a"));
        assert!(state.set_lock_and_mark_all_read(LockMenu::Verified, Some(item.clone())));
        let old_revision = state.revision;
        assert!(state.set_lock_and_mark_all_read(LockMenu::Verified, Some(item.clone())));
        assert!(!state.begin_mark_all_read_in_flight("wrong"));
        assert!(state.begin_mark_all_read_in_flight("a"));
        state.mark_applied(old_revision);
        assert!(state.dirty);
        state.mark_applied(state.revision);
        assert!(!state.clear_mark_all_read_in_flight("wrong"));
        assert_eq!(state.in_flight_generation.as_deref(), Some("a"));
        assert!(state.clear_mark_all_read_in_flight("a"));
        state.mark_applied(state.revision);
        let zero = MarkAllReadMenu {
            unread_count: 0,
            ..item.clone()
        };
        assert!(state.set_lock_and_mark_all_read(LockMenu::Verified, Some(zero)));
        assert!(!state.begin_mark_all_read_in_flight("a"));
        assert!(state.set_lock_and_mark_all_read(LockMenu::Verified, Some(item)));
        assert!(state.begin_mark_all_read_in_flight("a"));
        assert!(state.set_lock_and_mark_all_read(
            LockMenu::Verified,
            Some(MarkAllReadMenu {
                session_generation: "b".into(),
                unread_count: 1,
                vault_epoch: None,
            })
        ));
        assert_eq!(state.in_flight_generation, None);
        assert!(state.set_lock(LockMenu::Locked));
        assert_eq!(state.mark_all_read, None);
        assert!(!state.begin_mark_all_read_in_flight("b"));
        assert!(state.set_lock(LockMenu::Locked));
        state.mark_applied(state.revision);
        assert!(!state.set_lock(LockMenu::Locked));
        state.mark_dirty();
        assert!(state.set_lock(LockMenu::Locked));
    }

    #[test]
    fn recent_rows_keep_newest_first_sanitize_and_cap_at_five() {
        let recents = (0..7)
            .map(|index| (format!("id-{index}"), format!(" Name\n{index} ")))
            .collect::<Vec<_>>();
        let rows = recent_menu_rows(&recents);
        assert_eq!(rows.len(), RECENT_MENU_LIMIT);
        assert_eq!(rows[0], ("id-0".into(), "Name 0".into()));
        assert_eq!(rows[4], ("id-4".into(), "Name 4".into()));
        assert!(recent_menu_rows(&[]).is_empty());
    }

    #[test]
    fn conversation_rows_preserve_counts_and_duplicate_suffixes() {
        let base = format!("{} (and 4 others)", "A&B".repeat(19));
        assert_eq!(base.chars().count(), 72);
        let label = format!("{base} 2");
        let entries = vec![("id".into(), label.clone())];
        let escaped = label.replace('&', "&&");
        assert_eq!(
            recent_menu_rows(&entries),
            vec![("id".into(), escaped.clone())]
        );
        assert_eq!(
            floating_menu_rows(&entries),
            vec![(
                "id".into(),
                format!("Open {escaped}"),
                format!("Dismiss {escaped}")
            )]
        );
    }

    #[test]
    fn app_store_distribution_builds_no_update_menu_items() {
        let mut status =
            UpdateStatus::idle("1.0.0".into(), crate::updates::types::UpdateChannel::Stable);
        status.distribution = Distribution::AppStore;
        for phase in [
            UpdatePhase::Ready,
            UpdatePhase::Deferred,
            UpdatePhase::Installed,
            UpdatePhase::AuthorizationRequired,
        ] {
            status.phase = phase;
            status.can_restart = true;
            assert!(update_item(&status).is_none(), "{phase:?} must be hidden");
        }
    }

    #[test]
    fn update_menu_surfaces_only_actionable_restart_or_authorization() {
        let mut status =
            UpdateStatus::idle("1.0.0".into(), crate::updates::types::UpdateChannel::Stable);
        status.distribution = Distribution::Direct;
        assert!(update_item(&status).is_none());
        status.phase = UpdatePhase::Ready;
        status.can_restart = true;
        assert_eq!(
            update_item(&status).unwrap().label,
            "Update ready — Restart Peppy"
        );
        status.phase = UpdatePhase::AuthorizationRequired;
        assert_eq!(
            update_item(&status).unwrap().label,
            "Update requires authorization"
        );
        status.phase = UpdatePhase::Installed;
        assert_eq!(
            update_item(&status).unwrap().label,
            "Update installed — Restart Peppy"
        );
    }
}
