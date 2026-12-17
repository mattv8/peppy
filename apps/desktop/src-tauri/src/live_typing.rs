use futures_util::{Sink, SinkExt, StreamExt};
use peppy_client_core::{
    Client, ConversationId, DeviceId, LiveAction, LiveClock, LiveEnableContext,
    LiveEnableGeneration, LiveError, LiveExecutor, LiveOutcome, PeerSessionUpdate,
};
use peppy_desktop_api::{
    rcs_status::{
        snapshot_at, typing_target, unique_current_linked_gateway, RcsStatusSnapshot,
        SnapshotAccess,
    },
    GatewayView,
};
use peppy_protocol::{LiveHelloV2, TypingOriginV2, TypingStateV2};
use std::{
    collections::{HashMap, HashSet},
    pin::Pin,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex, OnceLock,
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::{mpsc, oneshot, watch},
    time::{sleep, timeout, Instant},
};
use tokio_tungstenite::{
    tungstenite::{self, client::IntoClientRequest, protocol::WebSocketConfig, Message},
    WebSocketStream,
};

use crate::{
    diagnostics::{
        self, live_socket_reason, typing_inbound_outcome, typing_send_outcome, EVENT_LIVE_SOCKET,
        EVENT_LIVE_TYPING, EVENT_TYPING_INBOUND, EVENT_TYPING_SEND, FIELD_ATTEMPT, FIELD_COUNT,
        FIELD_DELAY_MS, FIELD_OUTCOME, FIELD_REASON,
    },
    error::BridgeResult,
    session::{NetStatus, Session},
    sync::jitter,
    AppState,
};

const TYPING_EVENT: &str = "peppy://typing";
static APP_HANDLE: OnceLock<tauri::AppHandle> = OnceLock::new();

pub(crate) fn install_events(app: &tauri::AppHandle) {
    let _ = APP_HANDLE.set(app.clone());
}

pub(crate) struct LiveTypingHost {
    sender: Mutex<Option<mpsc::UnboundedSender<Cmd>>>,
    /// User-request budget. Supervisor control asks never draw from it.
    in_flight: AtomicUsize,
    refresh_inbox: Mutex<RefreshInbox>,
    expire_queued: AtomicBool,
    reevaluate_queued: AtomicBool,
    socket: Mutex<SocketLifecycle>,
    started: Instant,
    #[cfg(test)]
    refresh_wakes: AtomicUsize,
    #[cfg(test)]
    expire_requests: AtomicUsize,
    #[cfg(test)]
    expire_progress: tokio::sync::Notify,
    #[cfg(test)]
    expiry_offers_while_pending: AtomicUsize,
    #[cfg(test)]
    supervisor_turns: AtomicUsize,
    #[cfg(test)]
    supervisor_progress: tokio::sync::Notify,
    #[cfg(test)]
    suspend_ticks_enabled: AtomicBool,
    #[cfg(test)]
    reevaluate_sends: AtomicUsize,
    #[cfg(test)]
    socket_wakes: AtomicUsize,
    #[cfg(test)]
    suspend_clock: Mutex<Option<Arc<TestSuspendClock>>>,
    #[cfg(test)]
    mono_override: Mutex<Option<u64>>,
    #[cfg(test)]
    status_probe: Mutex<Option<std::sync::mpsc::Sender<()>>>,
}

/// One reply-bearing command in flight. Dropping it releases the request budget.
struct RequestSlot<'a>(&'a AtomicUsize);

impl Drop for RequestSlot<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

#[cfg(test)]
struct TestSuspendClock {
    base_mono: Instant,
    base_wall: SystemTime,
    elapsed: Mutex<Duration>,
    samples: std::sync::atomic::AtomicUsize,
}

