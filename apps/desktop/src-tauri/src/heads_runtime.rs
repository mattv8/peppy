//! Native-owned runtime for floating conversation heads.
use crate::{
    credentials::Binding,
    diagnostics::{self, head_typing_outcome, EVENT_HEAD_TYPING, FIELD_OUTCOME},
    error::{core_error, BridgeError, BridgeResult},
    heads::{HeadLayout, HeadLayoutStore, Pin, PinStore, MAX_HEADS},
    tray,
    windows::{
        self, HeadCallback, HeadEvent, HeadFrame, HeadGlyph, HeadPhoto, HeadPosition, HeadSpec,
    },
    AppState, STATE_EVENT,
};
use peppy_client_core::{ConversationId, Direction, SendState};
use peppy_desktop_api::{
    avatar::{conversation_avatar, initials, palette_index, AvatarKind},
    images::avatar_rgba,
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    str::FromStr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Listener, Manager, WindowEvent};
use tokio::sync::{mpsc, oneshot};

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PopoutResult {
    pub head_created: bool,
    pub warning: Option<String>,
}

#[derive(Clone)]
struct ActiveHead {
    instance: u64,
    shown: bool,
    position: HeadPosition,
    frame: Option<HeadFrame>,
    generation: u64,
    panel: bool,
    name: String,
    glyph: HeadGlyph,
    color: [u8; 3],
    label: String,
    unread: u64,
    failed_message: Option<String>,
}

const TYPING_MIN_VISIBLE: Duration = Duration::from_millis(600);
const TYPING_LINGER: Duration = Duration::from_millis(300);

/// The typing flag the native head shows, kept apart from the raw flag the typing actor reports.
/// Raw is true exactly while `stopped_at` is `None`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct TypingDisplay {
    shown_at: Instant,
    /// When raw went false; `None` while raw is true.
    stopped_at: Option<Instant>,
    /// Drawn from `TypingDisplays::next_epoch` whenever `stopped_at` changes, so a pending hide
    /// can tell it was superseded.
    epoch: u64,
}

/// Displayed typing state per conversation id. Independent of `heads`, so a head created or
/// re-popped while typing shows the pill, and timers hold no head clone. An entry exists exactly
/// while the displayed flag is true.
#[derive(Default)]
struct TypingDisplays {
    entries: HashMap<String, TypingDisplay>,
    /// Global and never reused, so a stale timer cannot match a newer entry's epoch.
    next_epoch: u64,
}

#[derive(Debug, PartialEq)]
enum TypingTransition {
    /// A new entry was created: the displayed flag became true.
    Shown,
    /// The entry was removed without a linger (app locked): the displayed flag became false.
    Hidden,
    Unchanged,
    /// Raw went false: expire the entry after `delay` if `epoch` is still current.
    HideAfter {
        delay: Duration,
        epoch: u64,
    },
}

struct RuntimeState {
    binding: Option<Binding>,
    session: Option<Arc<crate::session::Session>>,
    heads: HashMap<String, ActiveHead>,
    typing: TypingDisplays,
    send_failures: SendFailures,
    generation: u64,
    pin_epoch: u64,
    next_instance: u64,
    pending_popouts: HashMap<(String, u64), usize>,
    deferred_refresh: bool,
    refreshing: bool,
    queued: bool,
    stopped: bool,
    menu_entries: Option<Vec<(String, String)>>,
    recent_entries: Option<Vec<(String, String)>>,
    applied_recent_entries: Option<Vec<(String, String)>>,
    /// Layout cache keyed by conversation_id for the active binding.
    /// Loaded on popout/refresh/expand and updated on every write.
    /// Cleared on binding change/reset.
    layout_cache: HashMap<String, Option<HeadLayout>>,
}

impl RuntimeState {
    fn new(generation: u64) -> Self {
        Self {
            binding: None,
            session: None,
            heads: HashMap::new(),
            typing: TypingDisplays::default(),
            send_failures: SendFailures::default(),
            generation,
            pin_epoch: 0,
            next_instance: 0,
            pending_popouts: HashMap::new(),
            deferred_refresh: false,
            refreshing: false,
            queued: false,
            stopped: false,
            menu_entries: None,
            recent_entries: None,
            applied_recent_entries: None,
            layout_cache: HashMap::new(),
        }
    }

    fn begin_pending_popout(&mut self, id: &str, generation: u64) {
        *self
            .pending_popouts
            .entry((id.to_owned(), generation))
            .or_default() += 1;
    }

    fn end_pending_popout(&mut self, id: &str, generation: u64) {
        let key = (id.to_owned(), generation);
        if let Some(count) = self.pending_popouts.get_mut(&key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.pending_popouts.remove(&key);
            }
        }
    }

    fn is_pending_popout(&self, id: &str, generation: u64) -> bool {
        self.pending_popouts
            .contains_key(&(id.to_owned(), generation))
    }

    fn bump_pin_epoch(&mut self) {
        self.pin_epoch = self.pin_epoch.wrapping_add(1);
    }

    fn new_head_instance(&mut self) -> u64 {
        self.next_instance = self.next_instance.wrapping_add(1);
        self.next_instance
    }
}

enum ActivationUi {
    Collapse(BridgeResult<()>),
    Expand(BridgeResult<()>),
    Focus(BridgeResult<()>),
}

#[derive(Clone, Copy)]
enum ActivationMode {
    Toggle,
    ExpandOrFocus,
}

fn expansion_failed(result: &BridgeResult<Option<ActivationUi>>) -> bool {
    matches!(result, Ok(Some(ActivationUi::Expand(Err(_)))))
}

fn adopt_active_head(
    existing: Option<&ActiveHead>,
    position: HeadPosition,
    generation: u64,
    instance: u64,
    head: &HeadData,
) -> ActiveHead {
    ActiveHead {
        instance: existing.map_or(instance, |active| active.instance),
        shown: existing.is_some_and(|active| active.shown),
        position,
        frame: existing.and_then(|active| active.frame.clone()),
        generation,
        panel: existing.is_some_and(|active| active.panel),
        name: head.name.clone(),
        glyph: head.glyph.clone(),
        color: head.color,
        label: head.label.clone(),
        unread: head.unread,
        failed_message: head.failed_message.clone(),
    }
}

/// Time left before a pill shown at `shown_at` and stopped at `stopped_at` may hide.
fn typing_hide_delay(shown_at: Instant, stopped_at: Instant, now: Instant) -> Duration {
    (shown_at + TYPING_MIN_VISIBLE)
        .max(stopped_at + TYPING_LINGER)
        .saturating_duration_since(now)
}

impl TypingDisplays {
    fn displayed(&self, conversation_id: &str) -> bool {
        self.entries.contains_key(conversation_id)
    }

    fn fresh_epoch(&mut self) -> u64 {
        self.next_epoch += 1;
        self.next_epoch
    }

    /// Applies one raw typing report.
    fn apply_raw(&mut self, conversation_id: &str, typing: bool, now: Instant) -> TypingTransition {
        let Some(entry) = self.entries.get(conversation_id).copied() else {
            if !typing {
                return TypingTransition::Unchanged;
            }
            let epoch = self.fresh_epoch();
            let entry = TypingDisplay {
                shown_at: now,
                stopped_at: None,
                epoch,
            };
            self.entries.insert(conversation_id.to_owned(), entry);
            return TypingTransition::Shown;
        };
        if typing {
            // Resuming during a linger gets a new epoch, which cancels the pending hide.
            if entry.stopped_at.is_some() {
                let epoch = self.fresh_epoch();
                let resumed = TypingDisplay {
                    stopped_at: None,
                    epoch,
                    ..entry
                };
                self.entries.insert(conversation_id.to_owned(), resumed);
            }
            return TypingTransition::Unchanged;
        }
        if entry.stopped_at.is_some() {
            // A hide is already pending for this stop.
            return TypingTransition::Unchanged;
        }
        let epoch = self.fresh_epoch();
        let stopped = TypingDisplay {
            stopped_at: Some(now),
            epoch,
            ..entry
        };
        self.entries.insert(conversation_id.to_owned(), stopped);
        TypingTransition::HideAfter {
            delay: typing_hide_delay(entry.shown_at, now, now),
            epoch,
        }
    }

    /// While the app is locked no typing reaches the displayed state: an entry is dropped and the
    /// report is ignored, so nothing reappears after unlock without fresh raw typing.
    fn apply_report(
        &mut self,
        locked: bool,
        conversation_id: &str,
        typing: bool,
        now: Instant,
    ) -> TypingTransition {
        if locked {
            return if self.entries.remove(conversation_id).is_some() {
                TypingTransition::Hidden
            } else {
                TypingTransition::Unchanged
            };
        }
        self.apply_raw(conversation_id, typing, now)
    }

    /// Removes the entry if its pending hide still applies.
    fn expire(&mut self, conversation_id: &str, epoch: u64, now: Instant) -> bool {
        let Some(entry) = self.entries.get(conversation_id) else {
            return false;
        };
        let Some(stopped_at) = entry.stopped_at else {
            return false;
        };
        if entry.epoch != epoch || !typing_hide_delay(entry.shown_at, stopped_at, now).is_zero() {
            return false;
        }
        self.entries.remove(conversation_id);
        true
    }

    /// An unread change during the linger ends it at once, so the native update that carries the
    /// new count also carries `typing = false`. Returns whether the entry was removed.
    fn end_linger_on_unread_change(
        &mut self,
        conversation_id: &str,
        previous_unread: u64,
        unread: u64,
    ) -> bool {
        let lingering = self
            .entries
            .get(conversation_id)
            .is_some_and(|entry| entry.stopped_at.is_some());
        if lingering && previous_unread != unread {
            self.entries.remove(conversation_id);
            return true;
        }
        false
    }

    /// Drops every entry. The epoch counter keeps counting, so stale timers stay unmatched.
    fn clear(&mut self) {
        self.entries.clear();
    }

    /// Drops every entry when the binding, session or generation was replaced. Returns the
    /// conversations whose pill was showing, so their native heads can be cleared.
    fn reset_for_replacement(&mut self, replaced: bool) -> Vec<String> {
        if !replaced {
            return Vec::new();
        }
        let ids = self.entries.keys().cloned().collect();
        self.entries.clear();
        ids
    }
}

#[derive(Default)]
struct SendFailures {
    refused: HashSet<String>,
    acknowledged: HashMap<String, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ViewingScope {
    Panel,
    MainWindow,
}

fn viewing_scope(
    panel_visible: bool,
    collapse_pending: bool,
    main_viewing: bool,
) -> Option<ViewingScope> {
    if panel_visible && !collapse_pending {
        Some(ViewingScope::Panel)
    } else if main_viewing {
        Some(ViewingScope::MainWindow)
    } else {
        None
    }
}

impl SendFailures {
    fn seed(&mut self, id: &str, message: Option<&str>) {
        if let Some(message) = message {
            self.acknowledged
                .entry(id.to_owned())
                .or_insert_with(|| message.to_owned());
        }
    }

    fn displayed(&self, id: &str, failed_message: Option<&str>) -> bool {
        self.refused.contains(id)
            || failed_message.is_some_and(|message| {
                self.acknowledged.get(id).map(String::as_str) != Some(message)
            })
    }

    fn refuse(&mut self, id: &str) -> bool {
        self.refused.insert(id.to_owned())
    }

    fn accept(&mut self, id: &str) -> bool {
        self.refused.remove(id)
    }

    fn settle(
        &mut self,
        id: &str,
        current: bool,
        accepted: bool,
        hidden: bool,
        panel: bool,
    ) -> bool {
        if !current || (!accepted && (!hidden || !panel)) {
            return false;
        }
        if accepted {
            self.accept(id)
        } else {
            self.refuse(id)
        }
    }

    fn acknowledge(&mut self, id: &str, failed_message: Option<&str>) -> bool {
        let changed = self.displayed(id, failed_message);
        self.refused.remove(id);
        if let Some(message) = failed_message {
            self.acknowledged.insert(id.to_owned(), message.to_owned());
        }
        changed
    }

    fn acknowledge_main(&mut self, id: &str, failed_message: Option<&str>) -> bool {
        let before = self.displayed(id, failed_message);
        if let Some(message) = failed_message {
            self.acknowledged.insert(id.to_owned(), message.to_owned());
        }
        before != self.displayed(id, failed_message)
    }

    fn acknowledge_for_scope(
        &mut self,
        id: &str,
        failed_message: Option<&str>,
        scope: ViewingScope,
    ) -> bool {
        match scope {
            ViewingScope::Panel => self.acknowledge(id, failed_message),
            ViewingScope::MainWindow => self.acknowledge_main(id, failed_message),
        }
    }

    fn forget(&mut self, id: &str) -> bool {
        let refused = self.refused.remove(id);
        let acknowledged = self.acknowledged.remove(id).is_some();
        refused || acknowledged
    }

    fn remap(&mut self, from: &str, to: &str) -> bool {
        if from == to {
            return false;
        }
        let refused = self.refused.remove(from);
        if refused {
            self.refused.insert(to.to_owned());
        }
        let acknowledged = self.acknowledged.remove(from);
        let changed = refused || acknowledged.is_some();
        if let Some(message) = acknowledged {
            self.acknowledged.entry(to.to_owned()).or_insert(message);
        }
        changed
    }