#[cfg(test)]
impl TestSuspendClock {
    fn new() -> Self {
        Self {
            base_mono: Instant::now(),
            base_wall: SystemTime::now(),
            elapsed: Mutex::new(Duration::ZERO),
            samples: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn set(&self, elapsed: Duration) {
        *self
            .elapsed
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = elapsed;
    }

    fn now(&self) -> (Instant, SystemTime) {
        self.samples.fetch_add(1, Ordering::AcqRel);
        let elapsed = *self
            .elapsed
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        (self.base_mono + elapsed, self.base_wall + elapsed)
    }

    fn sample_count(&self) -> usize {
        self.samples.load(Ordering::Acquire)
    }
}

impl Default for LiveTypingHost {
    fn default() -> Self {
        Self {
            sender: Mutex::new(None),
            in_flight: AtomicUsize::new(0),
            refresh_inbox: Mutex::new(RefreshInbox::default()),
            expire_queued: AtomicBool::new(false),
            reevaluate_queued: AtomicBool::new(false),
            socket: Mutex::new(SocketLifecycle::default()),
            started: Instant::now(),
            #[cfg(test)]
            refresh_wakes: AtomicUsize::new(0),
            #[cfg(test)]
            expire_requests: AtomicUsize::new(0),
            #[cfg(test)]
            expire_progress: tokio::sync::Notify::new(),
            #[cfg(test)]
            expiry_offers_while_pending: AtomicUsize::new(0),
            #[cfg(test)]
            supervisor_turns: AtomicUsize::new(0),
            #[cfg(test)]
            supervisor_progress: tokio::sync::Notify::new(),
            #[cfg(test)]
            suspend_ticks_enabled: AtomicBool::new(true),
            #[cfg(test)]
            reevaluate_sends: AtomicUsize::new(0),
            #[cfg(test)]
            socket_wakes: AtomicUsize::new(0),
            #[cfg(test)]
            suspend_clock: Mutex::new(None),
            #[cfg(test)]
            mono_override: Mutex::new(None),
            #[cfg(test)]
            status_probe: Mutex::new(None),
        }
    }
}

impl LiveTypingHost {
    fn install(&self, sender: mpsc::UnboundedSender<Cmd>) {
        *self
            .sender
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(sender);
    }

    fn sender(&self) -> Option<mpsc::UnboundedSender<Cmd>> {
        self.sender
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    fn reserve_request(&self) -> Option<RequestSlot<'_>> {
        if self.in_flight.fetch_add(1, Ordering::AcqRel) >= REQUEST_LIMIT {
            self.in_flight.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(RequestSlot(&self.in_flight))
    }

    /// The refresh inbox holds at most one unprocessed refresh and queues at most one wake. A refresh
    /// that replaces an unprocessed one marks it superseded, so the actor treats the burst as a
    /// revocation-capable change and starts a fresh incarnation. Without a running actor the update
    /// applies inline.
    pub(crate) fn submit_gateway_refresh(&self, session: &Session, refresh: GatewayRefresh) {
        let Some(sender) = self.sender() else {
            apply_gateway_refresh_now(session, &refresh);
            return;
        };
        let mut inbox = self
            .refresh_inbox
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        inbox.pending = Some(match inbox.pending.take() {
            Some(_) => PendingRefresh {
                refresh,
                superseded: true,
            },
            None => PendingRefresh {
                refresh,
                superseded: false,
            },
        });
        if inbox.wake_queued {
            return;
        }
        if sender.send(Cmd::RefreshWake).is_ok() {
            inbox.wake_queued = true;
            #[cfg(test)]
            self.refresh_wakes.fetch_add(1, Ordering::AcqRel);
            return;
        }
        let pending = inbox.pending.take();
        drop(inbox);
        if let Some(pending) = pending {
            apply_gateway_refresh_now(session, &pending.refresh);
        }
    }

    fn take_refresh(&self) -> Option<PendingRefresh> {
        let mut inbox = self
            .refresh_inbox
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        inbox.wake_queued = false;
        inbox.pending.take()
    }

    /// At most one `Expire` is outstanding; the actor clears the flag when it handles it.
    fn mark_expire_queued(&self) {
        #[cfg(test)]
        {
            self.expire_requests.fetch_add(1, Ordering::AcqRel);
            self.expire_progress.notify_waiters();
        }
        self.expire_queued.store(true, Ordering::Release);
    }

    #[cfg(test)]
    fn record_supervisor_turn(&self) {
        self.supervisor_turns.fetch_add(1, Ordering::AcqRel);
        self.supervisor_progress.notify_waiters();
    }

    #[cfg(test)]
    fn set_suspend_ticks_enabled(&self, enabled: bool) {
        self.suspend_ticks_enabled.store(enabled, Ordering::Release);
    }

    #[cfg(test)]
    fn suspend_ticks_enabled(&self) -> bool {
        self.suspend_ticks_enabled.load(Ordering::Acquire)
    }

    fn clear_expire_queued(&self) {
        self.expire_queued.store(false, Ordering::Release);
    }

    /// At most one `Reevaluate` is queued. A wake that arrives while one is pending is absorbed: the
    /// pending command re-derives from the current status when the actor runs it.
    pub(crate) fn request_reevaluate(&self) {
        if self.reevaluate_queued.swap(true, Ordering::AcqRel) {
            return;
        }
        let sent = self
            .sender()
            .is_some_and(|sender| sender.send(Cmd::Reevaluate).is_ok());
        if sent {
            #[cfg(test)]
            self.reevaluate_sends.fetch_add(1, Ordering::AcqRel);
        } else {
            self.reevaluate_queued.store(false, Ordering::Release);
        }
    }

    fn clear_reevaluate_queued(&self) {
        self.reevaluate_queued.store(false, Ordering::Release);
    }

    /// Records the latest socket lifecycle. Each opening of a socket bumps the epoch, so the actor can
    /// tell Up→Down→Up from a single Up even when the transitions coalesce. At most one wake is queued.
    pub(crate) fn set_socket(&self, up: bool) {
        if !self.set_socket_state(up) {
            return;
        }
        let sent = self
            .sender()
            .is_some_and(|sender| sender.send(Cmd::SocketWake).is_ok());
        if sent {
            #[cfg(test)]
            self.socket_wakes.fetch_add(1, Ordering::AcqRel);
        } else {
            self.socket
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .wake_queued = false;
        }
    }

    /// Returns true when a wake must be sent.
    fn set_socket_state(&self, up: bool) -> bool {
        let mut socket = self
            .socket
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if up && !socket.up {
            socket.epoch += 1;
        }
        socket.up = up;
        if socket.wake_queued {
            return false;
        }
        socket.wake_queued = true;
        true
    }

    /// The actor takes the latest lifecycle and clears the wake, so a later change queues a new one.
    fn take_socket(&self) -> (bool, u64) {
        let mut socket = self
            .socket
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        socket.wake_queued = false;
        (socket.up, socket.epoch)
    }

    fn expire_pending(&self) -> bool {
        self.expire_queued.load(Ordering::Acquire)
    }

    fn clock(&self) -> LiveClock {
        #[cfg(test)]
        if let Some(mono_ms) = *self
            .mono_override
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
        {
            return LiveClock {
                wall_ms: wall_ms(),
                mono_ms,
            };
        }
        clock(self.started)
    }

    #[cfg(test)]
    fn override_mono(&self, mono_ms: Option<u64>) {
        *self
            .mono_override
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = mono_ms;
    }

    #[cfg(test)]
    fn install_status_probe(&self, probe: std::sync::mpsc::Sender<()>) {
        *self
            .status_probe
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(probe);
    }

    fn mono_ms(&self) -> u64 {
        #[cfg(test)]
        if let Some(mono_ms) = *self
            .mono_override
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
        {
            return mono_ms;
        }
        self.started
            .elapsed()
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX)
    }

    fn suspend_now(&self) -> (Instant, SystemTime) {
        #[cfg(test)]
        if let Some(clock) = self
            .suspend_clock
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .as_ref()
        {
            return clock.now();
        }
        (Instant::now(), SystemTime::now())
    }

    #[cfg(test)]
    fn install_suspend_clock(&self, clock: Arc<TestSuspendClock>) {
        *self
            .suspend_clock
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(clock);
    }
}

pub(crate) type GatewayDeviceId = DeviceId;

pub(crate) struct RcsSnapshotInputs<'a> {
    pub client: &'a Client,
    pub now_ms: i64,
    pub unlocked: bool,
}

pub(crate) fn resolve_typing_target(
    status: &NetStatus,
    inputs: RcsSnapshotInputs<'_>,
    conversation_id: ConversationId,
) -> Option<GatewayDeviceId> {
    let snapshot = snapshot(status, inputs, Some(conversation_id))?;
    typing_target(&snapshot, conversation_id)
}

pub(crate) fn enable_context(
    status: &NetStatus,
    inputs: RcsSnapshotInputs<'_>,
) -> Option<LiveEnableContext> {
    let trusted_roster = trusted_roster(status)?;
    let snapshot = snapshot(status, inputs, None)?;
    let gateway = unique_current_linked_gateway(&snapshot)?;
    trusted_roster
        .contains(&gateway)
        .then_some(LiveEnableContext {
            trusted_roster,
            local_gateway_device_id: gateway,
            local_executor: LiveExecutor::None,
        })
}

fn snapshot(
    status: &NetStatus,
    inputs: RcsSnapshotInputs<'_>,
    active_conversation: Option<ConversationId>,
) -> Option<RcsStatusSnapshot> {
    let active_is_existing = active_conversation.is_some();
    snapshot_at(
        inputs.client,
        &status.gateways,
        &status.revoked_device_ids,
        SnapshotAccess {
            active_conversation,
            active_is_existing,
            roster_validated: status.rcs_roster_validated,
            unlocked: inputs.unlocked,
            now_ms: inputs.now_ms,
        },
    )
    .ok()
    .flatten()
}

fn trusted_roster(status: &NetStatus) -> Option<Vec<DeviceId>> {
    (!status.rcs_live_roster.is_empty() && status.rcs_roster_validated)
        .then(|| {
            status
                .rcs_live_roster
                .iter()
                .map(|device_id| device_id.parse().ok())
                .collect()
        })
        .flatten()
}

#[derive(Default)]
pub(crate) struct LiveTypingState {
    context: Option<LiveEnableContext>,
    generation: Option<LiveEnableGeneration>,
}

impl LiveTypingState {
    pub(crate) fn generation(&self) -> Option<LiveEnableGeneration> {
        self.generation
    }

    pub(crate) fn apply(
        &mut self,
        client: &Client,
        context: Option<LiveEnableContext>,
        clock: LiveClock,
    ) -> Result<Option<LiveEnableGeneration>, LiveError> {
        if context == self.context {
            return Ok(self.generation);
        }
        let generation = match context.as_ref() {
            Some(context) => Some(client.enable_live_typing(context.clone(), clock)?),
            None => {
                client
                    .disable_live_typing()
                    .map_err(|_| LiveError::InvalidContext)?;
                None
            }
        };
        self.context = context;
        self.generation = generation;
        Ok(generation)
    }
}

const LIVE_MAX_BACKOFF: Duration = Duration::from_secs(60);
#[cfg(not(test))]
const LIVE_SUSPEND_TICK: Duration = Duration::from_secs(2);
#[cfg(test)]
const LIVE_SUSPEND_TICK: Duration = Duration::from_millis(20);
const LIVE_SUSPEND_SKEW: Duration = Duration::from_secs(5);
const LIVE_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const LIVE_HELLO_TIMEOUT: Duration = Duration::from_secs(10);
const LIVE_IO_TIMEOUT: Duration = Duration::from_secs(2);
const LIVE_MAX_FRAME: usize = 64 * 1024;
/// Reply-bearing requests allowed in flight. Authoritative gateway refreshes are not budgeted.
const REQUEST_LIMIT: usize = 32;
const SEALED_QUEUE_LIMIT: usize = 2;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TypingDisplayState {
    pub conversation_id: ConversationId,
    pub state: TypingStateV2,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<String>,
    /// Canonical E.164 member of a group conversation; absent for 1:1 typing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub participant: Option<String>,
    #[serde(skip)]
    deadline_mono: u64,
    #[serde(skip)]
    peer_device_id: DeviceId,
    #[serde(skip)]
    session_token: u64,
    #[serde(skip)]
    generation: LiveEnableGeneration,
}

/// Inbound typing is keyed by conversation and group participant (`None` for 1:1 typing).
type TypingKey = (ConversationId, Option<String>);

struct ReplyFrames {
    reply: String,
    follow_ups: Vec<String>,
}

#[derive(Default)]
struct InboundTyping {
    displays: HashMap<TypingKey, TypingDisplayState>,
    peers: HashMap<DeviceId, (u64, u64)>,
    sequences: HashMap<(DeviceId, TypingKey), u64>,
    events: Vec<TypingDisplayState>,
    gateway_intent_drops: u64,
}

impl InboundTyping {
    fn clear(&mut self) {
        for (_, mut display) in self.displays.drain() {
            display.state = TypingStateV2::Stopped;
            display.expires_at_ms = None;
            display.deadline_mono = 0;
            self.events.push(display);
        }
        self.peers.clear();
        self.sequences.clear();
    }

    fn next_deadline(&self) -> Option<u64> {
        self.displays
            .values()
            .map(|display| display.deadline_mono)
            .min()
    }

    fn conversation_is_typing(&self, conversation_id: ConversationId) -> bool {
        self.displays.keys().any(|(id, _)| *id == conversation_id)
    }

    fn expire(&mut self, mono: u64) {
        let expired = self
            .displays
            .iter()
            .filter(|(_, display)| display.deadline_mono <= mono)
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();
        for key in expired {
            if let Some(mut display) = self.displays.remove(&key) {
                display.state = TypingStateV2::Stopped;
                display.expires_at_ms = None;
                display.deadline_mono = 0;
                self.events.push(display);
            }
        }
    }

    fn publish(
        &mut self,
        outcome: LiveOutcome,
        generation: Option<LiveEnableGeneration>,
        clock: LiveClock,
    ) -> Option<ReplyFrames> {
        if Some(outcome.generation) != generation {
            return None;
        }
        if outcome
            .session_update
            .is_some_and(|update| !self.update_peer(update))
        {
            return None;
        }
        let reply = outcome.reply.and_then(|frame| {
            let reply = serde_json::to_string(&frame).ok()?;
            let follow_ups = outcome
                .follow_ups
                .into_iter()
                .map(|frame| serde_json::to_string(&frame))
                .take_while(Result::is_ok)
                .filter_map(Result::ok)
                .collect();
            Some(ReplyFrames { reply, follow_ups })
        });
        let Some(action) = outcome.action else {
            return reply;
        };
        match action {
            LiveAction::Display {
                peer_device_id,
                session_token,
                sequence,
                conversation_id,
                participant,
                state,
                deadline_mono,
            } => {
                if self
                    .peers
                    .get(&peer_device_id)
                    .is_none_or(|(token, _)| *token != session_token)
                {
                    return reply;
                }
                let key: TypingKey = (conversation_id, participant.clone());
                let last = self
                    .sequences
                    .entry((peer_device_id, key.clone()))
                    .or_insert(0);
                if sequence <= *last {
                    return reply;
                }
                *last = sequence;
                let display = TypingDisplayState {
                    conversation_id,
                    participant,
                    state,
                    expires_at_ms: (state == TypingStateV2::Started).then(|| {
                        u64::try_from(clock.wall_ms)
                            .unwrap_or(0)
                            .saturating_add(deadline_mono.saturating_sub(clock.mono_ms))
                            .to_string()
                    }),
                    deadline_mono,
                    peer_device_id,
                    session_token,
                    generation: outcome.generation,
                };
                if state == TypingStateV2::Started {
                    self.displays.insert(key, display.clone());
                } else {
                    self.displays.remove(&key);
                }
                self.events.push(display);
            }
            LiveAction::GatewayTypingIntent { .. } => self.gateway_intent_drops += 1,
        }
        reply
    }

    fn drain_events(&mut self) -> impl Iterator<Item = TypingDisplayState> + '_ {
        self.events.drain(..)
    }

    fn update_peer(&mut self, update: PeerSessionUpdate) -> bool {
        if self
            .peers
            .get(&update.peer_device_id)
            .is_some_and(|(_, revision)| update.validation_revision <= *revision)
        {
            return false;
        }
        let prior_token = self.peers.insert(
            update.peer_device_id,
            (update.current_session_token, update.validation_revision),
        );
        let retired_token = update.replaced_session_token.or_else(|| {
            prior_token
                .map(|(token, _)| token)
                .filter(|token| *token != update.current_session_token)
        });
        if let Some(replaced_token) = retired_token {
            let replaced = self
                .displays
                .iter()
                .filter(|(_, display)| {
                    display.peer_device_id == update.peer_device_id
                        && display.session_token == replaced_token
                })
                .map(|(key, _)| key.clone())
                .collect::<Vec<_>>();
            for key in replaced {
                if let Some(mut display) = self.displays.remove(&key) {
                    display.state = TypingStateV2::Stopped;
                    display.expires_at_ms = None;
                    display.deadline_mono = 0;
                    self.events.push(display);
                }
            }
            self.sequences
                .retain(|(peer, _), _| *peer != update.peer_device_id);
        }
        true
    }
}

fn typing_event_targets<'a>(
    conversation_id: ConversationId,
    binding: &crate::credentials::Binding,
    composers: impl IntoIterator<Item = (&'a str, Option<&'a crate::composer_scope::MovedScope>)>,
) -> Vec<String> {
    let mut targets = vec![crate::tray::MAIN.to_owned()];
    targets.extend(composers.into_iter().filter_map(|(label, moved)| {
        let source = crate::tray::composer_conversation(label)?;
        (crate::composer_scope::effective_conversation(source, moved, binding, conversation_id)
            == Some(conversation_id))
        .then(|| label.to_owned())
    }));
    targets
}

fn drain_publishable_events(
    inbound: &mut InboundTyping,
    generation: Option<LiveEnableGeneration>,
    cancelled: bool,
    mono_ms: u64,
) -> Vec<TypingDisplayState> {
    inbound
        .drain_events()
        .filter(|event| {
            event.state == TypingStateV2::Stopped
                || (!cancelled
                    && Some(event.generation) == generation
                    && event.deadline_mono > mono_ms)
        })
        .collect()
}

fn emit_events(
    inbound: &mut InboundTyping,
    session: &Session,
    generation: Option<LiveEnableGeneration>,
) -> usize {
    let events = drain_publishable_events(
        inbound,
        generation,
        session.cancel.is_cancelled(),
        session.live_typing.mono_ms(),
    );
    for event in &events {
        let outcome = if event.state == TypingStateV2::Started {
            typing_inbound_outcome::DISPLAY_STARTED
        } else {
            typing_inbound_outcome::DISPLAY_STOPPED
        };
        record_inbound(outcome);
    }
    let Some(app) = APP_HANDLE.get() else {
        return 0;
    };
    use tauri::{Emitter as _, Manager as _};
    let state = app.state::<AppState>();
    let scopes = state
        .composer_scopes
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let windows = app.webview_windows();
    let mut conversations = HashSet::new();
    let count = events.len();
    for event in events {
        conversations.insert(event.conversation_id);
        let composers = windows
            .keys()
            .filter(|label| crate::tray::composer_conversation(label).is_some())
            .map(|label| (label.as_str(), scopes.get(label)));
        for target in typing_event_targets(event.conversation_id, &session.binding, composers) {
            let _ = app.emit_to(target, TYPING_EVENT, event.clone());
        }
    }
    drop(scopes);
    for conversation in conversations {
        crate::heads_runtime::typing_changed(
            app,
            &conversation.to_string(),
            inbound.conversation_is_typing(conversation),
        );
    }
    count
}

/// Gateway state computed by `sync::apply_gateway_refresh`. The actor applies it to `session.status`
/// in the same handler that re-derives the typing context.
pub(crate) struct GatewayRefresh {
    pub gateways: Vec<GatewayView>,
    pub device_role: Option<String>,
    pub rcs_roster_validated: bool,
    pub rcs_live_roster: Vec<String>,
    pub revoked_device_ids: HashSet<String>,
}

/// Latest socket lifecycle as the supervisor last reported it.
#[derive(Default)]
struct SocketLifecycle {
    up: bool,
    epoch: u64,
    wake_queued: bool,
}

/// The newest unprocessed refresh. `superseded` records that another refresh replaced an earlier one
/// before the actor ran, so the burst may hide a revocation and must start a fresh incarnation.
struct PendingRefresh {
    refresh: GatewayRefresh,
    superseded: bool,
}

#[derive(Default)]
struct RefreshInbox {
    pending: Option<PendingRefresh>,
    wake_queued: bool,
}

/// Commands are the only way into typing state. Reply-bearing commands are awaited under
/// cancellation; the actor never awaits anything the supervisor or Tauri command holds.
enum Cmd {
    SendTyping {
        conversation_id: ConversationId,
        state: TypingStateV2,
        reply: oneshot::Sender<bool>,
    },
    SetSharing {
        enabled: bool,
        reply: oneshot::Sender<Result<(), ()>>,
    },
    /// Wakes the actor to take the refresh inbox. Authoritative payloads never travel as commands.
    RefreshWake,
    /// Wakes the actor to apply the latest socket lifecycle.
    SocketWake,
    SocketClosed,
    /// Test seams: apply one socket transition directly, as the supervisor would have reported it.
    #[cfg(test)]
    SocketUp,
    #[cfg(test)]
    SocketDown,
    /// Direct payload delivery for harness tests; production always goes through the inbox.
    #[cfg(test)]
    GatewayRefresh(GatewayRefresh),
    #[cfg(test)]
    DisplayCount {
        reply: oneshot::Sender<usize>,
    },
    Reevaluate,
    Retire,
    InboundFrame {
        json: String,
        reply: oneshot::Sender<InboundOutcome>,
    },
    ConfirmTransmit {
        mark: SealMark,
        reply: oneshot::Sender<Admission>,
    },
    SuspendTick {
        reply: oneshot::Sender<bool>,
    },
    Expire,
    Shutdown,
    #[cfg(test)]
    QueueSealedForTest {
        json: String,
        reply: oneshot::Sender<bool>,
    },
}