    fn clear(&mut self) -> bool {
        let changed = !self.refused.is_empty() || !self.acknowledged.is_empty();
        self.refused.clear();
        self.acknowledged.clear();
        changed
    }
}

fn is_failed_send(direction: Direction, state: Option<SendState>) -> bool {
    direction == Direction::Outgoing
        && matches!(
            state,
            Some(
                SendState::FailedBeforeSubmission
                    | SendState::FailedConfirmed
                    | SendState::OutcomeUnknown
            )
        )
}

/// A failed newest send wins; the failed reaction is only looked up without one.
fn select_head_failure(
    failed_send: Option<String>,
    failed_reaction: impl FnOnce() -> BridgeResult<Option<String>>,
) -> BridgeResult<Option<String>> {
    failed_send.map_or_else(failed_reaction, |id| Ok(Some(id)))
}

fn head_failure(
    session: &crate::session::Session,
    conversation: ConversationId,
    latest: Option<&peppy_client_core::Message>,
) -> BridgeResult<Option<String>> {
    let failed_send = latest
        .filter(|message| is_failed_send(message.payload.direction, message.send_state))
        .map(|message| message.payload.record.message_id.to_string());
    select_head_failure(failed_send, || {
        session
            .client
            .latest_failed_reaction_request(conversation)
            .map(|id| id.map(|id| id.to_string()))
            .map_err(core_error)
    })
}

/// The spec a native head draws, with displayed state from the maps.
fn head_spec(
    typing: &TypingDisplays,
    failures: &SendFailures,
    conversation_id: &str,
    head: &ActiveHead,
) -> HeadSpec {
    HeadSpec {
        conversation_id: conversation_id.to_owned(),
        generation: head.generation,
        glyph: head.glyph.clone(),
        color: head.color,
        label: head.label.clone(),
        unread: head.unread,
        typing: typing.displayed(conversation_id),
        send_failed: failures.displayed(conversation_id, head.failed_message.as_deref()),
        position: head.position.clone(),
    }
}

fn pin_limit_reached(persisted: usize, active: usize, already_persisted: bool) -> bool {
    !already_persisted && persisted.max(active) >= MAX_HEADS
}

enum RuntimeAction {
    Activate {
        conversation_id: String,
        generation: u64,
        mode: ActivationMode,
    },
    Dismiss {
        conversation_id: String,
        generation: u64,
    },
    PersistMove {
        conversation_id: String,
        generation: u64,
        position: HeadPosition,
    },
}

pub struct HeadRuntime {
    pins: PinStore,
    failure_persistence: Mutex<()>,
    layouts: HeadLayoutStore,
    state: Mutex<RuntimeState>,
    actions: mpsc::UnboundedSender<RuntimeAction>,
    panel_writes: Mutex<HashMap<String, PhysicalRect>>,
    panel_debounce: Mutex<HashMap<String, u64>>,
    photos: PhotoCache,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PhysicalRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone)]
struct RuntimeToken {
    binding: Binding,
    generation: u64,
    session: Arc<crate::session::Session>,
}

enum RefreshVisibility<T> {
    Continue(T),
    Clear,
    Preserve { clear_recents: bool },
}

enum RefreshRevalidation {
    Current,
    Clear,
    Stale,
}

#[derive(Clone)]
struct HeadData {
    id: String,
    name: String,
    color: [u8; 3],
    glyph: HeadGlyph,
    label: String,
    unread: u64,
    failed_message: Option<String>,
}

struct RawHead {
    id: String,
    name: String,
    participants: Option<Vec<String>>,
    stored: bool,
    draft_recipients: Option<Vec<String>>,
    draft_name: Option<String>,
    recipientless: bool,
    unread: u64,
    failed_message: Option<String>,
    nickname: Option<String>,
}

#[derive(Clone)]
struct ResolvedFace {
    display_name: String,
    photo: Option<HeadPhoto>,
}

type PhotoCache = Arc<Mutex<PhotoCacheEntries>>;

struct PhotoCacheEntries {
    entries: HashMap<peppy_client_core::AttachmentId, Option<HeadPhoto>>,
    epoch: u64,
}

impl PhotoCacheEntries {
    fn clear(&mut self) {
        self.entries.clear();
        self.epoch = self.epoch.wrapping_add(1);
    }
}

/// Installs one serialized refresh listener and one ordered native-event lane.
pub fn install(app: &AppHandle) -> BridgeResult<()> {
    if app.try_state::<HeadRuntime>().is_some() {
        return Ok(());
    }
    let root = app.state::<AppState>().root.clone();
    let generation = app
        .state::<AppState>()
        .head_generation
        .lock()
        .map_err(|_| BridgeError::host_state())?
        .current();
    let (actions, mut receiver) = mpsc::unbounded_channel();
    app.manage(HeadRuntime {
        pins: PinStore::new(&root),
        failure_persistence: Mutex::new(()),
        layouts: HeadLayoutStore::new(&root),
        state: Mutex::new(RuntimeState::new(generation)),
        actions,
        panel_writes: Mutex::new(HashMap::new()),
        panel_debounce: Mutex::new(HashMap::new()),
        photos: Arc::new(Mutex::new(PhotoCacheEntries {
            entries: HashMap::new(),
            epoch: 0,
        })),
    });
    let action_app = app.clone();
    tauri::async_runtime::spawn(async move {
        while let Some(action) = receiver.recv().await {
            handle_action(&action_app, action).await;
        }
    });
    let handle = app.clone();
    app.listen(STATE_EVENT, move |_| schedule_refresh(&handle));
    schedule_refresh(app);
    Ok(())
}

fn same_geometry(left: PhysicalRect, right: PhysicalRect) -> bool {
    (left.x - right.x).abs() <= 2
        && (left.y - right.y).abs() <= 2
        && (left.width as i64 - right.width as i64).abs() <= 2
        && (left.height as i64 - right.height as i64).abs() <= 2
}

fn skip_panel_persist(recorded: Option<PhysicalRect>, actual: PhysicalRect) -> bool {
    recorded.is_some_and(|written| same_geometry(written, actual))
}

#[cfg(any(target_os = "macos", test))]
fn should_restore_panel_topmost(fullscreen: Option<bool>, topmost: Option<bool>) -> bool {
    fullscreen == Some(false) && topmost == Some(false)
}

#[cfg(target_os = "macos")]
fn prepare_windowed_panel(window: &tauri::Window) -> bool {
    let (Ok(fullscreen), Some(topmost)) = (
        window.is_fullscreen(),
        crate::window_level::is_floating(window),
    ) else {
        return false;
    };
    if fullscreen {
        return false;
    }
    if should_restore_panel_topmost(Some(fullscreen), Some(topmost)) {
        return crate::window_level::set_floating(window, true).is_ok();
    }
    true
}

fn panel_layout_from_physical(frame: &HeadFrame, rect: PhysicalRect) -> crate::heads::PanelLayout {
    let scale = if frame.scale_factor.is_finite() {
        frame.scale_factor.max(1.0)
    } else {
        1.0
    };
    crate::heads::PanelLayout {
        monitor: None,
        width: rect.width as f64 / scale,
        height: rect.height as f64 / scale,
        offset_x: (rect.x as f64 - frame.x) / scale,
        offset_y: (rect.y as f64 - frame.y) / scale,
    }
}

pub(crate) fn record_panel_geometry(app: &AppHandle, label: &str, rect: PhysicalRect) {
    if let Ok(mut writes) = runtime(app).panel_writes.lock() {
        writes.insert(label.to_owned(), rect);
    }
}

pub(crate) fn panel_window_event(window: &tauri::Window, event: &WindowEvent) {
    if tray::composer_conversation(window.label()).is_none()
        || window.app_handle().try_state::<HeadRuntime>().is_none()
    {
        return;
    }
    if matches!(event, WindowEvent::Destroyed) {
        let runtime = runtime(window.app_handle());
        if let Ok(mut writes) = runtime.panel_writes.lock() {
            writes.remove(window.label());
        }
        if let Ok(mut pending) = runtime.panel_debounce.lock() {
            pending.remove(window.label());
        }
        return;
    }
    if !matches!(event, WindowEvent::Moved(_) | WindowEvent::Resized(_))
        || !is_panel(window.app_handle(), window.label())
    {
        return;
    }
    #[cfg(target_os = "macos")]
    if !prepare_windowed_panel(window) {
        return;
    }
    let Ok(position) = window.outer_position() else {
        return;
    };
    let Ok(size) = window.outer_size() else {
        return;
    };
    let rect = PhysicalRect {
        x: position.x,
        y: position.y,
        width: size.width,
        height: size.height,
    };
    let app = window.app_handle().clone();
    let label = window.label().to_owned();
    let head_runtime = runtime(&app);
    if head_runtime
        .panel_writes
        .lock()
        .ok()
        .and_then(|writes| writes.get(&label).copied())
        .is_some_and(|written| skip_panel_persist(Some(written), rect))
    {
        return;
    }
    let serial = {
        let Ok(mut pending) = head_runtime.panel_debounce.lock() else {
            return;
        };
        let serial = pending.get(&label).copied().unwrap_or(0).wrapping_add(1);
        pending.insert(label.clone(), serial);
        serial
    };
    tauri::async_runtime::spawn(async move {
        let Ok(_operation) = crate::admit_update_operation(&app.state::<AppState>()) else {
            return;
        };
        tokio::time::sleep(Duration::from_millis(400)).await;
        let head_runtime = runtime(&app);
        if head_runtime
            .panel_debounce
            .lock()
            .ok()
            .and_then(|pending| pending.get(&label).copied())
            != Some(serial)
        {
            return;
        }
        let Some(window) = app.get_webview_window(&label) else {
            return;
        };
        if !window.is_visible().unwrap_or(false) || window.is_minimized().unwrap_or(false) {
            return;
        }
        #[cfg(target_os = "macos")]
        if window.is_fullscreen().ok() != Some(false) {
            return;
        }
        let Ok(position) = window.outer_position() else {
            return;
        };
        let Ok(size) = window.outer_size() else {
            return;
        };
        let rect = PhysicalRect {
            x: position.x,
            y: position.y,
            width: size.width,
            height: size.height,
        };
        if skip_panel_persist(
            head_runtime
                .panel_writes
                .lock()
                .ok()
                .and_then(|writes| writes.get(&label).copied()),
            rect,
        ) {
            return;
        }
        let Some(conversation) = tray::composer_conversation(&label) else {
            return;
        };
        let (binding, generation, frame, head_position) = {
            let Ok(state) = head_runtime.state.lock() else {
                return;
            };
            let Some(head) = state.heads.get(&conversation.to_string()) else {
                return;
            };
            (
                state.binding.clone(),
                head.generation,
                head.frame.clone(),
                head.position.clone(),
            )
        };
        let (Some(binding), Some(frame)) = (binding, frame) else {
            return;
        };
        if !app
            .state::<AppState>()
            .head_generation
            .lock()
            .ok()
            .is_some_and(|fence| fence.accepts(generation))
        {
            return;
        }
        let conv_str = conversation.to_string();
        if let Ok(layout) = head_runtime.layouts.save_panel(
            &binding,
            &conv_str,
            head_position,
            panel_layout_from_physical(&frame, rect),
        ) {
            update_layout_cache(&app, &binding, generation, &conv_str, Some(layout));
        }
    });
}

fn runtime(app: &AppHandle) -> tauri::State<'_, HeadRuntime> {
    app.state::<HeadRuntime>()
}

/// Keeps a popped-out head out of a concurrent refresh's prune until popout returns.
struct PopoutGuard {
    app: AppHandle,
    conversation_id: String,
    generation: u64,
}

impl Drop for PopoutGuard {
    fn drop(&mut self) {
        let rerun = runtime(&self.app).state.lock().is_ok_and(|mut state| {
            finish_pending_popout(&mut state, &self.conversation_id, self.generation)
        });
        if rerun {
            schedule_refresh(&self.app);
        }
    }
}

/// Ends popout protection and reports whether deferred refresh work should run.
fn finish_pending_popout(state: &mut RuntimeState, id: &str, generation: u64) -> bool {
    state.end_pending_popout(id, generation);
    std::mem::take(&mut state.deferred_refresh)
}

/// Defers a pin move while its conversation is opening as a panel.
fn remap_pin_unless_opening(
    state: &mut RuntimeState,
    pins: &PinStore,
    binding: &Binding,
    from: &str,
    to: &str,
    generation: u64,
) -> Result<bool, String> {
    if state.is_pending_popout(from, generation) {
        state.deferred_refresh = true;
        return Ok(false);
    }
    let result = pins.remap(binding, from, to);
    state.bump_pin_epoch();
    result.map(|()| true)
}

/// Prunes unresolved pins except those still opening, fencing any attempted removals.
fn prune_stale_pins(
    state: &mut RuntimeState,
    pins: &PinStore,
    binding: &Binding,
    stale: &[String],
    generation: u64,
) -> Result<(), String> {
    let mut attempted = false;
    let mut result = Ok(());
    for id in stale {
        if state.is_pending_popout(id, generation) {
            state.deferred_refresh = true;
            continue;
        }
        attempted = true;
        if let Err(error) = pins.remove(binding, id) {
            result = Err(error);
            break;
        }
    }
    if attempted {
        state.bump_pin_epoch();
    }
    result
}

/// Serializes pin membership changes and `pin_epoch` advancement under `rt.state` so refresh
/// and popout commit checks stay linearizable.
fn change_pins_in<T>(
    state_lock: &Mutex<RuntimeState>,
    pins: &PinStore,
    change: impl FnOnce(&PinStore) -> Result<T, String>,
) -> BridgeResult<T> {
    let mut state = state_lock.lock().map_err(|_| BridgeError::host_state())?;
    let result = change(pins);
    state.bump_pin_epoch();
    result.map_err(|message| BridgeError::new("heads", message))
}

fn saved_pins_at_epoch(
    state_lock: &Mutex<RuntimeState>,
    pins: &PinStore,
    binding: &Binding,
) -> BridgeResult<(u64, Vec<Pin>)> {
    read_pins_at_epoch(state_lock, || pins.pins(binding))
}