/// The authority a sealed frame was produced under, checked again at the final boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SealMark {
    seq: u64,
    sharing_epoch: u64,
    state: TypingStateV2,
}

struct SealedFrame {
    json: String,
    mark: SealMark,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Admission {
    Transmit,
    Rejected,
    Suspended,
}

#[derive(Default)]
struct InboundOutcome {
    wire: Option<String>,
    follow_ups: Vec<String>,
    mark: Option<SealMark>,
    suspended: bool,
}

/// What the supervisor observes: the incarnation, the next display deadline, and a counter that moves
/// only on internal retirement (not on ordinary roster or context changes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Published {
    enabled_seq: u64,
    next_deadline: Option<u64>,
    retirements: u64,
}

struct TypingActor {
    session: Arc<Session>,
    state: LiveTypingState,
    inbound: InboundTyping,
    sharing: bool,
    sharing_epoch: u64,
    enabled_seq: u64,
    retirements: u64,
    retired: bool,
    socket_up: bool,
    socket_epoch: u64,
    anchor: (Instant, SystemTime),
    sealed: mpsc::Sender<SealedFrame>,
    published: watch::Sender<Published>,
    counts: TypingCounts,
    counts_open: bool,
    /// Core cause counters at the actor's last read, keyed by cause code. `None` until a read runs
    /// while diagnostics is on, so the first read after it turns on only sets the baseline.
    core_counts: Option<HashMap<u16, u64>>,
    #[cfg(test)]
    stopped_emitted_with_counts_open: bool,
    #[cfg(test)]
    counter_reads: usize,
}

#[derive(Default)]
struct TypingCounts {
    sealed: u64,
    not_sealed: u64,
    inbound: u64,
    replies_produced: u64,
    displays: u64,
}

impl TypingCounts {
    fn summary(&self) -> String {
        format!(
            "peppy: live typing sealed={} not_sealed={} inbound={} replies_produced={} displays={}",
            self.sealed, self.not_sealed, self.inbound, self.replies_produced, self.displays
        )
    }
}

impl TypingActor {
    fn new(
        session: Arc<Session>,
        sealed: mpsc::Sender<SealedFrame>,
        published: watch::Sender<Published>,
    ) -> Self {
        let anchor = session.live_typing.suspend_now();
        Self {
            session,
            state: LiveTypingState::default(),
            inbound: InboundTyping::default(),
            sharing: true,
            sharing_epoch: 0,
            enabled_seq: 0,
            retirements: 0,
            retired: false,
            socket_up: false,
            socket_epoch: 0,
            anchor,
            sealed,
            published,
            counts: TypingCounts::default(),
            counts_open: false,
            core_counts: None,
            #[cfg(test)]
            stopped_emitted_with_counts_open: false,
            #[cfg(test)]
            counter_reads: 0,
        }
    }

    fn run(mut self, mut commands: mpsc::UnboundedReceiver<Cmd>) {
        while let Some(cmd) = commands.blocking_recv() {
            if matches!(cmd, Cmd::Shutdown) {
                break;
            }
            self.handle(cmd);
        }
        self.handle(Cmd::Retire);
        if self.counts_open {
            self.log_counts();
        }
    }

    fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::SendTyping {
                conversation_id,
                state,
                reply,
            } => {
                let sent = self.send_typing(conversation_id, state);
                let _ = reply.send(sent);
            }
            Cmd::SetSharing { enabled, reply } => {
                let _ = reply.send(self.set_sharing(enabled));
            }
            Cmd::RefreshWake => {
                if let Some(pending) = self.session.live_typing.take_refresh() {
                    self.apply_refresh(pending);
                }
            }
            #[cfg(test)]
            Cmd::GatewayRefresh(refresh) => self.apply_refresh(PendingRefresh {
                refresh,
                superseded: false,
            }),
            #[cfg(test)]
            Cmd::DisplayCount { reply } => {
                let _ = reply.send(self.inbound.displays.len());
            }
            Cmd::Reevaluate => {
                self.session.live_typing.clear_reevaluate_queued();
                self.reevaluate();
            }
            Cmd::SocketWake => self.apply_socket_wake(),
            Cmd::SocketClosed => {
                if self.socket_up {
                    self.socket_up = false;
                    self.teardown();
                }
                self.log_counts();
            }
            #[cfg(test)]
            Cmd::SocketUp => {
                let _ = self.session.live_typing.set_socket_state(true);
                self.apply_socket_wake();
            }
            #[cfg(test)]
            Cmd::SocketDown => {
                let _ = self.session.live_typing.set_socket_state(false);
                self.apply_socket_wake();
            }
            Cmd::Retire => self.retire(),
            Cmd::InboundFrame { json, reply } => {
                let _ = reply.send(self.inbound_frame(&json));
            }
            Cmd::ConfirmTransmit { mark, reply } => {
                let _ = reply.send(self.confirm_transmit(mark));
            }
            Cmd::SuspendTick { reply } => {
                let _ = reply.send(self.observe_suspend());
            }
            Cmd::Expire => {
                self.session.live_typing.clear_expire_queued();
                self.expire();
            }
            #[cfg(test)]
            Cmd::QueueSealedForTest { json, reply } => {
                let mark = SealMark {
                    seq: self.enabled_seq,
                    sharing_epoch: self.sharing_epoch,
                    state: TypingStateV2::Stopped,
                };
                let _ = reply.send(self.sealed.try_send(SealedFrame { json, mark }).is_ok());
            }
            Cmd::Shutdown => {}
        }
        self.publish();
    }

    /// A superseded refresh disables the current incarnation before re-deriving it, so any message
    /// queued under the old incarnation is rejected even when the latest payload matches it.
    fn apply_refresh(&mut self, pending: PendingRefresh) {
        if apply_gateway_status(&self.session, &pending.refresh) {
            self.session
                .persist_revoked_devices(&pending.refresh.revoked_device_ids);
            self.session.persist_gateways(&pending.refresh.gateways);
            self.session.notify();
            if !self.socket_up {
                self.session.notify_live_context_changed();
            }
        }
        if pending.superseded {
            self.disable_core();
            self.incarnation_changed();
            self.emit();
        }
        self.reevaluate();
    }

    fn send_typing(&mut self, conversation_id: ConversationId, state: TypingStateV2) -> bool {
        let sealed_before = self.counts.sealed;
        let result = self.send_typing_inner(conversation_id, state);
        if self.counts.sealed == sealed_before {
            self.counts.not_sealed += 1;
        }
        match result {
            Ok(()) => {
                record_send(typing_send_outcome::SEALED);
                true
            }
            Err(refusal) => {
                record_send(refusal.outcome());
                false
            }
        }
    }

    fn send_typing_inner(
        &mut self,
        conversation_id: ConversationId,
        state: TypingStateV2,
    ) -> Result<(), SendRefusal> {
        self.reevaluate();
        if state == TypingStateV2::Started && !self.sharing {
            return Err(SendRefusal::NotSealed);
        }
        let Some(gateway) = self.resolve_target(conversation_id) else {
            return Err(SendRefusal::NoTarget);
        };
        let clock = self.session.live_typing.clock();
        let sealed = self.session.client.seal_typing_signal_v2(
            conversation_id,
            gateway,
            TypingOriginV2::VaultDevice,
            None,
            state,
            clock,
        );
        self.record_core_causes();
        match sealed {
            Ok(Some(outbound)) => {
                self.counts.sealed += 1;
                if self.counts.sealed == 1 {
                    eprintln!("peppy: live typing first sealed send");
                }
                let json = serde_json::to_string(&outbound.signal).ok();
                self.queue(outbound.generation, json, state)
            }
            Err(LiveError::Clock) => {
                self.retire();
                Err(SendRefusal::NotSealed)
            }
            Ok(None) | Err(_) => Err(SendRefusal::NotSealed),
        }
    }

    /// Hands a sealed frame to the transmit queue.
    fn queue(
        &self,
        generation: LiveEnableGeneration,
        json: Option<String>,
        state: TypingStateV2,
    ) -> Result<(), SendRefusal> {
        if Some(generation) != self.state.generation() {
            return Err(SendRefusal::NotCurrent);
        }
        let Some(json) = json else {
            return Err(SendRefusal::NotSealed);
        };
        let mark = SealMark {
            seq: self.enabled_seq,
            sharing_epoch: self.sharing_epoch,
            state,
        };
        self.sealed
            .try_send(SealedFrame { json, mark })
            .map_err(|_| SendRefusal::TransmitRefused)
    }

    /// Records each core cause whose counter rose since this actor's last read (event 29).
    /// Counters move only inside this actor's core calls, each followed by this read, and a
    /// read while diagnostics is off drops the baseline, so off-period counts are never
    /// attributed.
    fn record_core_causes(&mut self) {
        if !diagnostics::enabled() {
            self.core_counts = None;
            return;
        }
        #[cfg(test)]
        {
            self.counter_reads += 1;
        }
        let Ok(counters) = self.session.client.live_typing_counters() else {
            return;
        };
        let previous = self.core_counts.take();
        let mut current = HashMap::with_capacity(counters.len());
        for (cause, count) in counters {
            let code = cause as u16;
            if let Some(&last) = previous.as_ref().and_then(|counts| counts.get(&code)) {
                if count > last {
                    record_core_cause(code, count - last);
                }
            }
            current.insert(code, count);
        }
        self.core_counts = Some(current);
    }

    fn resolve_target(&self, conversation_id: ConversationId) -> Option<DeviceId> {
        let status = typing_status(&self.session);
        resolve_typing_target(
            &status,
            snapshot_inputs(&self.session, &status, wall_ms()),
            conversation_id,
        )
    }

    fn set_sharing(&mut self, enabled: bool) -> Result<(), ()> {
        match self.session.client.set_typing_sharing(enabled) {
            Ok(()) | Err(LiveError::Disabled) => {
                if !enabled {
                    self.sharing_epoch += 1;
                }
                self.sharing = enabled;
                Ok(())
            }
            Err(_) => Err(()),
        }
    }

    fn reevaluate(&mut self) {
        if self.retired || !self.socket_up || self.session.cancel.is_cancelled() {
            if self.state.generation().is_some() {
                self.teardown();
            }
            return;
        }
        let context = live_enable_context(&self.session);
        if context == self.state.context {
            return;
        }
        if context.is_none() {
            record_socket(live_socket_reason::TYPING_NO_CONTEXT);
        }
        let previous = self.state.generation();
        if self.apply_context(context).is_err() {
            self.disable_core();
        }
        if self.state.generation() != previous {
            if self.state.generation().is_some() {
                record_socket(live_socket_reason::TYPING_ENABLED);
            }
            self.incarnation_changed();
        }
        self.emit();
    }

    fn apply_context(&mut self, context: Option<LiveEnableContext>) -> Result<(), LiveError> {
        let applied = self.state.apply(
            &self.session.client,
            context,
            self.session.live_typing.clock(),
        );
        self.record_core_causes();
        applied?;
        if self.state.generation().is_some() {
            self.session.client.set_typing_sharing(self.sharing)?;
        }
        Ok(())
    }

    fn disable_core(&mut self) {
        if self.state.generation().is_some() {
            record_socket(live_socket_reason::TYPING_DISABLED);
        }
        let _ = self.session.client.disable_live_typing();
        self.state = LiveTypingState::default();
    }

    fn incarnation_changed(&mut self) {
        self.enabled_seq += 1;
        self.inbound.clear();
    }

    /// Internal retirement also publishes a retirement so the supervisor closes the socket and
    /// reconnects for a fresh incarnation. Ordinary context changes do not reach this path.
    fn retire(&mut self) {
        self.retirements += 1;
        self.teardown();
    }

    /// Ends the current incarnation without publishing a retirement: lifecycle changes are reported
    /// by the socket state, not by the supervisor's retirement check.
    fn teardown(&mut self) {
        self.retired = true;
        self.disable_core();
        self.incarnation_changed();
        self.emit();
    }

    /// Applies the latest socket lifecycle. A new epoch means a new socket was opened since the actor
    /// last looked, so the old incarnation ends even when the socket is now down or up again.
    fn apply_socket_wake(&mut self) {
        let (up, epoch) = self.session.live_typing.take_socket();
        if epoch != self.socket_epoch {
            self.socket_epoch = epoch;
            if self.socket_up {
                self.socket_up = false;
                self.teardown();
            }
        }
        if up && !self.socket_up {
            self.socket_up = true;
            self.counts = TypingCounts::default();
            self.counts_open = true;
            // A new connection starts a new suspend window; backoff time between sockets is not
            // observed by the periodic tick and must not read as a suspend gap.
            self.anchor = self.session.live_typing.suspend_now();
            self.retired = false;
            self.reevaluate();
        } else if !up && self.socket_up {
            self.socket_up = false;
            self.teardown();
        }
    }

    fn log_counts(&mut self) {
        self.counts_open = false;
        let counts = std::mem::take(&mut self.counts);
        eprintln!("{}", counts.summary());
    }

    fn observe_suspend(&mut self) -> bool {
        let now = self.session.live_typing.suspend_now();
        let suspended = suspend_detected(self.anchor, now);
        self.anchor = now;
        if suspended {
            record_socket(live_socket_reason::SUSPEND_DETECTED);
            self.retire();
        }
        suspended
    }

    fn confirm_transmit(&mut self, mark: SealMark) -> Admission {
        self.reevaluate();
        if self.observe_suspend() {
            return Admission::Suspended;
        }
        let admitted = !self.retired
            && !self.session.cancel.is_cancelled()
            && mark.seq == self.enabled_seq
            && (mark.state != TypingStateV2::Started
                || (self.sharing && mark.sharing_epoch == self.sharing_epoch));
        if admitted {
            Admission::Transmit
        } else {
            Admission::Rejected
        }
    }

    fn inbound_frame(&mut self, json: &str) -> InboundOutcome {
        self.counts.inbound += 1;
        self.reevaluate();
        let clock = self.session.live_typing.clock();
        let opened = self.session.client.open_typing_signal_v2_json(json, clock);
        self.record_core_causes();
        match opened {
            Ok(outcome) => self.publish_inbound(outcome, clock),
            Err(LiveError::Clock) => {
                self.retire();
                record_inbound(typing_inbound_outcome::NOTHING);
                InboundOutcome::default()
            }
            Err(_) => {
                record_inbound(typing_inbound_outcome::NOTHING);
                InboundOutcome::default()
            }
        }
    }

    /// Publication is decided after the core open, so the suspend recheck and retirement order
    /// are the final boundary for this frame.
    fn publish_inbound(&mut self, mut outcome: LiveOutcome, clock: LiveClock) -> InboundOutcome {
        let produced = outcome.reply.is_some() || outcome.action.is_some();
        let reply_present = outcome.reply.is_some();
        let generation = outcome.generation;
        let suspended = self.observe_suspend();
        if suspended || self.session.cancel.is_cancelled() {
            withhold_started(&mut outcome);
        }
        let frames = self
            .inbound
            .publish(outcome, self.state.generation(), clock);
        if frames.is_some() {
            self.counts.replies_produced += 1;
        }
        self.inbound.expire(clock.mono_ms);
        self.emit();
        // The final boundary: cancellation is read again here, exactly as before, and the refusal
        // classification below uses this same reading, so it never disagrees with the wire decision.
        let send = !suspended && !self.session.cancel.is_cancelled();
        let refusal = if !produced {
            Some(typing_inbound_outcome::NOTHING)
        } else if !send {
            Some(typing_inbound_outcome::REPLY_REFUSED)
        } else if frames.is_none() && (reply_present || Some(generation) != self.state.generation())
        {
            Some(typing_inbound_outcome::NOT_CURRENT)
        } else {
            None
        };
        if let Some(refusal) = refusal {
            record_inbound(refusal);
        }
        let (wire, follow_ups, mark) = if send {
            match frames {
                Some(frames) => (
                    Some(frames.reply),
                    frames.follow_ups,
                    Some(SealMark {
                        seq: self.enabled_seq,
                        sharing_epoch: self.sharing_epoch,
                        state: TypingStateV2::Stopped,
                    }),
                ),
                None => (None, Vec::new(), None),
            }
        } else {
            (None, Vec::new(), None)
        };
        InboundOutcome {
            wire,
            follow_ups,
            mark,
            suspended,
        }
    }

    fn expire(&mut self) {
        self.inbound.expire(self.session.live_typing.mono_ms());
        self.emit();
    }

    fn emit(&mut self) {
        #[cfg(test)]
        if self
            .inbound
            .events
            .iter()
            .any(|event| event.state == TypingStateV2::Stopped)
        {
            self.stopped_emitted_with_counts_open = self.counts_open;
        }
        let generation = self.state.generation();
        let count = emit_events(&mut self.inbound, &self.session, generation) as u64;
        if count > 0 && self.counts.displays == 0 {
            eprintln!("peppy: live typing first published display");
        }
        self.counts.displays += count;
    }

    fn publish(&self) {
        self.published.send_replace(Published {
            enabled_seq: self.enabled_seq,
            next_deadline: self.inbound.next_deadline(),
            retirements: self.retirements,
        });
    }
}

/// Applies a gateway refresh to `session.status` and reports whether anything changed. Only the
/// status lock is taken; no Store call happens under it.
fn apply_gateway_status(session: &Session, refresh: &GatewayRefresh) -> bool {
    let mut status = session
        .status
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let changed = !status.gateways_known
        || status.gateways != refresh.gateways
        || status.device_role != refresh.device_role
        || status.rcs_roster_validated != refresh.rcs_roster_validated
        || status.rcs_live_roster != refresh.rcs_live_roster
        || status.revoked_device_ids != refresh.revoked_device_ids;
    status.gateways = refresh.gateways.clone();
    status.gateways_known = true;
    status.rcs_roster_validated = refresh.rcs_roster_validated;
    status.rcs_live_roster = refresh.rcs_live_roster.clone();
    status.device_role = refresh.device_role.clone();
    status.revoked_device_ids = refresh.revoked_device_ids.clone();
    changed
}

/// Inline path used when no actor is running: the same status mutation, persistence, and
/// notification as the actor handler.
fn apply_gateway_refresh_now(session: &Session, refresh: &GatewayRefresh) {
    if apply_gateway_status(session, refresh) {
        session.persist_revoked_devices(&refresh.revoked_device_ids);
        session.persist_gateways(&refresh.gateways);
        session.notify();
        session.notify_live_context_changed();
    }
}

/// Copies the status fields typing derivation reads, then releases the status lock. Callers must
/// never hold `session.status` across a Client/Store call (DA-01).
fn typing_status(session: &Session) -> NetStatus {
    let copy = {
        let status = session
            .status
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        NetStatus {
            gateways: status.gateways.clone(),
            rcs_roster_validated: status.rcs_roster_validated,
            rcs_live_roster: status.rcs_live_roster.clone(),
            revoked_device_ids: status.revoked_device_ids.clone(),
            vault: status.vault.clone(),
            ..NetStatus::default()
        }
    };
    #[cfg(test)]
    if let Some(probe) = session
        .live_typing
        .status_probe
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .as_ref()
    {
        let _ = probe.send(());
    }
    copy
}

fn withhold_started(outcome: &mut LiveOutcome) {
    if matches!(
        outcome.action,
        Some(LiveAction::Display {
            state: TypingStateV2::Started,
            ..
        })
    ) {
        outcome.action = None;
    }
}

fn live_enable_context(session: &Session) -> Option<LiveEnableContext> {
    let status = typing_status(session);
    enable_context(&status, snapshot_inputs(session, &status, wall_ms()))
}

fn snapshot_inputs<'a>(
    session: &'a Session,
    status: &'a NetStatus,
    now_ms: i64,
) -> RcsSnapshotInputs<'a> {
    let unlocked = session.client.key_status().ok().is_some_and(|keys| {
        matches!(
            crate::session::encryption_state(
                session.mismatch.load(Ordering::Acquire),
                status.vault.as_ref(),
                &keys,
            )
            .0,
            crate::session::EncryptionState::Unlocked { .. }
        )
    });
    RcsSnapshotInputs {
        client: &session.client,
        now_ms,
        unlocked,
    }
}

#[tauri::command]
pub(crate) async fn send_typing(
    window: tauri::WebviewWindow,
    app_state: tauri::State<'_, AppState>,
    conversation_id: String,
    state: TypingStateV2,
) -> BridgeResult<()> {
    crate::require_main_or_composer(window.label())?;
    let session = app_state.require_session().await?;
    let Ok(conversation_id) = conversation_id.parse::<ConversationId>() else {
        return Ok(());
    };
    if window.label() != crate::tray::MAIN
        && crate::effective_composer_conversation(
            &app_state,
            window.label(),
            &session,
            Some(&conversation_id.to_string()),
        )? != Some(conversation_id)
    {
        return Ok(());
    }
    request_send_typing(&session, conversation_id, state).await;
    Ok(())
}

async fn request_send_typing(
    session: &Session,
    conversation_id: ConversationId,
    state: TypingStateV2,
) -> bool {
    // Typing is lossy under overload: the frame is not sent and the caller learns it with `false`.
    match ask_user(session, |reply| Cmd::SendTyping {
        conversation_id,
        state,
        reply,
    })
    .await
    {
        UserReply::Done(sent) => sent,
        UserReply::Overloaded | UserReply::Cancelled => false,
    }
}

async fn request_sharing(session: &Session, enabled: bool) -> bool {
    matches!(
        ask_user(session, |reply| Cmd::SetSharing { enabled, reply }).await,
        UserReply::Done(Ok(()))
    )
}

async fn set_typing_sharing_for_session(session: &Session, enabled: bool) -> BridgeResult<()> {
    if !request_sharing(session, enabled).await {
        return Err(sharing_failed());
    }
    session.notify_live_context_changed();
    Ok(())
}

#[tauri::command]
pub(crate) async fn set_typing_sharing(
    window: tauri::WebviewWindow,
    app_state: tauri::State<'_, AppState>,
    enabled: bool,
) -> BridgeResult<()> {
    crate::require_main_or_composer(window.label())?;
    let session = app_state.require_session().await?;
    set_typing_sharing_for_session(&session, enabled).await
}

fn sharing_failed() -> crate::error::BridgeError {
    crate::error::BridgeError::new(
        "typing-sharing-failed",
        "Typing sharing could not be updated.",
    )
}

type LiveSocket = WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Outcome of a user request. Overload and cancellation are different: an overloaded request is
/// refused immediately, while a cancelled one ends with the session.
enum UserReply<T> {
    Done(T),
    Overloaded,
    Cancelled,
}

/// Supervisor control asks (ticks, inbound frames, confirmations, expiry). They are never refused for
/// overload: the supervisor issues them one at a time and awaits each reply, so their count is
/// bounded by construction. `None` means cancelled or the actor is gone.
async fn ask<T>(session: &Session, build: impl FnOnce(oneshot::Sender<T>) -> Cmd) -> Option<T> {
    if session.cancel.is_cancelled() {
        return None;
    }
    let sender = session.live_typing.sender()?;
    let (reply, received) = oneshot::channel();
    sender.send(build(reply)).ok()?;
    tokio::select! {
        _ = session.cancel.cancelled() => None,
        value = received => value.ok(),
    }
}

/// User requests (typing, sharing) are budgeted. Over budget they are refused with `Overloaded`,
/// which never ends the supervisor.
async fn ask_user<T>(
    session: &Session,
    build: impl FnOnce(oneshot::Sender<T>) -> Cmd,
) -> UserReply<T> {
    let Some(_slot) = session.live_typing.reserve_request() else {
        return UserReply::Overloaded;
    };
    match ask(session, build).await {
        Some(value) => UserReply::Done(value),
        None => UserReply::Cancelled,
    }
}

fn send_cmd(session: &Session, cmd: Cmd) -> bool {
    session
        .live_typing
        .sender()
        .is_some_and(|sender| sender.send(cmd).is_ok())
}

pub(crate) fn start(session: Arc<Session>) {
    let (commands, command_rx) = mpsc::unbounded_channel();
    let (sealed_tx, sealed_rx) = mpsc::channel(SEALED_QUEUE_LIMIT);
    let (published_tx, published_rx) = watch::channel(Published::default());
    let actor = TypingActor::new(session.clone(), sealed_tx, published_tx);
    let Ok(thread) = thread::Builder::new()
        .name("live-typing-actor".into())
        .spawn(move || actor.run(command_rx))
    else {
        return;
    };
    session.live_typing.install(commands.clone());
    let supervisor = tokio::spawn(supervise(session.clone(), sealed_rx, published_rx));
    session.track_worker(tokio::spawn(shutdown_actor(
        session.clone(),
        commands,
        thread,
        supervisor,
    )));
}

/// Shutdown is a non-lossy send. The join runs as a tracked worker, so session drain and its
/// deadline cover the actor exactly as they cover the other workers.
async fn shutdown_actor(
    session: Arc<Session>,
    commands: mpsc::UnboundedSender<Cmd>,
    thread: thread::JoinHandle<()>,
    supervisor: tokio::task::JoinHandle<()>,
) {
    session.cancel.cancelled().await;
    let _ = supervisor.await;
    let _ = commands.send(Cmd::Shutdown);
    let _ = tokio::task::spawn_blocking(move || thread.join()).await;
}