fn read_pins_at_epoch(
    state_lock: &Mutex<RuntimeState>,
    read: impl FnOnce() -> Result<Vec<Pin>, String>,
) -> BridgeResult<(u64, Vec<Pin>)> {
    let state = state_lock.lock().map_err(|_| BridgeError::host_state())?;
    let saved = read().map_err(|message| BridgeError::new("heads", message))?;
    Ok((state.pin_epoch, saved))
}

fn change_pins<T>(
    app: &AppHandle,
    change: impl FnOnce(&PinStore) -> Result<T, String>,
) -> BridgeResult<T> {
    let rt = runtime(app);
    change_pins_in(&rt.state, &rt.pins, change)
}

/// Pushes the displayed typing flag of one head to the native layer on the main thread.
fn push_typing_update(app: &AppHandle, token: RuntimeToken, conversation_id: String) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if !token_valid_sync(&handle, &token) {
            return;
        }
        let spec = runtime(&handle).state.lock().ok().and_then(|state| {
            state
                .heads
                .get(&conversation_id)
                .filter(|head| head.generation == token.generation)
                .map(|head| head_spec(&state.typing, &state.send_failures, &conversation_id, head))
        });
        if let Some(spec) = spec {
            let _ = windows::update_head(&handle, &spec);
        }
    });
}

fn persist_acknowledgement(app: &AppHandle, token: &RuntimeToken, id: &str) {
    let rt = runtime(app);
    let Ok(_guard) = rt.failure_persistence.lock() else {
        return;
    };
    let message = {
        let Ok(state) = rt.state.lock() else { return };
        if !token_matches_state(app, &state, token)
            || !state
                .session
                .as_ref()
                .is_some_and(|session| Arc::ptr_eq(session, &token.session))
        {
            return;
        }
        state.send_failures.acknowledged.get(id).cloned()
    };
    let Some(message) = message else { return };
    let _ = rt
        .pins
        .set_acknowledged_failure(&token.binding, id, Some(&message));
}

fn acknowledge_failure(app: &AppHandle, token: &RuntimeToken, id: &str, scope: ViewingScope) {
    let result = runtime(app).state.lock().ok().and_then(|mut state| {
        if !token_matches_state(app, &state, token) {
            return None;
        }
        let failed = state
            .heads
            .get(id)
            .and_then(|head| head.failed_message.clone());
        let persist = failed
            .as_ref()
            .is_some_and(|message| state.send_failures.acknowledged.get(id) != Some(message));
        let changed = state
            .send_failures
            .acknowledge_for_scope(id, failed.as_deref(), scope);
        Some((changed, persist))
    });
    if let Some((changed, persist)) = result {
        if persist {
            persist_acknowledgement(app, token, id);
        }
        if changed {
            push_typing_update(app, token.clone(), id.to_owned());
        }
    }
}

pub(crate) fn send_settled(
    app: &AppHandle,
    label: &str,
    conversation_id: &str,
    originating_session: &Arc<crate::session::Session>,
    accepted: bool,
) {
    let id = Some(conversation_id)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .or_else(|| tray::composer_conversation(label).map(|id| id.to_string()));
    let Some(id) = id else { return };
    let hidden = if accepted {
        false
    } else {
        tray::composer_conversation(label).is_some()
            && (crate::lifecycle::collapse_pending(app, label)
                || app
                    .get_webview_window(label)
                    .and_then(|window| window.is_visible().ok())
                    == Some(false))
    };
    let update = runtime(app).state.lock().ok().and_then(|mut state| {
        if state.stopped {
            return None;
        }
        let (Some(binding), Some(session)) = (state.binding.clone(), state.session.clone()) else {
            return None;
        };
        let panel = state.heads.get(&id).is_some_and(|head| head.panel);
        let changed = state.send_failures.settle(
            &id,
            same_session(&session, originating_session),
            accepted,
            hidden,
            panel,
        );
        (changed && state.heads.contains_key(&id)).then_some(RuntimeToken {
            binding,
            session,
            generation: state.generation,
        })
    });
    if let Some(token) = update {
        push_typing_update(app, token, id);
    }
}

/// The main window switched to this conversation.
pub(crate) fn conversation_viewed(app: &AppHandle, conversation_id: &str) {
    if !main_window_focused(app) || app.try_state::<HeadRuntime>().is_none() {
        return;
    }
    let token = runtime(app).state.lock().ok().and_then(|state| {
        Some(RuntimeToken {
            binding: state.binding.clone()?,
            session: state.session.clone()?,
            generation: state.generation,
        })
    });
    if let Some(token) = token {
        acknowledge_failure(app, &token, conversation_id, ViewingScope::MainWindow);
    }
}

fn main_window_focused(app: &AppHandle) -> bool {
    app.get_webview_window(tray::MAIN).is_some_and(|window| {
        window.is_visible().unwrap_or(false) && window.is_focused().unwrap_or(false)
    })
}

fn same_session<T>(current: &Arc<T>, originating: &Arc<T>) -> bool {
    Arc::ptr_eq(current, originating)
}

/// Ends a linger after `delay` unless raw typing resumed or the runtime moved on.
fn schedule_typing_expiry(
    app: &AppHandle,
    token: RuntimeToken,
    conversation_id: String,
    delay: Duration,
    epoch: u64,
) {
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(delay).await;
        if !token_valid_sync(&handle, &token) {
            return;
        }
        let has_head = {
            let runtime = runtime(&handle);
            let Ok(mut state) = runtime.state.lock() else {
                return;
            };
            if !state.typing.expire(&conversation_id, epoch, Instant::now()) {
                return;
            }
            state.heads.contains_key(&conversation_id)
        };
        if has_head {
            record_head_typing(false);
            push_typing_update(&handle, token, conversation_id);
        }
    });
}

/// Records a displayed-flag change pushed to a native head (event 33).
fn record_head_typing(shown: bool) {
    let outcome = if shown {
        head_typing_outcome::SHOWN
    } else {
        head_typing_outcome::HIDDEN
    };
    diagnostics::record(EVENT_HEAD_TYPING, &[(FIELD_OUTCOME, outcome)]);
}

/// Records raw typing for a conversation, whether or not it has a head, and pushes the displayed
/// flag only when a head exists and the displayed flag changed.
pub(crate) fn typing_changed(app: &AppHandle, conversation_id: &str, typing: bool) {
    let (transition, token, has_head) = {
        let runtime = runtime(app);
        let Ok(mut state) = runtime.state.lock() else {
            return;
        };
        if state.stopped {
            return;
        }
        let (Some(binding), Some(session)) = (state.binding.clone(), state.session.clone()) else {
            return;
        };
        let locked = app
            .state::<AppState>()
            .app_locked
            .load(std::sync::atomic::Ordering::Acquire);
        let transition = state
            .typing
            .apply_report(locked, conversation_id, typing, Instant::now());
        if transition == TypingTransition::Unchanged {
            return;
        }
        let token = RuntimeToken {
            binding,
            session,
            generation: state.generation,
        };
        (transition, token, state.heads.contains_key(conversation_id))
    };
    if has_head
        && matches!(
            transition,
            TypingTransition::Shown | TypingTransition::Hidden
        )
    {
        let shown = matches!(transition, TypingTransition::Shown);
        record_head_typing(shown);
        push_typing_update(app, token.clone(), conversation_id.to_owned());
    }
    if let TypingTransition::HideAfter { delay, epoch } = transition {
        schedule_typing_expiry(app, token, conversation_id.to_owned(), delay, epoch);
    }
}

fn schedule_refresh(app: &AppHandle) {
    if app
        .state::<AppState>()
        .app_locked
        .load(std::sync::atomic::Ordering::Acquire)
    {
        return;
    }
    let start = {
        let runtime = runtime(app);
        let Ok(mut state) = runtime.state.lock() else {
            return;
        };
        if state.stopped {
            return;
        }
        if state.refreshing {
            state.queued = true;
            false
        } else {
            state.refreshing = true;
            true
        }
    };
    if !start {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            let state = app.state::<AppState>();
            let Ok(_operation) = crate::admit_update_operation(&state) else {
                if let Ok(mut runtime_state) = runtime(&app).state.lock() {
                    runtime_state.refreshing = false;
                }
                return;
            };
            refresh(&app, &_operation).await;
            drop(_operation);
            let again = {
                let runtime = runtime(&app);
                let Ok(mut state) = runtime.state.lock() else {
                    return;
                };
                if state.stopped {
                    state.refreshing = false;
                    state.queued = false;
                    false
                } else if state.queued {
                    state.queued = false;
                    true
                } else {
                    state.refreshing = false;
                    false
                }
            };
            if !again {
                break;
            }
        }
    });
}

async fn refresh(app: &AppHandle, operation: &crate::update_safety::OperationGuard) {
    let app_state = app.state::<AppState>();
    if app_state
        .app_locked
        .load(std::sync::atomic::Ordering::Acquire)
    {
        clear_visible(app).await;
        return;
    }
    let binding = match app_state
        .config()
        .ok()
        .and_then(|config| config.active_binding().cloned())
    {
        Some(binding) => binding,
        None => {
            clear_visible(app).await;
            return;
        }
    };
    let session =
        match admitted_refresh_session(&binding, app_state.session_admitted(operation).await) {
            RefreshVisibility::Continue(session) => session,
            RefreshVisibility::Clear => {
                clear_visible(app).await;
                return;
            }
            RefreshVisibility::Preserve { .. } => return,
        };
    let (token, stale, clear_recent_menu) =
        match begin_binding(app, binding.clone(), session.clone()) {
            Ok(value) => value,
            Err(_) => return,
        };
    if !stale.is_empty() {
        let stale_for_ui = stale.clone();
        let _ = on_main_if_current(app, token.clone(), move |app| {
            for id in stale_for_ui {
                crate::close_media_viewers_for_parent(
                    app,
                    &format!("{}{}", tray::COMPOSER_PREFIX, id),
                );
                let _ = windows::hide_head(app, &id);
            }
        })
        .await;
    }
    if clear_recent_menu {
        update_recent_tray_menu(app, Some(&token)).await;
    }

    let mut pins = match runtime(app).pins.pins(&binding) {
        Ok(pins) => pins,
        Err(_) => return,
    };
    let mut recent_ids = match app.state::<AppState>().recents.list(&token.binding) {
        Ok(ids) => ids,
        Err(_) => {
            clear_recent_entries(app, &token).await;
            Vec::new()
        }
    };
    let ids = pins
        .iter()
        .map(|pin| pin.conversation_id.clone())
        .chain(recent_ids.iter().cloned())
        .collect::<HashSet<_>>();
    let (redirects, mut protected) = match crate::sync::blocking({
        let session = session.clone();
        move || {
            Ok(collect_redirects(ids, |source| {
                session.redirected_conversation(source)
            }))
        }
    })
    .await
    {
        Ok(redirects) => redirects,
        Err(_) => return,
    };
    if !revalidate_after_await(app, &token).await {
        return;
    }
    for (from, to) in redirects {
        let pin_failed = {
            let rt = runtime(app);
            !rt.state.lock().is_ok_and(|mut state| {
                remap_pin_unless_opening(
                    &mut state,
                    &rt.pins,
                    &binding,
                    &from,
                    &to,
                    token.generation,
                )
                .unwrap_or(false)
            })
        };
        let recent_failed = app_state.recents.remap(&binding, &from, &to).is_err();
        if !pin_failed {
            let _ = runtime(app).state.lock().map(|mut state| {
                if token_matches_state(app, &state, &token) {
                    state.send_failures.remap(&from, &to);
                }
            });
        }
        if pin_failed || recent_failed {
            protected.insert(from);
        }
    }
    let mut captured_pin_epoch = {
        let rt = runtime(app);
        let Ok(state) = rt.state.lock() else { return };
        pins = match rt.pins.pins(&binding) {
            Ok(pins) => pins,
            Err(_) => return,
        };
        state.pin_epoch
    };
    recent_ids = match app_state.recents.list(&binding) {
        Ok(ids) => ids,
        Err(_) => return,
    };
    let wanted_ids = pins
        .iter()
        .map(|pin| pin.conversation_id.clone())
        .chain(recent_ids.iter().cloned())
        .collect::<HashSet<_>>();
    let photos = runtime(app).photos.clone();
    let data = match resolved_refresh_visibility(
        &session,
        crate::sync::blocking({
            let session = session.clone();
            move || resolve_heads(&session, &wanted_ids, &photos)
        }),
        async {
            if app_state
                .app_locked
                .load(std::sync::atomic::Ordering::Acquire)
            {
                RefreshRevalidation::Clear
            } else if revalidate_after_await(app, &token).await {
                RefreshRevalidation::Current
            } else {
                RefreshRevalidation::Stale
            }
        },
    )
    .await
    {
        RefreshVisibility::Continue(data) => data,
        RefreshVisibility::Clear => {
            clear_visible(app).await;
            return;
        }
        RefreshVisibility::Preserve { clear_recents } => {
            if clear_recents {
                clear_recent_entries(app, &token).await;
            }
            return; // transient query failures leave the last good registry intact
        }
    };
    if app
        .state::<AppState>()
        .app_locked
        .load(std::sync::atomic::Ordering::Acquire)
    {
        clear_visible(app).await;
        return;
    }
    let data: HashMap<String, HeadData> = data
        .into_iter()
        .map(|head| (head.id.clone(), head))
        .collect();
    refresh_recent_conversations(app, &token, &recent_ids, &data, &protected).await;
    // The core resolution above is authoritative for this binding. Only now may stale persisted
    // pins be pruned; doing it before a successful resolution makes transient failures consume
    // capacity permanently.
    {
        let rt = runtime(app);
        let Ok(mut state) = rt.state.lock() else {
            return;
        };
        if state.pin_epoch != captured_pin_epoch {
            state.queued = true;
            return;
        }
        let stale = pins
            .iter()
            .filter(|pin| {
                !data.contains_key(&pin.conversation_id)
                    && !protected.contains(&pin.conversation_id)
            })
            .map(|pin| pin.conversation_id.clone())
            .collect::<Vec<_>>();
        if prune_stale_pins(&mut state, &rt.pins, &binding, &stale, token.generation).is_err() {
            return;
        }
        captured_pin_epoch = state.pin_epoch;
    }
    let wanted: HashMap<String, (Pin, HeadData)> = pins
        .into_iter()
        .filter_map(|pin| {
            data.get(&pin.conversation_id)
                .cloned()
                .map(|head| (pin.conversation_id.clone(), (pin, head)))
        })
        .collect();
    let visible: HashSet<String> = wanted
        .keys()
        .filter(|id| {
            app.get_webview_window(&format!("{}{}", tray::COMPOSER_PREFIX, id))
                .and_then(|window| window.is_visible().ok())
                .unwrap_or(false)
        })
        .cloned()
        .collect();
    let collapsing: HashSet<String> = wanted
        .keys()
        .filter(|id| {
            crate::lifecycle::collapse_pending(app, &format!("{}{}", tray::COMPOSER_PREFIX, id))
        })
        .cloned()
        .collect();
    let viewed = main_window_focused(app)
        .then(|| app_state.notifications.viewed_conversation())
        .flatten();
    let (to_hide, specs, acknowledgements) = {
        let runtime = runtime(app);
        let Ok(mut state) = runtime.state.lock() else {
            return;
        };
        if !token_matches_state(app, &state, &token) {
            return;
        }
        match reconcile_refresh_state(
            &mut state,
            RefreshInputs {
                generation: token.generation,
                pin_epoch: captured_pin_epoch,
                wanted,
                protected: &protected,
                visible: &visible,
                collapsing: &collapsing,
                viewed: viewed.as_deref(),
            },
        ) {
            RefreshReconcile::StalePinEpoch => return,
            RefreshReconcile::Applied {
                to_hide,
                specs,
                acknowledgements,
            } => (to_hide, specs, acknowledgements),
        }
    };

    for id in acknowledgements {
        persist_acknowledgement(app, &token, &id);
    }
    for id in to_hide {
        let hide_id = id.clone();
        let _ = on_main_if_current(app, token.clone(), move |app| {
            let superseded = runtime(app)
                .state
                .lock()
                .is_ok_and(|state| hide_superseded(&state, &hide_id));
            if superseded {
                return Ok(());
            }
            crate::close_media_viewers_for_parent(
                app,
                &format!("{}{}", tray::COMPOSER_PREFIX, hide_id),
            );
            windows::hide_head(app, &hide_id)
        })
        .await;
    }
    for HeadDisplay {
        mut spec,
        shown,
        instance,
    } in specs
    {
        let spec_id = spec.conversation_id.clone();
        let result = on_main_if_current(app, token.clone(), move |app| {
            if shown {
                if let Ok(state) = runtime(app).state.lock() {
                    spec.typing = state.typing.displayed(&spec.conversation_id);
                    if let Some(head) = state.heads.get(&spec.conversation_id) {
                        spec.send_failed = state
                            .send_failures
                            .displayed(&spec.conversation_id, head.failed_message.as_deref());
                    }
                }
                return Some(windows::update_head(app, &spec));
            }
            let flags = runtime(app).state.lock().ok().and_then(|mut state| {
                current_display_flags(
                    &mut state,
                    &spec.conversation_id,
                    instance,
                    captured_pin_epoch,
                )
            });
            let (typing, send_failed) = flags?;
            spec.typing = typing;
            spec.send_failed = send_failed;
            Some(windows::show_head(app, &spec, callback(app)))
        })
        .await;
        if !shown && matches!(result, Ok(Some(Some(Ok(()))))) {
            let _ = runtime(app).state.lock().map(|mut state| {
                mark_display_shown(&mut state, &spec_id, instance);
            });
        }
    }
    update_tray_menu(app, Some(&token)).await;
}