async fn socket_down_and_back_off(
    session: &Session,
    retry: &mut LiveRetry,
    connected_for: Duration,
    attempted_at: tokio::time::Instant,
) -> bool {
    session.live_typing.set_socket(false);
    let retry_delay = retry.after_connection(connected_for);
    let delay = live_backoff_delay(retry_delay);
    diagnostics::record(
        EVENT_LIVE_SOCKET,
        &[
            (FIELD_REASON, live_socket_reason::BACKOFF),
            (FIELD_DELAY_MS, millis_i64(delay)),
            (FIELD_ATTEMPT, i64::from(retry.attempt)),
        ],
    );
    wait_or_cancel(session, delay, attempted_at).await
}

async fn supervise(
    session: Arc<Session>,
    mut sealed: mpsc::Receiver<SealedFrame>,
    mut published: watch::Receiver<Published>,
) {
    let mut retry = LiveRetry::default();
    let mut probed = false;
    loop {
        let attempted_at = tokio::time::Instant::now();
        record_socket(live_socket_reason::CONNECTING);
        let mut socket = match connect(&session).await {
            Ok(socket) => socket,
            Err(()) => {
                record_socket(live_socket_reason::CONNECT_FAILED);
                if !probed {
                    probed = true;
                    let probe = session.api.get_json::<serde_json::Value>("/v1/live", 1024);
                    tokio::select! {
                        _ = session.cancel.cancelled() => return,
                        _ = probe => {}
                    }
                }
                if !socket_down_and_back_off(&session, &mut retry, Duration::ZERO, attempted_at)
                    .await
                {
                    return;
                }
                continue;
            }
        };
        if !server_hello(&mut socket, &session).await {
            record_socket(live_socket_reason::HELLO_REJECTED);
            drop(socket);
            let _ = send_cmd(&session, Cmd::SocketClosed);
            record_socket(live_socket_reason::CLOSED);
            if !socket_down_and_back_off(&session, &mut retry, Duration::ZERO, attempted_at).await {
                return;
            }
            continue;
        }
        record_socket(live_socket_reason::HELLO_OK);
        probed = false;
        let connected_at = Instant::now();
        let baseline = published.borrow().retirements;
        session.live_typing.set_socket(true);
        let end = run_socket(&session, &mut sealed, &mut published, baseline, &mut socket).await;
        drop(socket);
        let _ = send_cmd(&session, Cmd::SocketClosed);
        record_socket(live_socket_reason::CLOSED);
        session.live_typing.set_socket(false);
        if end == SocketEnd::Cancelled
            || !socket_down_and_back_off(&session, &mut retry, connected_at.elapsed(), attempted_at)
                .await
        {
            return;
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum SocketEnd {
    Cancelled,
    /// The socket must be closed and reconnected: transport loss, a suspend gap, or any internal
    /// retirement (Clock) that the actor published. A fresh incarnation needs a fresh handshake.
    Lost,
}

async fn run_socket(
    session: &Session,
    sealed: &mut mpsc::Receiver<SealedFrame>,
    published: &mut watch::Receiver<Published>,
    baseline: u64,
    socket: &mut LiveSocket,
) -> SocketEnd {
    // The periodic deadline is retained across socket traffic so a busy connection cannot defer
    // suspend detection indefinitely.
    let mut suspend_tick = tokio::time::interval(LIVE_SUSPEND_TICK);
    suspend_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        #[cfg(test)]
        session.live_typing.record_supervisor_turn();
        // A pending Expire already covers the published deadline; wait for the actor to publish.
        let deadline = if session.live_typing.expire_pending() {
            None
        } else {
            published.borrow().next_deadline
        };
        #[cfg(test)]
        if session.live_typing.expire_pending() && deadline.is_some() {
            session
                .live_typing
                .expiry_offers_while_pending
                .fetch_add(1, Ordering::AcqRel);
        }
        let expiry_delay = deadline.map(|deadline| {
            Duration::from_millis(deadline.saturating_sub(session.live_typing.mono_ms()))
        });
        tokio::select! {
            _ = session.cancel.cancelled() => return SocketEnd::Cancelled,
            changed = published.changed() => {
                if changed.is_err() {
                    return SocketEnd::Cancelled;
                }
                if published.borrow().retirements != baseline {
                    return SocketEnd::Lost;
                }
            }
            _ = session.live_context_wake.notified() => {
                record_socket(live_socket_reason::CONTEXT_WAKE);
                session.live_typing.request_reevaluate();
            }
            _ = suspend_tick.tick(), if {
                #[cfg(test)]
                {
                    session.live_typing.suspend_ticks_enabled()
                }
                #[cfg(not(test))]
                {
                    true
                }
            } => {
                match ask(session, |reply| Cmd::SuspendTick { reply }).await {
                    Some(false) => {}
                    Some(true) => return SocketEnd::Lost,
                    None => return SocketEnd::Cancelled,
                }
            }
            _ = async {
                match expiry_delay {
                    Some(delay) => sleep(delay).await,
                    None => std::future::pending().await,
                }
            } => {
                session.live_typing.mark_expire_queued();
                if !send_cmd(session, Cmd::Expire) {
                    return SocketEnd::Cancelled;
                }
            }
            frame = sealed.recv() => {
                let Some(frame) = frame else {
                    return SocketEnd::Cancelled;
                };
                match transmit(session, socket, frame).await {
                    Transmit::Sent | Transmit::Dropped => {}
                    Transmit::Lost => return SocketEnd::Lost,
                    Transmit::Cancelled => return SocketEnd::Cancelled,
                }
            }
            frame = socket.next() => match frame {
                Some(Ok(Message::Text(frame))) => {
                    let Some(outcome) = ask(session, |reply| Cmd::InboundFrame {
                        json: frame.to_string(),
                        reply,
                    })
                    .await
                    else {
                        return SocketEnd::Cancelled;
                    };
                    if outcome.suspended {
                        return SocketEnd::Lost;
                    }
                    if let Some(end) = send_inbound_outcome(session, socket, outcome).await {
                        return end;
                    }
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return SocketEnd::Lost,
                Some(Ok(_)) => {}
            }
        }
    }
}

async fn send_inbound_outcome<S>(
    session: &Session,
    socket: &mut WebSocketStream<S>,
    outcome: InboundOutcome,
) -> Option<SocketEnd>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    if let Some(reply) = outcome.wire {
        if !bounded_send(socket, &session.cancel, Message::Text(reply.into())).await {
            record_inbound(typing_inbound_outcome::REPLY_REFUSED);
            return Some(SocketEnd::Lost);
        }
        record_inbound(typing_inbound_outcome::REPLY_SENT);
        if let Some(mark) = outcome.mark {
            return send_follow_ups(session, socket, mark, outcome.follow_ups).await;
        }
    }
    None
}

/// Sends the replay follow-ups that trail a reply and records how many went out.
async fn send_follow_ups<S>(
    session: &Session,
    socket: &mut WebSocketStream<S>,
    mark: SealMark,
    follow_ups: Vec<String>,
) -> Option<SocketEnd>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let attempted = !follow_ups.is_empty();
    let mut sent = 0;
    let mut end = None;
    for json in follow_ups {
        let mark = SealMark {
            state: TypingStateV2::Started,
            ..mark
        };
        match transmit(session, socket, SealedFrame { json, mark }).await {
            Transmit::Sent => sent += 1,
            Transmit::Dropped => break,
            Transmit::Lost => {
                end = Some(SocketEnd::Lost);
                break;
            }
            Transmit::Cancelled => {
                end = Some(SocketEnd::Cancelled);
                break;
            }
        }
    }
    if attempted {
        diagnostics::record(
            EVENT_TYPING_INBOUND,
            &[
                (FIELD_OUTCOME, typing_inbound_outcome::FOLLOW_UPS_SENT),
                (FIELD_COUNT, sent),
            ],
        );
    }
    end
}

#[derive(Debug, PartialEq, Eq)]
enum Transmit {
    Sent,
    Dropped,
    Lost,
    Cancelled,
}

/// The final boundary: readiness is awaited first, then the actor confirms the frame's authority
/// (and the suspend clock) before the frame is handed to the socket.
async fn transmit<S>(session: &Session, socket: &mut S, frame: SealedFrame) -> Transmit
where
    S: Sink<Message> + Unpin,
{
    let ready = tokio::select! {
        _ = session.cancel.cancelled() => return Transmit::Cancelled,
        result = timeout(LIVE_IO_TIMEOUT, futures_util::future::poll_fn(|cx| Pin::new(&mut *socket).poll_ready(cx))) => result,
    };
    if !matches!(ready, Ok(Ok(()))) {
        record_send(typing_send_outcome::TRANSMIT_REFUSED);
        return Transmit::Lost;
    }
    let mark = frame.mark;
    match ask(session, |reply| Cmd::ConfirmTransmit { mark, reply }).await {
        Some(Admission::Transmit) => {}
        Some(Admission::Rejected) => {
            record_send(typing_send_outcome::NOT_CURRENT);
            return Transmit::Dropped;
        }
        Some(Admission::Suspended) => {
            record_send(typing_send_outcome::TRANSMIT_REFUSED);
            return Transmit::Lost;
        }
        None => return Transmit::Cancelled,
    }
    if Sink::start_send(Pin::new(&mut *socket), Message::Text(frame.json.into())).is_err() {
        record_send(typing_send_outcome::TRANSMIT_REFUSED);
        return Transmit::Lost;
    }
    tokio::select! {
        _ = session.cancel.cancelled() => Transmit::Cancelled,
        result = timeout(LIVE_IO_TIMEOUT, socket.flush()) => {
            if matches!(result, Ok(Ok(()))) {
                Transmit::Sent
            } else {
                record_send(typing_send_outcome::TRANSMIT_REFUSED);
                Transmit::Lost
            }
        }
    }
}

async fn bounded_send<S>(
    socket: &mut WebSocketStream<S>,
    cancel: &tokio_util::sync::CancellationToken,
    message: Message,
) -> bool
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    tokio::select! {
        _ = cancel.cancelled() => false,
        result = timeout(LIVE_IO_TIMEOUT, socket.send(message)) => matches!(result, Ok(Ok(()))),
    }
}