struct RefreshInputs<'a> {
    generation: u64,
    pin_epoch: u64,
    wanted: HashMap<String, (Pin, HeadData)>,
    protected: &'a HashSet<String>,
    visible: &'a HashSet<String>,
    collapsing: &'a HashSet<String>,
    viewed: Option<&'a str>,
}

enum RefreshReconcile {
    StalePinEpoch,
    Applied {
        to_hide: Vec<String>,
        specs: Vec<HeadDisplay>,
        acknowledgements: Vec<String>,
    },
}

struct HeadDisplay {
    spec: HeadSpec,
    shown: bool,
    instance: u64,
}

/// Returns current display flags unless the pin epoch or head instance changed; stale pins requeue.
fn current_display_flags(
    state: &mut RuntimeState,
    id: &str,
    instance: u64,
    pin_epoch: u64,
) -> Option<(bool, bool)> {
    if state.pin_epoch != pin_epoch {
        state.queued = true;
        return None;
    }
    let head = state
        .heads
        .get(id)
        .filter(|head| head.instance == instance)?;
    Some((
        state.typing.displayed(id),
        state
            .send_failures
            .displayed(id, head.failed_message.as_deref()),
    ))
}

/// Records that this refresh showed the head, unless another entry replaced it.
fn mark_display_shown(state: &mut RuntimeState, id: &str, instance: u64) {
    if let Some(head) = state
        .heads
        .get_mut(id)
        .filter(|head| head.instance == instance)
    {
        head.shown = true;
    }
}

/// Checks whether a dropped head was recreated before its hide ran.
fn hide_superseded(state: &RuntimeState, id: &str) -> bool {
    state.heads.contains_key(id)
}

fn reconcile_refresh_state(
    state: &mut RuntimeState,
    inputs: RefreshInputs<'_>,
) -> RefreshReconcile {
    if state.pin_epoch != inputs.pin_epoch {
        state.queued = true;
        return RefreshReconcile::StalePinEpoch;
    }
    let RefreshInputs {
        generation,
        wanted,
        protected,
        visible,
        collapsing,
        viewed,
        ..
    } = inputs;
    let to_hide = state
        .heads
        .keys()
        .filter(|id| {
            !wanted.contains_key(*id)
                && !protected.contains(*id)
                && !state.is_pending_popout(id, generation)
        })
        .cloned()
        .collect::<Vec<_>>();
    for id in &to_hide {
        state.heads.remove(id);
        state.send_failures.forget(id);
    }
    let mut specs = Vec::with_capacity(wanted.len());
    let mut acknowledgements = Vec::new();
    for (id, (pin, head)) in wanted {
        let existing = state.heads.get(&id).cloned();
        let previous_failed = existing.as_ref().is_some_and(|active| {
            state
                .send_failures
                .displayed(&id, active.failed_message.as_deref())
        });
        state
            .send_failures
            .seed(&id, pin.acknowledged_failure.as_deref());
        let scope = viewing_scope(
            existing.as_ref().is_some_and(|active| active.panel) && visible.contains(&id),
            collapsing.contains(&id),
            viewed == Some(id.as_str()),
        );
        let acknowledged = if let Some(scope) = scope {
            if let Some(message) = head.failed_message.as_ref() {
                if state.send_failures.acknowledged.get(&id) != Some(message) {
                    acknowledgements.push(id.clone());
                }
            }
            state
                .send_failures
                .acknowledge_for_scope(&id, head.failed_message.as_deref(), scope)
        } else {
            false
        };
        if let Some(active) = existing.as_ref() {
            state
                .typing
                .end_linger_on_unread_change(&id, active.unread, head.unread);
        }
        let position = existing
            .as_ref()
            .map(|active| active.position.clone())
            .unwrap_or(pin.position);
        let instance = existing
            .as_ref()
            .map_or_else(|| state.new_head_instance(), |active| active.instance);
        let active = adopt_active_head(existing.as_ref(), position, generation, instance, &head);
        let send_failed = state
            .send_failures
            .displayed(&id, active.failed_message.as_deref());
        let shown = existing.as_ref().is_some_and(|active| active.shown);
        let changed = !shown
            || existing.as_ref().is_some_and(|active| {
                active.glyph != head.glyph
                    || active.color != head.color
                    || active.label != head.label
                    || active.unread != head.unread
                    || active.failed_message != head.failed_message
            })
            || previous_failed != send_failed;
        if changed || acknowledged {
            specs.push(HeadDisplay {
                spec: head_spec(&state.typing, &state.send_failures, &id, &active),
                shown,
                instance,
            });
        }
        state.heads.insert(id, active);
    }
    RefreshReconcile::Applied {
        to_hide,
        specs,
        acknowledgements,
    }
}

fn collect_redirects(
    ids: HashSet<String>,
    mut lookup: impl FnMut(ConversationId) -> BridgeResult<Option<ConversationId>>,
) -> (Vec<(String, String)>, HashSet<String>) {
    let mut redirects = Vec::new();
    let mut protected = HashSet::new();
    for id in ids {
        let Ok(source) = ConversationId::from_str(&id) else {
            continue;
        };
        match lookup(source) {
            Ok(Some(target)) if source != target => redirects.push((id, target.to_string())),
            Err(_) => {
                protected.insert(id);
            }
            _ => {}
        }
    }
    (redirects, protected)
}

fn resolve_heads(
    session: &Arc<crate::session::Session>,
    wanted: &HashSet<String>,
    photos: &PhotoCache,
) -> BridgeResult<Option<Vec<HeadData>>> {
    if !session_displayable(session)? {
        return Ok(None);
    }
    if wanted.is_empty() {
        return Ok(Some(Vec::new()));
    }
    let tone_overrides = unlocked_tone_overrides(session)?;
    let conversations = session.client.list_conversations().map_err(core_error)?;
    let drafts = session.client.compose_drafts().map_err(core_error)?;
    let drafts_by_conversation = drafts
        .iter()
        .map(|draft| (draft.conversation_id, draft))
        .collect::<HashMap<_, _>>();
    let mut raw_heads = Vec::with_capacity(wanted.len());
    let mut emitted_ids = HashSet::with_capacity(wanted.len());
    for conversation in conversations {
        let id = conversation.conversation_id.to_string();
        if !wanted.contains(&id) {
            continue;
        }
        let latest = session
            .client
            .latest_message(conversation.conversation_id)
            .map_err(core_error)?;
        let failed_message = head_failure(session, conversation.conversation_id, latest.as_ref())?;
        let name = latest
            .as_ref()
            .map(crate::dto::counterpart)
            .or_else(|| {
                drafts_by_conversation
                    .get(&conversation.conversation_id)
                    .map(|draft| draft.recipients.join(", "))
            })
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "Conversation".into());
        let participants = session
            .client
            .mms_reply_context(conversation.conversation_id)
            .ok()
            .map(|context| context.recipients);
        raw_heads.push(RawHead {
            id: id.clone(),
            name,
            participants,
            stored: true,
            draft_recipients: drafts_by_conversation
                .get(&conversation.conversation_id)
                .map(|draft| draft.recipients.clone()),
            draft_name: None,
            recipientless: false,
            unread: conversation.unread_count,
            failed_message,
            nickname: conversation.nickname,
        });
        emitted_ids.insert(id);
    }
    for draft in drafts {
        let id = draft.conversation_id.to_string();
        if !wanted.contains(&id) || emitted_ids.contains(&id) {
            continue;
        }
        let name = draft.recipients.join(", ");
        raw_heads.push(RawHead {
            id: id.clone(),
            name,
            participants: Some(draft.recipients.clone()),
            stored: false,
            draft_recipients: None,
            draft_name: draft.group_name.clone(),
            recipientless: draft.recipients.is_empty(),
            unread: 0,
            failed_message: None,
            nickname: None,
        });
        emitted_ids.insert(id);
    }
    Ok(Some(resolve_raw_heads(
        session,
        raw_heads,
        photos,
        &tone_overrides,
    )))
}

fn resolve_one(
    session: &Arc<crate::session::Session>,
    conversation: ConversationId,
    photos: &PhotoCache,
) -> BridgeResult<HeadData> {
    if !session_displayable(session)? {
        return Err(BridgeError::new(
            "session-unavailable",
            "The local account is no longer available for floating conversations.",
        ));
    }
    let tone_overrides = unlocked_tone_overrides(session)?;
    let draft = session
        .client
        .compose_draft_for_conversation(conversation)
        .map_err(core_error)?
        .map(|(draft, _)| draft);
    if let Some(projection) = session
        .client
        .single_conversation_projection(conversation)
        .map_err(core_error)?
    {
        let latest_for_failure = if projection
            .latest
            .as_ref()
            .is_some_and(|latest| latest.direction == Direction::Outgoing)
        {
            session
                .client
                .latest_message(conversation)
                .map_err(core_error)?
        } else {
            None
        };
        let failed_message = head_failure(session, conversation, latest_for_failure.as_ref())?;
        let name = projection
            .latest
            .as_ref()
            .map(crate::session::latest_counterpart)
            .or_else(|| draft.as_ref().map(|draft| draft.recipients.join(", ")))
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "Conversation".into());
        return Ok(resolve_one_raw_head(
            session,
            RawHead {
                id: conversation.to_string(),
                name,
                participants: projection.mms_recipients,
                stored: true,
                draft_recipients: draft.map(|draft| draft.recipients),
                draft_name: None,
                recipientless: false,
                unread: projection.summary.unread_count,
                failed_message,
                nickname: projection.summary.nickname.clone(),
            },
            photos,
            &tone_overrides,
        ));
    }
    if let Some(draft) = draft {
        let name = draft.recipients.join(", ");
        return Ok(resolve_one_raw_head(
            session,
            RawHead {
                id: conversation.to_string(),
                name,
                participants: Some(draft.recipients.clone()),
                stored: false,
                draft_recipients: None,
                draft_name: draft.group_name.clone(),
                recipientless: draft.recipients.is_empty(),
                unread: 0,
                failed_message: None,
                nickname: None,
            },
            photos,
            &tone_overrides,
        ));
    }
    Err(BridgeError::new(
        "not-found",
        "The conversation is not available locally.",
    ))
}

fn resolve_raw_heads(
    session: &crate::session::Session,
    heads: Vec<RawHead>,
    photos: &PhotoCache,
    tone_overrides: &BTreeMap<String, u8>,
) -> Vec<HeadData> {
    let tray_groups: Vec<_> = heads.iter().map(|head| tray_group(session, head)).collect();
    let mut addresses = heads
        .iter()
        .flat_map(raw_addresses)
        .map(|address| (address, None))
        .collect::<Vec<_>>();
    for group in tray_groups.iter().flatten() {
        addresses.extend(
            group
                .recent_senders
                .iter()
                .cloned()
                .map(|address| (address, None)),
        );
    }
    for group in tray_groups.iter().flatten() {
        addresses.extend(group.members.iter().cloned().map(|address| (address, None)));
    }
    let resolved = crate::contacts::resolve_addresses(&session.client, &addresses);
    heads
        .into_iter()
        .zip(tray_groups)
        .map(|(head, group)| {
            resolve_raw_head(
                session,
                head,
                group.as_ref(),
                &resolved,
                photos,
                tone_overrides,
            )
        })
        .collect()
}

fn resolve_one_raw_head(
    session: &crate::session::Session,
    head: RawHead,
    photos: &PhotoCache,
    tone_overrides: &BTreeMap<String, u8>,
) -> HeadData {
    resolve_raw_heads(session, vec![head], photos, tone_overrides)
        .pop()
        .expect("one head")
}

struct TrayGroup {
    name: Option<String>,
    members: Vec<String>,
    recent_senders: Vec<String>,
    authoritative: bool,
}

fn tray_roster(roster: Option<&[String]>, fallback: &[String]) -> Vec<String> {
    roster
        .filter(|members| !members.is_empty())
        .unwrap_or(fallback)
        .to_vec()
}

fn tray_group(session: &crate::session::Session, head: &RawHead) -> Option<TrayGroup> {
    let id = head
        .stored
        .then(|| ConversationId::from_str(&head.id).ok())
        .flatten();
    let view = id.and_then(|id| session.client.group_view(id).ok().flatten());
    let mut group = tray_group_source(view, head)?;
    if group.authoritative && crate::tray_label::has_group_name(group.name.as_deref()) {
        return Some(group);
    }
    let activity = id
        .filter(|_| {
            group.members.len() >= 2 && !crate::tray_label::has_group_name(group.name.as_deref())
        })
        .and_then(|id| {
            session
                .client
                .group_member_activity(id, &group.members)
                .ok()
        });
    if let Some(activity) = activity {
        group.members = activity.members;
        group.recent_senders = activity.recent_senders;
    } else if let Ok(members) = session.client.distinct_group_members(&group.members) {
        group.members = members;
    }
    if !group.authoritative && group.members.len() < 2 {
        group.name = None;
    }
    Some(group)
}

fn tray_group_source(
    view: Option<peppy_client_core::GroupView>,
    head: &RawHead,
) -> Option<TrayGroup> {
    let name = match &view {
        Some(view) => view.name.clone(),
        None => head.draft_name.clone(),
    };
    let authoritative = view.is_some();
    if authoritative && crate::tray_label::has_group_name(name.as_deref()) {
        return Some(TrayGroup {
            name,
            members: Vec::new(),
            recent_senders: Vec::new(),
            authoritative,
        });
    }
    let fallback = head
        .participants
        .as_ref()
        .filter(|members| !members.is_empty())
        .or(head
            .draft_recipients
            .as_ref()
            .filter(|members| !members.is_empty()))
        .cloned()
        .unwrap_or_else(|| raw_addresses(head));
    let members = tray_roster(view.as_ref().map(|view| view.members.as_slice()), &fallback);
    if !authoritative && members.len() < 2 {
        return None;
    }
    Some(TrayGroup {
        name,
        members,
        recent_senders: Vec::new(),
        authoritative,
    })
}

fn raw_addresses(head: &RawHead) -> Vec<String> {
    if head.recipientless {
        return Vec::new();
    }
    head.participants
        .as_ref()
        .filter(|participants| !participants.is_empty())
        .cloned()
        .unwrap_or_else(|| {
            head.name
                .split(", ")
                .filter(|address| !address.is_empty())
                .map(str::to_owned)
                .collect()
        })
}

fn resolve_raw_head(
    session: &crate::session::Session,
    head: RawHead,
    group: Option<&TrayGroup>,
    resolved: &HashMap<String, crate::contacts::Resolved>,
    photos: &PhotoCache,
    tone_overrides: &BTreeMap<String, u8>,
) -> HeadData {
    let avatar = conversation_avatar(
        &head.id,
        &head.name,
        head.participants.as_deref(),
        head.recipientless,
    );
    let addresses = raw_addresses(&head);
    let single_address = addresses.first().map(String::as_str);
    let resolved_face = matches!(avatar.kind, AvatarKind::Person)
        .then(|| {
            single_address.and_then(|address| {
                resolved.get(address).map(|contact| ResolvedFace {
                    display_name: contact.display_name.clone(),
                    photo: contact
                        .photo
                        .filter(|id| {
                            session
                                .client
                                .attachment_info(*id)
                                .is_ok_and(|info| info.state.is_local())
                        })
                        .and_then(|id| cached_photo(session, id, photos)),
                })
            })
        })
        .flatten();
    let group_addresses = addresses
        .iter()
        .map(|address| {
            resolved
                .get(address)
                .map(|contact| contact.display_name.clone())
                .unwrap_or_else(|| address.clone())
        })
        .collect::<Vec<_>>();
    let (glyph, label) = head_face(
        avatar.kind,
        resolved_face,
        single_address,
        &group_addresses,
        head.recipientless,
    );
    // A personal nickname titles the head; the avatar above still derives from the original.
    let nickname = head.nickname.filter(|nickname| !nickname.is_empty());
    let shared_group_name = group
        .and_then(|group| group.name.as_deref())
        .map(crate::tray_label::clean)
        .filter(|name| !name.is_empty());
    let tray_name = group
        .filter(|group| {
            crate::tray_label::has_group_name(group.name.as_deref())
                || group
                    .members
                    .iter()
                    .any(|address| !address.trim().is_empty())
        })
        .map(|group| {
            if !group.authoritative && group.members.len() == 1 {
                let address = &group.members[0];
                return resolved
                    .get(address)
                    .map(|contact| contact.display_name.clone())
                    .unwrap_or_else(|| address.clone());
            }
            let members = group
                .members
                .iter()
                .map(|address| crate::tray_label::GroupMember {
                    address: address.clone(),
                    display_name: resolved
                        .get(address)
                        .map(|contact| contact.display_name.clone())
                        .unwrap_or_else(|| address.clone()),
                })
                .collect::<Vec<_>>();
            crate::tray_label::group_label(group.name.as_deref(), &members, &group.recent_senders)
        })
        .unwrap_or_else(|| label.clone());
    HeadData {
        id: head.id,
        name: nickname.clone().unwrap_or(tray_name),
        label: nickname.or(shared_group_name).unwrap_or(label),
        color: crate::head_palette::head_color(
            tone_overrides
                .get(&avatar.seed)
                .copied()
                .map(usize::from)
                .unwrap_or_else(|| palette_index(&avatar.seed)),
        ),
        glyph,
        unread: head.unread,
        failed_message: head.failed_message,
    }
}

fn cached_photo(
    session: &crate::session::Session,
    id: peppy_client_core::AttachmentId,
    photos: &PhotoCache,
) -> Option<HeadPhoto> {
    session.check_attachment_distribution(id).ok()?;
    let epoch = {
        let cache = photos.lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some(photo) = cache.entries.get(&id) {
            return photo.clone();
        }
        cache.epoch
    };
    let photo = crate::contacts::local_photo_bytes(session, id).and_then(|bytes| {
        avatar_rgba(&bytes, 96).map(|(edge, rgba)| HeadPhoto {
            edge,
            rgba: Arc::from(rgba),
        })
    });
    let mut cache = photos.lock().unwrap_or_else(|poison| poison.into_inner());
    if cache.epoch != epoch {
        return photo;
    }
    if cache.entries.len() >= 16 {
        cache.clear();
    }
    cache.entries.insert(id, photo.clone());
    photo
}

fn clear_photos(app: &AppHandle) {
    runtime(app)
        .photos
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clear();
}

fn head_face(
    kind: AvatarKind,
    resolved: Option<ResolvedFace>,
    single_address: Option<&str>,
    group_addresses: &[String],
    recipientless: bool,
) -> (HeadGlyph, String) {
    let generic_label = if recipientless {
        "New message"
    } else {
        "Conversation"
    };
    if matches!(kind, AvatarKind::Group) {
        return (HeadGlyph::Group, group_addresses.join(", "));
    }
    match resolved {
        Some(ResolvedFace {
            display_name,
            photo: Some(photo),
        }) => (HeadGlyph::Photo(photo), display_name),
        Some(ResolvedFace {
            display_name,
            photo: None,
        }) => {
            let glyph = initials(&display_name, 2);
            if glyph.is_empty() {
                (HeadGlyph::Person, display_name)
            } else {
                (HeadGlyph::Initials(glyph), display_name)
            }
        }
        None => (
            HeadGlyph::Person,
            single_address.unwrap_or(generic_label).to_owned(),
        ),
    }
}

fn session_displayable(session: &crate::session::Session) -> BridgeResult<bool> {
    // Heads display the same local data as the main window. Sync key state
    // controls transport decryption, not access to an already-open database.
    if session.cancel.is_cancelled() {
        return Ok(false);
    }
    let status = session
        .status
        .lock()
        .map_err(|_| BridgeError::host_state())?;
    Ok(!status.revoked && !session.cancel.is_cancelled())
}

fn session_revoked(session: &crate::session::Session) -> bool {
    session.status.lock().is_ok_and(|status| status.revoked)
}

fn admitted_refresh_session(
    binding: &Binding,
    admitted: BridgeResult<Option<Arc<crate::session::Session>>>,
) -> RefreshVisibility<Arc<crate::session::Session>> {
    match admitted {
        Ok(Some(session)) if session.binding == *binding && !session_revoked(&session) => {
            RefreshVisibility::Continue(session)
        }
        Ok(None)
        | Ok(Some(_))
        | Err(BridgeError {
            code: "revoked", ..
        }) => RefreshVisibility::Clear,
        Err(_) => RefreshVisibility::Preserve {
            clear_recents: false,
        },
    }
}

async fn resolved_refresh_visibility<T, R, V>(
    session: &Arc<crate::session::Session>,
    resolution: R,
    revalidated: V,
) -> RefreshVisibility<T>
where
    R: std::future::Future<Output = BridgeResult<Option<T>>>,
    V: std::future::Future<Output = RefreshRevalidation>,
{
    match resolution.await {
        Ok(Some(data)) => match revalidated.await {
            RefreshRevalidation::Current => RefreshVisibility::Continue(data),
            RefreshRevalidation::Clear => RefreshVisibility::Clear,
            RefreshRevalidation::Stale if session_revoked(session) => RefreshVisibility::Clear,
            RefreshRevalidation::Stale => RefreshVisibility::Preserve {
                clear_recents: false,
            },
        },
        Ok(None) => RefreshVisibility::Clear,
        Err(_) => RefreshVisibility::Preserve {
            clear_recents: true,
        },
    }
}

fn unlocked_tone_overrides(
    session: &crate::session::Session,
) -> BridgeResult<BTreeMap<String, u8>> {
    let keys = session.client.key_status().map_err(core_error)?;
    if keys
        .active_epoch
        .is_some_and(|epoch| keys.unlocked_epochs.contains(&epoch))
    {
        session.client.conversation_tones().map_err(core_error)
    } else {
        Ok(BTreeMap::new())
    }
}

fn begin_binding(
    app: &AppHandle,
    binding: Binding,
    session: Arc<crate::session::Session>,
) -> BridgeResult<(RuntimeToken, Vec<String>, bool)> {
    let runtime = runtime(app);
    let mut state = runtime
        .state
        .lock()
        .map_err(|_| BridgeError::host_state())?;
    if state.stopped {
        return Err(BridgeError::new(
            "heads",
            "Floating conversations are stopping.",
        ));
    }
    let binding_changed = state.binding.as_ref() != Some(&binding);
    let session_changed = state
        .session
        .as_ref()
        .is_none_or(|previous| !Arc::ptr_eq(previous, &session));
    let generation = {
        let app_state = app.state::<AppState>();
        let mut fence = app_state
            .head_generation
            .lock()
            .map_err(|_| BridgeError::host_state())?;
        if binding_changed {
            fence.invalidate()
        } else {
            fence.current()
        }
    };
    // A replaced session takes its pending typing with it: its linger timers carry the old token
    // and would bail, so the entries must go now, and heads that kept a pill get a native clear.
    let replaced = binding_changed || session_changed || state.generation != generation;
    let stale = if binding_changed || state.generation != generation {
        let stale = state.heads.keys().cloned().collect();
        state.generation = generation;
        state.binding = Some(binding.clone());
        state.heads.clear();
        state.layout_cache.clear(); // Clear cache on binding change (N2)
        stale
    } else {
        Vec::new()
    };
    let typing_cleared = state.typing.reset_for_replacement(replaced);
    let failures_cleared = if replaced {
        let ids = state.heads.keys().cloned().collect::<Vec<_>>();
        state.send_failures.clear();
        ids
    } else {
        Vec::new()
    };
    if binding_changed || session_changed {
        state.recent_entries = None;
    }
    state.session = Some(session.clone());
    let token = RuntimeToken {
        binding,
        generation: state.generation,
        session,
    };
    drop(state);
    if binding_changed || session_changed {
        clear_photos(app);
    }
    for id in typing_cleared {
        push_typing_update(app, token.clone(), id);
    }
    for id in failures_cleared {
        push_typing_update(app, token.clone(), id);
    }
    Ok((token, stale, binding_changed || session_changed))
}