async fn connect(session: &Session) -> Result<LiveSocket, ()> {
    let request = live_request(session.api.origin(), session.api.bearer())?;
    let connector = crate::tls::websocket_connector(session.api.origin()).map_err(|_| ())?;
    let connecting = timeout(
        LIVE_CONNECT_TIMEOUT,
        tokio_tungstenite::connect_async_tls_with_config(
            request,
            Some(
                WebSocketConfig::default()
                    .max_message_size(Some(LIVE_MAX_FRAME))
                    .max_frame_size(Some(LIVE_MAX_FRAME)),
            ),
            true,
            connector,
        ),
    );
    tokio::select! {
        _ = session.cancel.cancelled() => Err(()),
        result = connecting => result.map_err(|_| ())?.map(|(socket, _)| socket).map_err(|_| ()),
    }
}

fn live_request(origin: &str, token: &str) -> Result<tungstenite::http::Request<()>, ()> {
    let url = format!("{origin}/v1/live")
        .replacen("https://", "wss://", 1)
        .replacen("http://", "ws://", 1);
    let mut request = url.into_client_request().map_err(|_| ())?;
    let mut bearer =
        tungstenite::http::HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| ())?;
    bearer.set_sensitive(true);
    request
        .headers_mut()
        .insert(tungstenite::http::header::AUTHORIZATION, bearer);
    Ok(request)
}

async fn server_hello(socket: &mut LiveSocket, session: &Session) -> bool {
    server_hello_with_timeout(socket, &session.cancel, LIVE_HELLO_TIMEOUT).await
}

async fn server_hello_with_timeout<S>(
    socket: &mut WebSocketStream<S>,
    cancel: &tokio_util::sync::CancellationToken,
    deadline: Duration,
) -> bool
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let next = tokio::select! {
        _ = cancel.cancelled() => return false,
        frame = timeout(deadline, socket.next()) => frame.ok().flatten(),
    };
    matches!(next, Some(Ok(Message::Text(text))) if serde_json::from_str::<LiveHelloV2>(&text).ok() == Some(LiveHelloV2::new()))
}

fn clock(started: Instant) -> LiveClock {
    LiveClock {
        wall_ms: wall_ms(),
        mono_ms: started.elapsed().as_millis().try_into().unwrap_or(u64::MAX),
    }
}

fn wall_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| duration.as_millis().try_into().ok())
        .unwrap_or(0)
}

fn suspend_detected(previous: (Instant, SystemTime), now: (Instant, SystemTime)) -> bool {
    let monotonic_elapsed = now.0.duration_since(previous.0);
    let Ok(wall_elapsed) = now.1.duration_since(previous.1) else {
        return true;
    };
    wall_elapsed > monotonic_elapsed.saturating_add(LIVE_SUSPEND_SKEW)
        || monotonic_elapsed > LIVE_SUSPEND_TICK.saturating_add(LIVE_SUSPEND_SKEW)
}

async fn wait_or_cancel(
    session: &Session,
    delay: Duration,
    attempted_at: tokio::time::Instant,
) -> bool {
    wait_or_cancel_with(
        session,
        delay,
        attempted_at,
        tokio::time::Instant::now(),
        tokio::time::sleep_until,
    )
    .await
}

async fn wait_or_cancel_with<S, F>(
    session: &Session,
    delay: Duration,
    attempted_at: tokio::time::Instant,
    now: tokio::time::Instant,
    sleep_until: S,
) -> bool
where
    S: Fn(tokio::time::Instant) -> F,
    F: std::future::Future<Output = ()>,
{
    let floor = attempted_at + Duration::from_secs(5);
    let deadline = (now + delay).max(floor);
    tokio::select! {
        biased;
        _ = session.cancel.cancelled() => false,
        _ = sleep_until(deadline) => true,
        _ = session.live_context_wake.notified() => {
            record_socket(live_socket_reason::CONTEXT_WAKE);
            tokio::select! {
                biased;
                _ = session.cancel.cancelled() => false,
                _ = sleep_until(floor) => true,
            }
        }
    }
}

fn live_backoff_delay(backoff: Duration) -> Duration {
    jitter(backoff).min(LIVE_MAX_BACKOFF)
}

struct LiveRetry {
    backoff: Duration,
    /// Position in the current run of unstable backoffs (0 after a stable connection). Diagnostics only.
    attempt: u32,
}

impl Default for LiveRetry {
    fn default() -> Self {
        Self {
            backoff: Duration::from_secs(1),
            attempt: 0,
        }
    }
}

impl LiveRetry {
    fn after_connection(&mut self, connected_for: Duration) -> Duration {
        if connected_for >= crate::sync::STABLE_CONNECTION {
            self.backoff = Duration::from_secs(1);
            self.attempt = 0;
            return self.backoff;
        }
        let retry_delay = self.backoff;
        self.backoff = next_live_backoff(self.backoff);
        self.attempt = self.attempt.saturating_add(1);
        retry_delay
    }
}

/// Records one live-socket transition (event 30) by its reason.
fn record_socket(reason: i64) {
    diagnostics::record(EVENT_LIVE_SOCKET, &[(FIELD_REASON, reason)]);
}

/// Why a typing send did not queue a frame. Each variant is one `typing_send` outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SendRefusal {
    NotSealed,
    NoTarget,
    NotCurrent,
    TransmitRefused,
}

impl SendRefusal {
    fn outcome(self) -> i64 {
        match self {
            Self::NotSealed => typing_send_outcome::NOT_SEALED,
            Self::NoTarget => typing_send_outcome::NO_TARGET,
            Self::NotCurrent => typing_send_outcome::NOT_CURRENT,
            Self::TransmitRefused => typing_send_outcome::TRANSMIT_REFUSED,
        }
    }
}

/// Records one typing send decision (event 31) by its outcome.
fn record_send(outcome: i64) {
    diagnostics::record(EVENT_TYPING_SEND, &[(FIELD_OUTCOME, outcome)]);
}

/// Records one inbound typing decision (event 32) by its outcome.
fn record_inbound(outcome: i64) {
    diagnostics::record(EVENT_TYPING_INBOUND, &[(FIELD_OUTCOME, outcome)]);
}

/// Records a core cause whose counter rose by `delta` since the actor's last read (event 29).
fn record_core_cause(code: u16, delta: u64) {
    diagnostics::record(
        EVENT_LIVE_TYPING,
        &[
            (FIELD_REASON, i64::from(code)),
            (FIELD_COUNT, i64::try_from(delta).unwrap_or(i64::MAX)),
        ],
    );
}

fn millis_i64(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

fn next_live_backoff(backoff: Duration) -> Duration {
    (backoff * 2).min(LIVE_MAX_BACKOFF)
}

#[cfg(test)]
fn process_inbound_frame(
    client: &Client,
    inbound: &mut InboundTyping,
    frame_json: &str,
    generation: Option<LiveEnableGeneration>,
    clock: LiveClock,
) -> Result<Option<String>, LiveError> {
    let outcome = client.open_typing_signal_v2_json(frame_json, clock)?;
    let reply = inbound
        .publish(outcome, generation, clock)
        .map(|frames| frames.reply);
    inbound.expire(clock.mono_ms);
    Ok(reply)
}

#[cfg(test)]
#[path = "live_typing_tests.rs"]
mod tests;