async fn revalidate_after_await(app: &AppHandle, token: &RuntimeToken) -> bool {
    if !token_valid_sync(app, token) {
        return false;
    }
    let current = match app.state::<AppState>().session().await {
        Ok(Some(session)) => session,
        _ => return false,
    };
    if !Arc::ptr_eq(&current, &token.session) || current.binding != token.binding {
        return false;
    }
    crate::sync::blocking({
        let session = current.clone();
        move || session_displayable(&session)
    })
    .await
    .unwrap_or(false)
}

fn token_matches_state(app: &AppHandle, state: &RuntimeState, token: &RuntimeToken) -> bool {
    !state.stopped
        && state.generation == token.generation
        && state.binding.as_ref() == Some(&token.binding)
        && app
            .state::<AppState>()
            .head_generation
            .lock()
            .ok()
            .is_some_and(|fence| fence.accepts(token.generation))
}

fn token_valid_sync(app: &AppHandle, token: &RuntimeToken) -> bool {
    if token.session.cancel.is_cancelled() {
        return false;
    }
    if session_revoked(&token.session) {
        return false;
    }
    if app
        .state::<AppState>()
        .config()
        .ok()
        .and_then(|config| config.active_binding().cloned())
        .as_ref()
        != Some(&token.binding)
    {
        return false;
    }
    runtime(app)
        .state
        .lock()
        .ok()
        .is_some_and(|state| token_matches_state(app, &state, token))
}

async fn on_main_if_current<T, F>(
    app: &AppHandle,
    token: RuntimeToken,
    operation: F,
) -> BridgeResult<Option<T>>
where
    T: Send + 'static,
    F: FnOnce(&AppHandle) -> T + Send + 'static,
{
    let handle = app.clone();
    let (sender, receiver) = oneshot::channel();
    app.run_on_main_thread(move || {
        let result = token_valid_sync(&handle, &token).then(|| operation(&handle));
        let _ = sender.send(result);
    })
    .map_err(|_| BridgeError::new("heads", "Could not schedule floating conversation UI."))?;
    receiver
        .await
        .map_err(|_| BridgeError::new("heads", "Floating conversation UI did not respond."))
}

async fn on_main<T, F>(app: &AppHandle, operation: F) -> BridgeResult<T>
where
    T: Send + 'static,
    F: FnOnce(&AppHandle) -> T + Send + 'static,
{
    let handle = app.clone();
    let (sender, receiver) = oneshot::channel();
    app.run_on_main_thread(move || {
        let _ = sender.send(operation(&handle));
    })
    .map_err(|_| BridgeError::new("heads", "Could not schedule floating conversation UI."))?;
    receiver
        .await
        .map_err(|_| BridgeError::new("heads", "Floating conversation UI did not respond."))
}

fn callback(app: &AppHandle) -> HeadCallback {
    let app = app.clone();
    Arc::new(move |event| match event {
        HeadEvent::Moved {
            conversation_id,
            generation,
            position,
            frame,
            settled,
        } => handle_moved_inline(&app, conversation_id, generation, position, frame, settled),
        HeadEvent::Activate {
            conversation_id,
            generation,
        } => {
            let _ = runtime(&app).actions.send(RuntimeAction::Activate {
                conversation_id,
                generation,
                mode: ActivationMode::Toggle,
            });
        }
        HeadEvent::Dismiss {
            conversation_id,
            generation,
        } => {
            let _ = runtime(&app).actions.send(RuntimeAction::Dismiss {
                conversation_id,
                generation,
            });
        }
    })
}

fn handle_moved_inline(
    app: &AppHandle,
    conversation_id: String,
    generation: u64,
    position: HeadPosition,
    frame: HeadFrame,
    settled: bool,
) {
    let Ok(_operation) = crate::admit_update_operation(&app.state::<AppState>()) else {
        return;
    };
    let valid = {
        let runtime = runtime(app);
        let Ok(mut state) = runtime.state.lock() else {
            return;
        };
        if state.stopped
            || state.generation != generation
            || !app
                .state::<AppState>()
                .head_generation
                .lock()
                .ok()
                .is_some_and(|fence| fence.accepts(generation))
        {
            return;
        }
        let Some(head) = state.heads.get_mut(&conversation_id) else {
            return;
        };
        if head.generation != generation {
            return;
        }
        head.position = position.clone();
        head.frame = Some(frame.clone());
        true
    };
    if valid {
        tray::place_head_panel(app, &conversation_id, &frame);
        if settled {
            let _ = runtime(app).actions.send(RuntimeAction::PersistMove {
                conversation_id,
                generation,
                position,
            });
        }
    }
}

async fn handle_action(app: &AppHandle, action: RuntimeAction) {
    let recent_action = matches!(
        action,
        RuntimeAction::Activate {
            mode: ActivationMode::ExpandOrFocus,
            ..
        }
    );
    let Ok(_operation) = crate::admit_update_operation(&app.state::<AppState>()) else {
        if recent_action {
            show_main_fallback(app).await;
        }
        return;
    };
    match action {
        RuntimeAction::Activate {
            conversation_id,
            generation,
            mode,
        } => {
            if recent_activation_failed(
                mode,
                activate(app, &conversation_id, generation, mode).await,
            ) {
                show_main_fallback(app).await;
            }
        }
        RuntimeAction::Dismiss {
            conversation_id,
            generation,
        } => {
            if let Err(error) = dismiss_generation(app, &conversation_id, generation).await {
                let message = error.message;
                let _ = on_main(app, move |app| {
                    crate::dialogs::inform(app, "Could not dismiss conversation", &message)
                })
                .await;
            }
        }
        RuntimeAction::PersistMove {
            conversation_id,
            generation,
            position,
        } => {
            let binding = {
                let runtime = runtime(app);
                let Ok(state) = runtime.state.lock() else {
                    return;
                };
                if state.stopped
                    || state.generation != generation
                    || !state.heads.get(&conversation_id).is_some_and(|head| {
                        head.generation == generation
                            && head.position.x == position.x
                            && head.position.y == position.y
                    })
                {
                    return;
                }
                state.binding.clone()
            };
            if let Some(binding) = binding {
                let _ =
                    runtime(app)
                        .pins
                        .update_position(&binding, &conversation_id, position.clone());
                if let Ok(new_layout) =
                    runtime(app)
                        .layouts
                        .save_head(&binding, &conversation_id, position)
                {
                    update_layout_cache(
                        app,
                        &binding,
                        generation,
                        &conversation_id,
                        Some(new_layout),
                    );
                }
            }
        }
    }
}

fn recent_activation_failed(mode: ActivationMode, activated: bool) -> bool {
    matches!(mode, ActivationMode::ExpandOrFocus) && !activated
}

async fn activate(
    app: &AppHandle,
    conversation_id: &str,
    generation: u64,
    mode: ActivationMode,
) -> bool {
    let _window_permit = match crate::lifecycle::permit_window_creation(app) {
        Ok(permit) => permit,
        Err(_) => return false,
    };
    let (binding, frame) = {
        let runtime = runtime(app);
        let Ok(state) = runtime.state.lock() else {
            return false;
        };
        if state.stopped || state.generation != generation {
            return false;
        }
        let Some(head) = state.heads.get(conversation_id) else {
            return false;
        };
        if head.generation != generation {
            return false;
        }
        let Some(binding) = state.binding.clone() else {
            return false;
        };
        (binding, head.frame.clone())
    };
    let session = match app.state::<AppState>().session().await {
        Ok(Some(session)) if session.binding == binding => session,
        _ => return false,
    };
    let token = RuntimeToken {
        binding,
        generation,
        session,
    };
    if !revalidate_after_await(app, &token).await {
        return false;
    }
    if load_layout_cache(app, &token, conversation_id)
        .await
        .is_err()
    {
        return false;
    }
    {
        let rt = runtime(app);
        let Ok(mut state) = rt.state.lock() else {
            return false;
        };
        if !token_matches_state(app, &state, &token) {
            return false;
        }
        let Some(head) = state.heads.get_mut(conversation_id) else {
            return false;
        };
        if head.generation != generation {
            return false;
        }
        head.panel = true;
    }
    let Ok(conversation) = ConversationId::from_str(conversation_id) else {
        return false;
    };
    let id = conversation_id.to_owned();
    let recent_binding = token.binding.clone();
    let stage_session = token.session.clone();
    let result = on_main_if_current(app, token.clone(), move |app| {
        let label = format!("{}{}", tray::COMPOSER_PREFIX, id);
        if app
            .get_webview_window(&label)
            .and_then(|window| window.is_visible().ok())
            .unwrap_or(false)
        {
            match mode {
                ActivationMode::Toggle => ActivationUi::Collapse(crate::lifecycle::request_window(
                    app,
                    &label,
                    crate::lifecycle::Action::Collapse,
                )),
                ActivationMode::ExpandOrFocus => ActivationUi::Focus(
                    app.get_webview_window(&label)
                        .ok_or_else(|| {
                            BridgeError::new("not-found", "The conversation panel is unavailable.")
                        })
                        .and_then(|window| {
                            crate::window_chrome::show_when_ready(&window).map_err(|_| {
                                BridgeError::new(
                                    "heads",
                                    "Could not focus the floating conversation.",
                                )
                            })
                        }),
                ),
            }
        } else {
            let opened = tray::open_head_panel(app, conversation, Some(stage_session)).map(|_| {
                if let Some(frame) = frame.as_ref() {
                    tray::place_head_panel(app, &id, frame);
                }
            });
            ActivationUi::Expand(opened)
        }
    })
    .await;
    if expansion_failed(&result) {
        set_panel(app, conversation_id, false);
    }
    match result {
        Ok(Some(ActivationUi::Expand(Err(_)))) => false,
        Ok(Some(ActivationUi::Expand(Ok(())))) => {
            acknowledge_failure(app, &token, conversation_id, ViewingScope::Panel);
            app.state::<AppState>()
                .record_recent(&recent_binding, conversation_id);
            let _ = app.emit(STATE_EVENT, ());
            true
        }
        Ok(Some(ActivationUi::Focus(Ok(())))) => {
            acknowledge_failure(app, &token, conversation_id, ViewingScope::Panel);
            let _ = app.emit(STATE_EVENT, ());
            true
        }
        Ok(Some(ActivationUi::Collapse(Ok(())))) => {
            let _ = app.emit(STATE_EVENT, ());
            true
        }
        // Busy/failed collapse keeps panel mode so a later click still uses the
        // draft-safe collapse path. Stale tokens are handled by the fence.
        Ok(Some(ActivationUi::Collapse(Err(_)) | ActivationUi::Focus(Err(_))))
        | Ok(None)
        | Err(_) => false,
    }
}

async fn show_main_fallback(app: &AppHandle) {
    let _ = on_main(app, tray::show_main).await;
}

fn schedule_main_fallback(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move { show_main_fallback(&app).await });
}

/// Re-reads changed pins at popout commit and rejects a previously pinned head that disappeared.
fn pin_at_commit(
    pins: &PinStore,
    binding: &Binding,
    conversation_id: &str,
    persisted: Option<Pin>,
    read_epoch: u64,
    current_epoch: u64,
) -> BridgeResult<Option<Pin>> {
    if read_epoch == current_epoch {
        return Ok(persisted);
    }
    let fresh = pins
        .pins(binding)
        .map_err(|message| BridgeError::new("heads", message))?
        .into_iter()
        .find(|pin| pin.conversation_id == conversation_id);
    if persisted.is_some() && fresh.is_none() {
        return Err(BridgeError::new(
            "heads",
            "The floating conversation changed while it was opening. Try again.",
        ));
    }
    Ok(fresh)
}

pub async fn popout(app: &AppHandle, conversation: ConversationId) -> BridgeResult<PopoutResult> {
    let _operation = crate::admit_update_operation(&app.state::<AppState>())?;
    let app_state = app.state::<AppState>();
    let binding = app_state
        .config()?
        .active_binding()
        .cloned()
        .ok_or_else(BridgeError::no_session)?;
    let session = app_state.require_session().await?;
    if session.binding != binding {
        return Err(BridgeError::no_session());
    }
    let (token, stale, _) = begin_binding(app, binding.clone(), session.clone())?;
    if !stale.is_empty() {
        let _ = on_main_if_current(app, token.clone(), move |app| {
            for id in stale {
                crate::close_media_viewers_for_parent(
                    app,
                    &format!("{}{}", tray::COMPOSER_PREFIX, id),
                );
                let _ = windows::hide_head(app, &id);
            }
        })
        .await?;
    }
    let conversation_id = conversation.to_string();
    let photos = runtime(app).photos.clone();
    let (saved_pin_epoch, saved, head) = crate::sync::blocking({
        let app = app.clone();
        let binding = binding.clone();
        let session = session.clone();
        move || {
            let rt = runtime(&app);
            let (epoch, saved) = saved_pins_at_epoch(&rt.state, &rt.pins, &binding)?;
            let head = resolve_one(&session, conversation, &photos)?;
            Ok::<_, BridgeError>((epoch, saved, head))
        }
    })
    .await?;
    let mut persisted = saved
        .iter()
        .find(|pin| pin.conversation_id == conversation_id)
        .cloned();
    if !revalidate_after_await(app, &token).await {
        return Err(BridgeError::new(
            "session-changed",
            "The active account changed while opening the floating conversation.",
        ));
    }

    let saved_layout = load_layout_cache(app, &token, &head.id).await?;
    let prior = runtime(app)
        .state
        .lock()
        .map_err(|_| BridgeError::host_state())?
        .heads
        .get(&head.id)
        .cloned();
    if pin_limit_reached(
        saved.len(),
        runtime(app)
            .state
            .lock()
            .map_err(|_| BridgeError::host_state())?
            .heads
            .len(),
        persisted.is_some(),
    ) {
        return Err(BridgeError::new(
            "limit",
            "You can pin at most eight floating conversations.",
        ));
    }
    let position = prior
        .as_ref()
        .map(|active| active.position.clone())
        .or_else(|| persisted.as_ref().map(|pin| pin.position.clone()))
        .or_else(|| saved_layout.and_then(|layout| layout.head))
        .unwrap_or_else(|| next_position(saved.len()));
    let spec = {
        let rt = runtime(app);
        let mut state = rt.state.lock().map_err(|_| BridgeError::host_state())?;
        if !token_matches_state(app, &state, &token) {
            return Err(BridgeError::new(
                "session-changed",
                "The active account changed.",
            ));
        }
        persisted = pin_at_commit(
            &rt.pins,
            &binding,
            &head.id,
            persisted,
            saved_pin_epoch,
            state.pin_epoch,
        )?;
        let failed_message = head.failed_message.clone();
        state.send_failures.seed(
            &head.id,
            persisted
                .as_ref()
                .and_then(|pin| pin.acknowledged_failure.as_deref()),
        );
        state
            .send_failures
            .acknowledge(&head.id, failed_message.as_deref());
        let instance = state.new_head_instance();
        state.heads.insert(
            head.id.clone(),
            ActiveHead {
                instance,
                shown: true,
                position: position.clone(),
                frame: prior.as_ref().and_then(|active| active.frame.clone()),
                generation: token.generation,
                panel: true,
                name: head.name,
                glyph: head.glyph,
                color: head.color,
                label: head.label,
                unread: head.unread,
                failed_message: head.failed_message,
            },
        );
        state.begin_pending_popout(&head.id, token.generation);
        head_spec(
            &state.typing,
            &state.send_failures,
            &head.id,
            &state.heads[&head.id],
        )
    };
    let _pending = PopoutGuard {
        app: app.clone(),
        conversation_id: spec.conversation_id.clone(),
        generation: token.generation,
    };
    crate::sync::blocking({
        let app = app.clone();
        let token = token.clone();
        let id = spec.conversation_id.clone();
        move || {
            persist_acknowledgement(&app, &token, &id);
            Ok::<_, BridgeError>(())
        }
    })
    .await?;

    let mut spec_for_ui = spec.clone();
    let native = on_main_if_current(app, token.clone(), move |app| {
        if let Ok(state) = runtime(app).state.lock() {
            spec_for_ui.typing = state.typing.displayed(&spec_for_ui.conversation_id);
            if let Some(head) = state.heads.get(&spec_for_ui.conversation_id) {
                spec_for_ui.send_failed = state
                    .send_failures
                    .displayed(&spec_for_ui.conversation_id, head.failed_message.as_deref());
            }
        }
        windows::show_head(app, &spec_for_ui, callback(app))
    })
    .await?;
    let native_error = match native {
        Some(Ok(())) => None,
        Some(Err(message)) => Some(message),
        None => {
            restore_prior(app, &spec.conversation_id, prior.clone());
            return Err(BridgeError::new(
                "session-changed",
                "The active account changed.",
            ));
        }
    };
    if let Some(message) = native_error {
        restore_prior(app, &spec.conversation_id, prior);
        let _fallback_opened = on_main_if_current(app, token, move |app| {
            tray::open_composer(app, conversation, Some(session))
        })
        .await?;
        return Ok(PopoutResult {
            head_created: false,
            warning: Some(format!(
                "Could not show a floating conversation; opened a composer instead. {message}"
            )),
        });
    }

    let created = persisted.is_none();
    if created {
        let upsert_result = crate::sync::blocking({
            let app = app.clone();
            let binding = binding.clone();
            let pin = Pin {
                conversation_id: spec.conversation_id.clone(),
                position: spec.position.clone(),
                acknowledged_failure: None,
            };
            move || change_pins(&app, |pins| pins.upsert(&binding, pin))
        })
        .await;
        if let Err(error) = upsert_result {
            if prior.is_none() {
                let id = spec.conversation_id.clone();
                let _ = on_main_if_current(app, token.clone(), move |app| {
                    crate::close_media_viewers_for_parent(
                        app,
                        &format!("{}{}", tray::COMPOSER_PREFIX, id),
                    );
                    windows::hide_head(app, &id)
                })
                .await;
            }
            restore_prior(app, &spec.conversation_id, prior);
            return Err(error);
        }
        crate::sync::blocking({
            let app = app.clone();
            let token = token.clone();
            let id = spec.conversation_id.clone();
            move || {
                persist_acknowledgement(&app, &token, &id);
                Ok::<_, BridgeError>(())
            }
        })
        .await?;
    }

    let id = spec.conversation_id.clone();
    let panel_label_for_main = format!("{}{}", tray::COMPOSER_PREFIX, spec.conversation_id);
    let stage_session = session.clone();
    let frame = runtime(app)
        .state
        .lock()
        .ok()
        .and_then(|state| state.heads.get(&id).and_then(|head| head.frame.clone()));
    let panel = on_main_if_current(app, token.clone(), move |app| {
        let created_window = tray::open_head_panel(app, conversation, Some(stage_session))?;
        if let Some(frame) = frame.as_ref() {
            tray::place_head_panel(app, &id, frame);
        }
        if created_window {
            let rx = crate::register_deferred_panel_state_event(app, &panel_label_for_main);
            crate::spawn_deferred_panel_state_event(app.clone(), panel_label_for_main, rx);
        }
        Ok::<_, BridgeError>(created_window)
    })
    .await?;
    let created_window = match panel {
        Some(Ok(opened)) => opened,
        _ => {
            set_panel(app, &spec.conversation_id, false);
            let _ = app.emit(STATE_EVENT, ());
            return match panel {
                Some(Err(error)) => Err(error),
                _ => Err(BridgeError::new(
                    "session-changed",
                    "The active account changed.",
                )),
            };
        }
    };
    app.state::<AppState>()
        .record_recent(&binding, &spec.conversation_id);
    update_tray_menu(app, Some(&token)).await;
    if !created_window {
        let _ = app.emit(STATE_EVENT, ());
    }
    Ok(PopoutResult {
        head_created: created,
        warning: None,
    })
}

fn next_position(count: usize) -> HeadPosition {
    let slot = count.min(MAX_HEADS - 1) as f64;
    HeadPosition {
        monitor: None,
        x: 24.0 + slot * 68.0,
        y: 80.0 + (slot % 3.0) * 12.0,
    }
}

fn restore_prior(app: &AppHandle, conversation_id: &str, prior: Option<ActiveHead>) {
    if let Ok(mut state) = runtime(app).state.lock() {
        if let Some(prior) = prior {
            state.heads.insert(conversation_id.to_owned(), prior);
        } else {
            state.heads.remove(conversation_id);
            state.send_failures.forget(conversation_id);
        }
    }
}

pub async fn dismiss(app: &AppHandle, conversation_id: &str) -> BridgeResult<()> {
    let _operation = crate::admit_update_operation(&app.state::<AppState>())?;
    let generation = runtime(app)
        .state
        .lock()
        .map_err(|_| BridgeError::host_state())?
        .heads
        .get(conversation_id)
        .map(|head| head.generation)
        .ok_or_else(|| BridgeError::new("not-found", "The floating conversation is not open."))?;
    dismiss_generation(app, conversation_id, generation).await
}

/// A deleted local draft cannot retain a floating-head pin or native head.
pub fn forget_deleted_conversation(
    app: &AppHandle,
    binding: &crate::credentials::Binding,
    conversation_id: &str,
) -> BridgeResult<()> {
    let _operation = crate::admit_update_operation(&app.state::<AppState>())?;
    change_pins(app, |pins| pins.remove(binding, conversation_id))?;
    if let Ok(mut state) = runtime(app).state.lock() {
        state.heads.remove(conversation_id);
        state.send_failures.forget(conversation_id);
    }
    let handle = app.clone();
    let id = conversation_id.to_owned();
    let _ = app.run_on_main_thread(move || {
        let _ = windows::hide_head(&handle, &id);
    });
    Ok(())
}

pub(crate) async fn dismiss_generation(
    app: &AppHandle,
    conversation_id: &str,
    generation: u64,
) -> BridgeResult<()> {
    let binding = {
        let rt = runtime(app);
        let state = rt.state.lock().map_err(|_| BridgeError::host_state())?;
        state
            .heads
            .get(conversation_id)
            .filter(|head| head.generation == generation)
            .ok_or_else(|| {
                BridgeError::new("not-found", "The floating conversation is not open.")
            })?;
        state.binding.clone().ok_or_else(BridgeError::no_session)?
    };
    let session = app
        .state::<AppState>()
        .session()
        .await?
        .filter(|session| session.binding == binding)
        .ok_or_else(BridgeError::no_session)?;
    let token = RuntimeToken {
        binding: binding.clone(),
        generation,
        session,
    };
    if !revalidate_after_await(app, &token).await {
        return Err(BridgeError::new(
            "session-changed",
            "The active account changed.",
        ));
    }
    let removed = crate::sync::blocking({
        let app = app.clone();
        let binding = binding.clone();
        let id = conversation_id.to_owned();
        move || change_pins(&app, |pins| pins.remove(&binding, &id))
    })
    .await?;
    let id = conversation_id.to_owned();
    let hidden = on_main_if_current(app, token.clone(), move |app| {
        crate::close_media_viewers_for_parent(app, &format!("{}{}", tray::COMPOSER_PREFIX, id));
        windows::hide_head(app, &id)
    })
    .await?;
    if !matches!(hidden, Some(Ok(()))) {
        if let Some(pin) = removed {
            let _ = crate::sync::blocking({
                let app = app.clone();
                let binding = binding.clone();
                move || change_pins(&app, |pins| pins.upsert(&binding, pin))
            })
            .await;
        }
        return match hidden {
            Some(Err(message)) => Err(BridgeError::new("heads", message)),
            _ => Err(BridgeError::new(
                "session-changed",
                "The active account changed.",
            )),
        };
    }
    if let Ok(mut state) = runtime(app).state.lock() {
        if state
            .heads
            .get(conversation_id)
            .is_some_and(|head| head.generation == generation)
        {
            state.heads.remove(conversation_id);
            state.send_failures.forget(conversation_id);
        }
    }
    let id = conversation_id.to_owned();
    let cleanup = on_main_if_current(app, token.clone(), move |app| {
        let label = format!("{}{}", tray::COMPOSER_PREFIX, id);
        let hidden_composer = app
            .get_webview_window(&label)
            .is_some_and(|window| !window.is_visible().unwrap_or(false));
        tray::set_head_panel(app, &id, false);
        if hidden_composer {
            if let Err(error) =
                crate::lifecycle::request_window(app, &label, crate::lifecycle::Action::Close)
            {
                if let Some(window) = app.get_webview_window(&label) {
                    let _ = crate::window_chrome::recover_window(&window);
                }
                return Err(error);
            }
        }
        Ok(())
    })
    .await?;
    update_tray_menu(app, Some(&token)).await;
    let _ = app.emit(STATE_EVENT, ());
    match cleanup {
        Some(result) => result,
        None => Err(BridgeError::new(
            "session-changed",
            "The active account changed while cleaning up the composer.",
        )),
    }
}

pub fn snapshot(app: &AppHandle, window_label: &str) -> (Vec<String>, bool) {
    let runtime = runtime(app);
    let Ok(state) = runtime.state.lock() else {
        return (Vec::new(), false);
    };
    let panel = tray::composer_conversation(window_label).is_some_and(|id| {
        state
            .heads
            .get(&id.to_string())
            .is_some_and(|head| head.panel)
    });
    let ids = state
        .binding
        .as_ref()
        .and_then(|binding| runtime.pins.pins(binding).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|pin| state.heads.contains_key(&pin.conversation_id))
        .map(|pin| pin.conversation_id)
        .collect();
    (ids, panel)
}

/// Load once before expansion, including activation of a pin restored at startup.
/// Native drag callbacks subsequently consult memory only.
async fn load_layout_cache(
    app: &AppHandle,
    token: &RuntimeToken,
    conversation_id: &str,
) -> BridgeResult<Option<HeadLayout>> {
    let handle = app.clone();
    let binding = token.binding.clone();
    let id = conversation_id.to_owned();
    let layout = crate::sync::blocking(move || {
        Ok(runtime(&handle)
            .layouts
            .layout(&binding, &id)
            .ok()
            .flatten())
    })
    .await?;
    if !revalidate_after_await(app, token).await {
        return Err(BridgeError::new(
            "session-changed",
            "The active account changed.",
        ));
    }
    update_layout_cache(
        app,
        &token.binding,
        token.generation,
        conversation_id,
        layout.clone(),
    );
    Ok(layout)
}

/// Update the cache after a write.
fn update_layout_cache(
    app: &AppHandle,
    binding: &Binding,
    generation: u64,
    conversation_id: &str,
    layout: Option<crate::heads::HeadLayout>,
) {
    if let Ok(mut state) = runtime(app).state.lock() {
        cache_layout(&mut state, binding, generation, conversation_id, layout);
    }
}

fn cache_layout(
    state: &mut RuntimeState,
    binding: &Binding,
    generation: u64,
    id: &str,
    layout: Option<HeadLayout>,
) {
    if state.stopped || state.generation != generation || state.binding.as_ref() != Some(binding) {
        return;
    }
    let cached = state.layout_cache.get(id).and_then(Option::as_ref);
    if cached.is_some_and(|cached| {
        layout
            .as_ref()
            .is_none_or(|new| new.updated < cached.updated)
    }) {
        return;
    }
    state.layout_cache.insert(id.to_owned(), layout);
}

pub fn panel_layout(app: &AppHandle, conversation_id: &str) -> Option<crate::heads::PanelLayout> {
    let runtime = runtime(app);
    let state = runtime.state.lock().ok()?;
    // Check cache first (N2: no disk I/O on follow path)
    if let Some(cached) = state.layout_cache.get(conversation_id) {
        return cached.as_ref().and_then(|layout| layout.panel.clone());
    }
    None
}

pub fn is_panel(app: &AppHandle, window_label: &str) -> bool {
    let Some(id) = tray::composer_conversation(window_label) else {
        return false;
    };
    runtime(app)
        .state
        .lock()
        .ok()
        .and_then(|state| state.heads.get(&id.to_string()).map(|head| head.panel))
        .unwrap_or(false)
}

pub(crate) fn head_generation(app: &AppHandle, conversation_id: &str) -> BridgeResult<u64> {
    runtime(app)
        .state
        .lock()
        .map_err(|_| BridgeError::host_state())?
        .heads
        .get(conversation_id)
        .map(|head| head.generation)
        .ok_or_else(|| BridgeError::new("not-found", "The floating conversation is not open."))
}

pub fn conversation_is_panel(app: &AppHandle, conversation_id: &str) -> bool {
    runtime(app)
        .state
        .lock()
        .ok()
        .and_then(|state| state.heads.get(conversation_id).map(|head| head.panel))
        .unwrap_or(false)
}

/// True while `conversation_id` has a live chat head (collapsed or expanded) for the active
/// binding. Safe to call when the head runtime is not managed (returns false).
pub fn has_head(app: &AppHandle, conversation_id: &str) -> bool {
    app.try_state::<HeadRuntime>()
        .and_then(|runtime| {
            runtime
                .state
                .lock()
                .ok()
                .map(|state| !state.stopped && state.heads.contains_key(conversation_id))
        })
        .unwrap_or(false)
}

/// Opens a tray recent without changing a visible panel's layout or collapsing it.
pub fn open_recent_from_tray(app: &AppHandle, conversation_id: &str) {
    if app
        .state::<AppState>()
        .app_locked
        .load(std::sync::atomic::Ordering::Acquire)
    {
        schedule_main_fallback(app);
        return;
    }
    let Ok(conversation) = ConversationId::from_str(conversation_id) else {
        schedule_main_fallback(app);
        return;
    };
    let Some(runtime) = app.try_state::<HeadRuntime>() else {
        schedule_main_fallback(app);
        return;
    };
    let action = runtime.state.lock().ok().and_then(|state| {
        state
            .heads
            .get(conversation_id)
            .map(|head| RuntimeAction::Activate {
                conversation_id: conversation_id.to_owned(),
                generation: head.generation,
                mode: ActivationMode::ExpandOrFocus,
            })
    });
    if let Some(action) = action {
        if runtime.actions.send(action).is_err() {
            schedule_main_fallback(app);
        }
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let opened = match crate::lifecycle::permit_window_creation(&app) {
            Ok(_permit) => popout(&app, conversation).await,
            Err(error) => Err(error),
        };
        if opened.is_err() {
            show_main_fallback(&app).await;
        }
    });
}

pub fn activate_from_tray(app: &AppHandle, conversation_id: &str) {
    let event = runtime(app).state.lock().ok().and_then(|state| {
        state
            .heads
            .get(conversation_id)
            .map(|head| RuntimeAction::Activate {
                conversation_id: conversation_id.to_owned(),
                generation: head.generation,
                mode: ActivationMode::Toggle,
            })
    });
    if let Some(event) = event {
        let _ = runtime(app).actions.send(event);
    }
}

pub fn dismiss_from_tray(app: &AppHandle, conversation_id: &str) {
    let event = runtime(app).state.lock().ok().and_then(|state| {
        state
            .heads
            .get(conversation_id)
            .map(|head| RuntimeAction::Dismiss {
                conversation_id: conversation_id.to_owned(),
                generation: head.generation,
            })
    });
    if let Some(event) = event {
        let _ = runtime(app).actions.send(event);
    }
}

pub async fn reset(app: &AppHandle) -> BridgeResult<()> {
    let _operation = crate::admit_update_operation(&app.state::<AppState>())?;
    {
        let runtime = runtime(app);
        let mut state = runtime
            .state
            .lock()
            .map_err(|_| BridgeError::host_state())?;
        let generation = app
            .state::<AppState>()
            .head_generation
            .lock()
            .map_err(|_| BridgeError::host_state())?
            .invalidate();
        state.generation = generation;
        state.heads.clear();
        state.typing.clear();
        state.send_failures.clear();
        state.binding = None;
        state.session = None;
        state.queued = false;
        state.recent_entries = None;
        state.layout_cache.clear(); // Clear cache on binding change (N2)
    }
    clear_photos(app);
    on_main(app, windows::clear_heads).await?;
    update_tray_menu(app, None).await;
    update_recent_tray_menu(app, None).await;
    Ok(())
}

pub fn clear_on_exit(app: &AppHandle) {
    if let Ok(mut state) = runtime(app).state.lock() {
        if let Ok(mut fence) = app.state::<AppState>().head_generation.lock() {
            state.generation = fence.invalidate();
        }
        state.stopped = true;
        state.refreshing = false;
        state.queued = false;
        state.heads.clear();
        state.typing.clear();
        state.send_failures.clear();
        state.binding = None;
        state.session = None;
        state.recent_entries = None;
        state.layout_cache.clear(); // Clear cache on exit (N2)
    }
    clear_photos(app);
    let app = app.clone();
    let _ = app
        .clone()
        .run_on_main_thread(move || windows::clear_heads(&app));
}

async fn clear_visible(app: &AppHandle) {
    let labels = {
        let runtime = runtime(app);
        let Ok(mut state) = runtime.state.lock() else {
            return;
        };
        if state.stopped {
            return;
        }
        let generation = app
            .state::<AppState>()
            .head_generation
            .lock()
            .map(|mut fence| fence.invalidate())
            .unwrap_or(state.generation);
        clear_visible_state(&mut state, generation)
    };
    clear_photos(app);
    let _ = on_main(app, move |app| {
        windows::clear_heads(app);
        hide_visible_panels(&labels, |label| {
            crate::close_media_viewers_for_parent(app, label);
            if let Some(window) = app.get_webview_window(label) {
                let _ = window.hide();
            }
        });
    })
    .await;
    update_tray_menu(app, None).await;
    update_recent_tray_menu(app, None).await;
}

fn clear_visible_state(state: &mut RuntimeState, generation: u64) -> Vec<String> {
    state.generation = generation;
    let labels = state
        .heads
        .iter()
        .filter(|(_, head)| head.panel)
        .map(|(id, _)| format!("{}{}", tray::COMPOSER_PREFIX, id))
        .collect::<Vec<_>>();
    state.heads.clear();
    state.typing.clear();
    state.send_failures.clear();
    state.binding = None;
    state.session = None;
    state.recent_entries = None;
    state.layout_cache.clear();
    labels
}

fn hide_visible_panels<F>(labels: &[String], mut hide: F)
where
    F: FnMut(&str),
{
    for label in labels {
        hide(label);
    }
}

fn set_panel(app: &AppHandle, conversation_id: &str, panel: bool) {
    if let Ok(mut state) = runtime(app).state.lock() {
        if let Some(head) = state.heads.get_mut(conversation_id) {
            head.panel = panel;
        }
    }
}

async fn update_tray_menu(app: &AppHandle, token: Option<&RuntimeToken>) {
    let entries = runtime(app)
        .state
        .lock()
        .ok()
        .map(|state| {
            tray_entries(
                state
                    .heads
                    .iter()
                    .map(|(id, head)| (id.clone(), head.name.clone()))
                    .collect(),
            )
        })
        .unwrap_or_default();
    if runtime(app)
        .state
        .lock()
        .ok()
        .is_some_and(|state| state.menu_entries.as_ref() == Some(&entries))
    {
        return;
    }
    let applied = if let Some(token) = token {
        on_main_if_current(app, token.clone(), {
            let entries = entries.clone();
            move |app| tray::set_floating_conversations(app, &entries)
        })
        .await
        .ok()
        .flatten()
        .unwrap_or(false)
    } else {
        on_main(app, {
            let entries = entries.clone();
            move |app| tray::set_floating_conversations(app, &entries)
        })
        .await
        .unwrap_or(false)
    };
    if applied {
        if let Ok(mut state) = runtime(app).state.lock() {
            state.menu_entries = Some(entries);
        }
    }
}

async fn refresh_recent_conversations(
    app: &AppHandle,
    token: &RuntimeToken,
    ids: &[String],
    heads: &HashMap<String, HeadData>,
    protected: &HashSet<String>,
) {
    let (entries, missing) = reconcile_recent_heads(ids, heads);
    for missing in missing {
        if protected.contains(&missing) {
            continue;
        }
        if app
            .state::<AppState>()
            .recents
            .remove(&token.binding, &missing)
            .is_err()
        {
            return;
        }
    }
    if let Ok(mut state) = runtime(app).state.lock() {
        if !token_matches_state(app, &state, token) {
            return;
        }
        state.recent_entries = Some(entries);
    }
    update_recent_tray_menu(app, Some(token)).await;
}

/// Resolved recent tray entries (ID, display name) paired with recent IDs whose conversation is missing.
type ResolvedRecentEntries = (Vec<(String, String)>, Vec<String>);

fn reconcile_recent_heads(
    ids: &[String],
    heads: &HashMap<String, HeadData>,
) -> ResolvedRecentEntries {
    let names = heads
        .iter()
        .map(|(id, head)| (id.clone(), head.name.clone()))
        .collect::<HashMap<_, _>>();
    let missing = ids
        .iter()
        .filter(|id| !names.contains_key(*id))
        .cloned()
        .collect();
    (recent_tray_entries(ids, &names), missing)
}

async fn clear_recent_entries(app: &AppHandle, token: &RuntimeToken) {
    let cleared = runtime(app).state.lock().ok().is_some_and(|mut state| {
        if state.stopped
            || state.generation != token.generation
            || state.binding.as_ref() != Some(&token.binding)
        {
            return false;
        }
        state.recent_entries = Some(Vec::new());
        true
    });
    if cleared {
        update_recent_tray_menu(app, None).await;
    }
}

async fn update_recent_tray_menu(app: &AppHandle, token: Option<&RuntimeToken>) {
    if let Some(token) = token {
        let token = token.clone();
        let _ = on_main_if_current(app, token.clone(), move |app| {
            let runtime = runtime(app);
            let Ok(mut state) = runtime.state.lock() else {
                return false;
            };
            if !token_matches_state(app, &state, &token) {
                return false;
            }
            let entries = state.recent_entries.clone().unwrap_or_default();
            if !recent_menu_changed(state.applied_recent_entries.as_deref(), &entries) {
                return false;
            }
            if !tray::set_recent_conversations(app, &entries) {
                return false;
            }
            state.applied_recent_entries = Some(entries);
            true
        })
        .await;
    } else {
        let _ = on_main(app, move |app| {
            let runtime = runtime(app);
            let Ok(mut state) = runtime.state.lock() else {
                return false;
            };
            let entries = state.recent_entries.clone().unwrap_or_default();
            if !recent_menu_changed(state.applied_recent_entries.as_deref(), &entries) {
                return false;
            }
            if !tray::set_recent_conversations(app, &entries) {
                return false;
            }
            state.applied_recent_entries = Some(entries);
            true
        })
        .await;
    }
}

fn recent_menu_changed(applied: Option<&[(String, String)]>, desired: &[(String, String)]) -> bool {
    applied != Some(desired)
}

fn recent_tray_entries(ids: &[String], names: &HashMap<String, String>) -> Vec<(String, String)> {
    let mut entries = ids
        .iter()
        .filter_map(|id| {
            names
                .get(id)
                .map(|name| (id.clone(), crate::tray_label::base_label(name)))
        })
        .collect::<Vec<_>>();
    disambiguate_tray_entries(&mut entries);
    entries
}

fn tray_entries(mut entries: Vec<(String, String)>) -> Vec<(String, String)> {
    for (_, label) in &mut entries {
        *label = crate::tray_label::base_label(label);
    }
    entries.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    disambiguate_tray_entries(&mut entries);
    entries
}

fn disambiguate_tray_entries(entries: &mut [(String, String)]) {
    let reserved: HashSet<String> = entries.iter().map(|(_, label)| label.clone()).collect();
    let mut used = HashSet::new();
    for (_, label) in entries.iter_mut() {
        if !used.insert(label.clone()) {
            let mut count = 2;
            loop {
                let candidate = format!("{label} {count}");
                if !reserved.contains(&candidate) && used.insert(candidate.clone()) {
                    *label = candidate;
                    break;
                }
                count += 1;
            }
        }
    }
}

#[cfg(test)]
#[path = "heads_runtime_tests.rs"]
mod tests;
