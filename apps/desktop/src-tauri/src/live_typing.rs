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
    revoked: &HashSet<String>,
    composers: impl IntoIterator<Item = (&'a str, Option<&'a crate::composer_scope::MovedScope>)>,
) -> Vec<String> {
    let mut targets = vec![crate::tray::MAIN.to_owned()];
    targets.extend(composers.into_iter().filter_map(|(label, moved)| {
        let source = crate::tray::composer_conversation(label)?;
        (!revoked.contains(label)
            && crate::composer_scope::effective_conversation(
                source,
                moved,
                binding,
                conversation_id,
            ) == Some(conversation_id))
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
    let revoked = crate::revoked_windows(&state).clone();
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
        for target in
            typing_event_targets(event.conversation_id, &session.binding, &revoked, composers)
        {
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

#[tauri::command]
pub(crate) async fn set_typing_sharing(
    window: tauri::WebviewWindow,
    app_state: tauri::State<'_, AppState>,
    enabled: bool,
) -> BridgeResult<()> {
    crate::require_main_or_composer(window.label())?;
    let session = app_state.require_session().await?;
    if !request_sharing(&session, enabled).await {
        return Err(sharing_failed());
    }
    session.live_context_wake.notify_one();
    Ok(())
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
mod tests {
    use super::*;
    use crate::{
        session::Session,
        sync::apply_gateway_refresh,
        tests::{fixture_at, gateway, open, PHRASE},
    };
    use peppy_client_core::{
        RcsCapabilityState, RcsEligibility, RcsEligibilityProjection, RcsLinkStatusEvent,
    };
    use peppy_desktop_api::gateways::{CapabilitiesResponse, DevicesResponse};
    use tokio::net::TcpListener;

    const NOW_MS: i64 = 10_000;

    fn inputs(session: &Session) -> RcsSnapshotInputs<'_> {
        RcsSnapshotInputs {
            client: &session.client,
            now_ms: NOW_MS,
            unlocked: true,
        }
    }

    fn clock() -> LiveClock {
        LiveClock {
            wall_ms: NOW_MS,
            mono_ms: 1,
        }
    }

    fn roster_refresh(session: &Session, device_id: &str, revoked: bool) {
        let devices: DevicesResponse = serde_json::from_value(serde_json::json!({"devices": [
            {"device_id": device_id, "role": "gateway", "revoked": revoked}
        ]}))
        .unwrap();
        let capabilities: CapabilitiesResponse =
            serde_json::from_value(serde_json::json!({"capabilities": []})).unwrap();
        apply_gateway_refresh(session, &devices, &capabilities);
    }

    fn install_gateway(session: &Session, device_id: &str) {
        session.set_status(|status| {
            let mut view = gateway(device_id, true, false);
            view.simulated = false;
            status.gateways = vec![view];
        });
    }

    fn session_with_linked_eligible_gateway() -> (crate::tests::Fixture, Session, ConversationId) {
        session_with_linked_eligible_gateway_at("http://127.0.0.1:9")
    }

    fn session_with_linked_eligible_gateway_at(
        origin: &str,
    ) -> (crate::tests::Fixture, Session, ConversationId) {
        let fixture = fixture_at(origin);
        let session = open(&fixture, &fixture.binding, &[]);
        session
            .client
            .unlock(&fixture.profile, &fixture.header, PHRASE)
            .unwrap();
        let gateway_device_id: DeviceId = fixture.binding.device_id.parse().unwrap();
        let conversation_id = ConversationId::new();
        session
            .client
            .publish_rcs_capability(
                &RcsLinkStatusEvent {
                    gateway_device_id,
                    state: RcsCapabilityState::Linked,
                    availability: true,
                    health: true,
                    phone_responsive: true,
                    observed_at_ms: NOW_MS,
                    capability_revision: 1,
                    feature_bits: 1,
                    linked_since_ms: Some(NOW_MS),
                },
                &[RcsEligibilityProjection {
                    conversation_id,
                    eligibility: RcsEligibility::Eligible,
                    feature_bits: 1,
                    mapping_revision: 1,
                    observed_at_ms: NOW_MS,
                    gateway_device_id,
                }],
                NOW_MS,
            )
            .unwrap();
        install_gateway(&session, &fixture.binding.device_id);
        (fixture, session, conversation_id)
    }

    fn real_supervisor_session(
        origin: &str,
    ) -> (crate::tests::Fixture, Arc<Session>, ConversationId) {
        let (fixture, session, conversation_id) = session_with_linked_eligible_gateway_at(origin);
        let gateway_device_id: DeviceId = fixture.binding.device_id.parse().unwrap();
        let now_ms = wall_ms();
        session
            .client
            .publish_rcs_capability(
                &RcsLinkStatusEvent {
                    gateway_device_id,
                    state: RcsCapabilityState::Linked,
                    availability: true,
                    health: true,
                    phone_responsive: true,
                    observed_at_ms: now_ms,
                    capability_revision: 2,
                    feature_bits: 1,
                    linked_since_ms: Some(now_ms),
                },
                &[RcsEligibilityProjection {
                    conversation_id,
                    eligibility: RcsEligibility::Eligible,
                    feature_bits: 1,
                    mapping_revision: 2,
                    observed_at_ms: now_ms,
                    gateway_device_id,
                }],
                now_ms,
            )
            .unwrap();
        roster_refresh(&session, &fixture.binding.device_id, false);
        install_gateway(&session, &fixture.binding.device_id);
        (fixture, Arc::new(session), conversation_id)
    }

    /// Drives one actor synchronously: no thread, no socket, the test owns the message order.
    struct Harness {
        actor: TypingActor,
        sealed: mpsc::Receiver<SealedFrame>,
    }

    /// A gateway refresh payload built from the current status, with the roster under test.
    fn status_refresh(session: &Session, roster: &[&str], validated: bool) -> GatewayRefresh {
        let status = session.status.lock().unwrap();
        GatewayRefresh {
            gateways: status.gateways.clone(),
            device_role: validated.then(|| "gateway".to_owned()),
            rcs_roster_validated: validated,
            rcs_live_roster: roster.iter().map(|id| (*id).to_owned()).collect(),
            revoked_device_ids: status.revoked_device_ids.clone(),
        }
    }

    fn harness(session: &Arc<Session>) -> Harness {
        let (sealed_tx, sealed) = mpsc::channel(SEALED_QUEUE_LIMIT);
        let (published_tx, _published) = watch::channel(Published::default());
        Harness {
            actor: TypingActor::new(session.clone(), sealed_tx, published_tx),
            sealed,
        }
    }

    impl Harness {
        fn send(&mut self, cmd: Cmd) {
            self.actor.handle(cmd);
        }

        fn call<T>(&mut self, build: impl FnOnce(oneshot::Sender<T>) -> Cmd) -> T {
            let (reply, mut received) = oneshot::channel();
            self.actor.handle(build(reply));
            received.try_recv().expect("actor replied to the command")
        }

        fn send_typing(&mut self, conversation_id: ConversationId, state: TypingStateV2) -> bool {
            self.call(|reply| Cmd::SendTyping {
                conversation_id,
                state,
                reply,
            })
        }

        fn sharing(&mut self, enabled: bool) -> Result<(), ()> {
            self.call(|reply| Cmd::SetSharing { enabled, reply })
        }

        fn confirm(&mut self, mark: SealMark) -> Admission {
            self.call(|reply| Cmd::ConfirmTransmit { mark, reply })
        }

        fn next_mark(&mut self) -> SealMark {
            self.sealed
                .try_recv()
                .expect("a sealed frame was queued")
                .mark
        }
    }

    #[test]
    fn no_roster_does_not_enable_live_typing() {
        let (_, session, _) = session_with_linked_eligible_gateway();
        let status = session.status.lock().unwrap();
        let mut state = LiveTypingState::default();
        assert_eq!(
            state
                .apply(
                    &session.client,
                    enable_context(&status, inputs(&session)),
                    clock()
                )
                .unwrap(),
            None
        );
        assert_eq!(
            session.client.set_typing_sharing(true),
            Err(LiveError::Disabled)
        );
    }

    #[test]
    fn resident_keys_do_not_authorize_typing_when_displayed_encryption_is_unavailable() {
        let (fixture, session, conversation) = session_with_linked_eligible_gateway();
        roster_refresh(&session, &fixture.binding.device_id, false);
        install_gateway(&session, &fixture.binding.device_id);

        session.mismatch.store(true, Ordering::Release);
        let status = session.status.lock().unwrap();
        let inputs = snapshot_inputs(&session, &status, NOW_MS);
        assert!(resolve_typing_target(&status, inputs, conversation).is_none());
        assert!(enable_context(&status, snapshot_inputs(&session, &status, NOW_MS)).is_none());
        drop(status);

        session.mismatch.store(false, Ordering::Release);
        let active_epoch = session.client.key_status().unwrap().active_epoch.unwrap();
        session.set_status(|status| {
            status.vault = Some(crate::session::VaultSummary {
                epoch: active_epoch + 1,
                fingerprint: "synthetic-fingerprint".into(),
            });
        });
        let status = session.status.lock().unwrap();
        let inputs = snapshot_inputs(&session, &status, NOW_MS);
        assert!(resolve_typing_target(&status, inputs, conversation).is_none());
        assert!(enable_context(&status, snapshot_inputs(&session, &status, NOW_MS)).is_none());
    }

    #[test]
    fn live_request_targets_v2_endpoint_with_device_bearer() {
        let request = live_request("https://example.test", "device-token").unwrap();
        assert_eq!(request.uri(), "wss://example.test/v1/live");
        assert_eq!(
            request.headers()[tungstenite::http::header::AUTHORIZATION],
            "Bearer device-token"
        );
        assert_eq!(LiveHelloV2::new().protocol_version, 2);
    }

    #[test]
    fn probe_failure_backoff_is_jittered_and_capped() {
        assert_eq!(LIVE_MAX_BACKOFF, Duration::from_secs(60));
        assert_eq!(next_live_backoff(LIVE_MAX_BACKOFF), LIVE_MAX_BACKOFF);
        let mut retry = LiveRetry {
            backoff: LIVE_MAX_BACKOFF,
            attempt: 1,
        };
        assert_eq!(
            retry.after_connection(crate::sync::STABLE_CONNECTION),
            Duration::from_secs(1)
        );
        assert!(live_backoff_delay(LIVE_MAX_BACKOFF) <= LIVE_MAX_BACKOFF);
    }

    #[tokio::test]
    async fn context_wakes_respect_attempt_floor_and_cancellation() {
        let (_fixture, session, _) = session_with_linked_eligible_gateway();
        let start = tokio::time::Instant::now();
        let (clock, receiver) = watch::channel(start);
        let sleep_until = |deadline| {
            let mut receiver = receiver.clone();
            async move {
                while *receiver.borrow_and_update() < deadline {
                    receiver.changed().await.unwrap();
                }
            }
        };
        let mut retry = LiveRetry {
            backoff: Duration::from_secs(30),
            attempt: 0,
        };
        for (step, delay) in [(0, 30), (1, 60)] {
            let attempt = start + Duration::from_secs(step * 5);
            assert_eq!(
                retry.after_connection(Duration::ZERO),
                Duration::from_secs(delay)
            );
            session.live_context_wake.notify_one();
            let wait = wait_or_cancel_with(
                &session,
                Duration::from_secs(delay),
                attempt,
                attempt,
                &sleep_until,
            );
            tokio::pin!(wait);
            assert!(futures_util::poll!(&mut wait).is_pending());
            clock.send_replace(attempt + Duration::from_millis(4_999));
            assert!(futures_util::poll!(&mut wait).is_pending());
            clock.send_replace(attempt + Duration::from_secs(5));
            assert_eq!(futures_util::poll!(&mut wait), std::task::Poll::Ready(true));
        }
        assert_eq!(retry.backoff, Duration::from_secs(60));
        session.cancel.cancel();
        session.live_context_wake.notify_one();
        assert!(
            !wait_or_cancel_with(
                &session,
                Duration::from_secs(30),
                start,
                start,
                &sleep_until
            )
            .await
        );
    }

    #[tokio::test]
    async fn silent_peer_misses_the_hello_deadline() {
        let (stream, _silent_peer) = tokio::io::duplex(64);
        let mut socket =
            WebSocketStream::from_raw_socket(stream, tungstenite::protocol::Role::Client, None)
                .await;
        let cancel = tokio_util::sync::CancellationToken::new();

        assert!(!server_hello_with_timeout(&mut socket, &cancel, Duration::from_millis(10),).await);
    }

    #[test]
    fn disable_clears_inbound_display_state() {
        let peer = DeviceId::new();
        let conversation = ConversationId::new();
        let mut inbound = InboundTyping::default();
        inbound.update_peer(PeerSessionUpdate {
            peer_device_id: peer,
            replaced_session_token: None,
            current_session_token: 1,
            validation_revision: 1,
        });
        inbound.publish(
            display_outcome(peer, conversation, 1, 1, 1, 10),
            Some(LiveEnableGeneration(1)),
            clock(),
        );
        inbound.clear();
        assert!(inbound.displays.is_empty());
        assert!(inbound.peers.is_empty());
    }

    fn display_outcome(
        peer: DeviceId,
        conversation: ConversationId,
        generation: u64,
        token: u64,
        sequence: u64,
        deadline: u64,
    ) -> LiveOutcome {
        display_outcome_with_state(
            peer,
            conversation,
            generation,
            token,
            sequence,
            deadline,
            TypingStateV2::Started,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn display_outcome_with_state(
        peer: DeviceId,
        conversation: ConversationId,
        generation: u64,
        token: u64,
        sequence: u64,
        deadline: u64,
        state: TypingStateV2,
    ) -> LiveOutcome {
        LiveOutcome {
            generation: LiveEnableGeneration(generation),
            session_update: None,
            reply: None,
            follow_ups: Vec::new(),
            action: Some(LiveAction::Display {
                peer_device_id: peer,
                session_token: token,
                sequence,
                conversation_id: conversation,
                participant: None,
                state,
                deadline_mono: deadline,
            }),
        }
    }

    #[test]
    fn group_typing_remains_active_until_last_participant_expires() {
        let peer = DeviceId::new();
        let conversation = ConversationId::new();
        let mut inbound = InboundTyping::default();
        inbound.update_peer(PeerSessionUpdate {
            peer_device_id: peer,
            replaced_session_token: None,
            current_session_token: 1,
            validation_revision: 1,
        });
        for (participant, deadline) in [("+15550000001", 10), ("+15550000002", 20)] {
            let mut outcome = display_outcome(peer, conversation, 1, 1, 1, deadline);
            if let Some(LiveAction::Display {
                participant: member,
                ..
            }) = &mut outcome.action
            {
                *member = Some(participant.to_owned());
            }
            inbound.publish(outcome, Some(LiveEnableGeneration(1)), clock());
        }
        assert!(inbound.conversation_is_typing(conversation));
        inbound.expire(10);
        assert!(inbound.conversation_is_typing(conversation));
        inbound.expire(20);
        assert!(!inbound.conversation_is_typing(conversation));
    }

    #[test]
    fn publication_fence_drops_stale_generation_retired_tokens_and_replayed_sequences() {
        let peer = DeviceId::new();
        let conversation = ConversationId::new();
        let mut inbound = InboundTyping::default();
        inbound.update_peer(PeerSessionUpdate {
            peer_device_id: peer,
            replaced_session_token: None,
            current_session_token: 2,
            validation_revision: 1,
        });
        inbound.publish(
            display_outcome(peer, conversation, 1, 2, 2, 10),
            Some(LiveEnableGeneration(2)),
            clock(),
        );
        assert!(inbound.displays.is_empty());
        inbound.publish(
            display_outcome(peer, conversation, 2, 1, 2, 10),
            Some(LiveEnableGeneration(2)),
            clock(),
        );
        assert!(inbound.displays.is_empty());
        inbound.publish(
            display_outcome(peer, conversation, 2, 2, 2, 10),
            Some(LiveEnableGeneration(2)),
            clock(),
        );
        assert_eq!(inbound.displays.len(), 1);
        inbound.publish(
            display_outcome(peer, conversation, 2, 2, 2, 11),
            Some(LiveEnableGeneration(2)),
            clock(),
        );
        assert_eq!(inbound.displays[&(conversation, None)].deadline_mono, 10);
        assert_eq!(
            inbound.displays[&(conversation, None)]
                .expires_at_ms
                .as_deref(),
            Some("10009")
        );
    }

    #[test]
    fn typing_events_follow_the_current_composer_mapping() {
        let source = ConversationId::new();
        let moved_to = ConversationId::new();
        let binding = crate::credentials::Binding {
            origin: "https://example.test".into(),
            vault_id: "vault".into(),
            device_id: "device".into(),
        };
        let moved = crate::composer_scope::MovedScope {
            binding: binding.clone(),
            conversation: moved_to,
        };
        let source_label = format!("{}{}", crate::tray::COMPOSER_PREFIX, source);
        let target_label = format!("{}{}", crate::tray::COMPOSER_PREFIX, moved_to);

        assert_eq!(
            typing_event_targets(
                moved_to,
                &binding,
                &HashSet::new(),
                [
                    (source_label.as_str(), Some(&moved)),
                    (target_label.as_str(), None),
                ],
            ),
            vec![
                crate::tray::MAIN.to_owned(),
                source_label.clone(),
                target_label
            ]
        );

        // A revoked window gets no typing event, even when its installed scope names the conversation.
        let revoked = HashSet::from([source_label.clone()]);
        assert_eq!(
            typing_event_targets(
                moved_to,
                &binding,
                &revoked,
                [(source_label.as_str(), Some(&moved))],
            ),
            vec![crate::tray::MAIN.to_owned()]
        );
    }

    #[test]
    fn clearing_an_active_display_queues_a_stopped_window_event() {
        let peer = DeviceId::new();
        let conversation = ConversationId::new();
        let mut inbound = InboundTyping::default();
        inbound.update_peer(PeerSessionUpdate {
            peer_device_id: peer,
            replaced_session_token: None,
            current_session_token: 1,
            validation_revision: 1,
        });
        inbound.publish(
            display_outcome(peer, conversation, 1, 1, 1, 10),
            Some(LiveEnableGeneration(1)),
            clock(),
        );
        inbound.events.clear();

        inbound.clear();

        let event = inbound.drain_events().next().unwrap();
        assert_eq!(
            serde_json::to_value(event).unwrap(),
            serde_json::json!({
                "conversationId": conversation,
                "state": "stopped"
            })
        );
    }

    #[test]
    fn peer_replacement_clears_owned_displays_and_rejects_stale_revisions() {
        let peer = DeviceId::new();
        let conversation = ConversationId::new();
        let mut inbound = InboundTyping::default();
        assert!(inbound.update_peer(PeerSessionUpdate {
            peer_device_id: peer,
            replaced_session_token: None,
            current_session_token: 1,
            validation_revision: 2,
        }));
        inbound.publish(
            display_outcome(peer, conversation, 1, 1, 1, 20),
            Some(LiveEnableGeneration(1)),
            clock(),
        );
        inbound.events.clear();

        assert!(inbound.update_peer(PeerSessionUpdate {
            peer_device_id: peer,
            replaced_session_token: Some(1),
            current_session_token: 2,
            validation_revision: 3,
        }));
        assert!(!inbound.displays.contains_key(&(conversation, None)));
        let stopped = inbound.drain_events().next().unwrap();
        assert_eq!(stopped.conversation_id, conversation);
        assert_eq!(stopped.state, TypingStateV2::Stopped);

        assert!(!inbound.update_peer(PeerSessionUpdate {
            peer_device_id: peer,
            replaced_session_token: Some(2),
            current_session_token: 3,
            validation_revision: 3,
        }));
        assert_eq!(inbound.peers[&peer], (2, 3));
    }

    #[test]
    fn pruned_peer_install_without_a_replaced_token_clears_fences_for_a_lower_sequence() {
        let peer = DeviceId::new();
        let conversation = ConversationId::new();
        let mut inbound = InboundTyping::default();
        assert!(inbound.update_peer(PeerSessionUpdate {
            peer_device_id: peer,
            replaced_session_token: None,
            current_session_token: 1,
            validation_revision: 1,
        }));
        inbound.publish(
            display_outcome(peer, conversation, 1, 1, 9, 20),
            Some(LiveEnableGeneration(1)),
            clock(),
        );
        inbound.events.clear();

        assert!(inbound.update_peer(PeerSessionUpdate {
            peer_device_id: peer,
            replaced_session_token: None,
            current_session_token: 2,
            validation_revision: 2,
        }));
        inbound.publish(
            display_outcome(peer, conversation, 1, 2, 1, 20),
            Some(LiveEnableGeneration(1)),
            clock(),
        );

        assert_eq!(inbound.displays[&(conversation, None)].session_token, 2);
        assert_eq!(inbound.sequences.len(), 1);
        assert_eq!(inbound.peers.len(), 1);
    }

    #[test]
    fn repeated_pruned_peer_installs_keep_host_fences_bounded() {
        let peer = DeviceId::new();
        let mut inbound = InboundTyping::default();
        for revision in 1..=256 {
            assert!(inbound.update_peer(PeerSessionUpdate {
                peer_device_id: peer,
                replaced_session_token: None,
                current_session_token: revision,
                validation_revision: revision,
            }));
            let conversation = ConversationId::new();
            inbound.publish(
                display_outcome(peer, conversation, 1, revision, 1, 20),
                Some(LiveEnableGeneration(1)),
                clock(),
            );
        }

        assert_eq!(inbound.peers.len(), 1);
        assert_eq!(inbound.sequences.len(), 1);
        assert_eq!(inbound.displays.len(), 1);
    }

    #[test]
    fn next_display_expiry_uses_the_earliest_active_deadline() {
        let peer = DeviceId::new();
        let first = ConversationId::new();
        let second = ConversationId::new();
        let mut inbound = InboundTyping::default();
        inbound.update_peer(PeerSessionUpdate {
            peer_device_id: peer,
            replaced_session_token: None,
            current_session_token: 1,
            validation_revision: 1,
        });
        inbound.publish(
            display_outcome(peer, first, 1, 1, 1, 20),
            Some(LiveEnableGeneration(1)),
            clock(),
        );
        inbound.publish(
            display_outcome(peer, second, 1, 1, 2, 10),
            Some(LiveEnableGeneration(1)),
            clock(),
        );

        assert_eq!(inbound.next_deadline(), Some(10));
    }

    #[test]
    fn emit_fence_drops_cancelled_stale_and_expired_starts() {
        let peer = DeviceId::new();
        let conversation = ConversationId::new();
        let mut inbound = InboundTyping::default();
        inbound.update_peer(PeerSessionUpdate {
            peer_device_id: peer,
            replaced_session_token: None,
            current_session_token: 1,
            validation_revision: 1,
        });
        inbound.publish(
            display_outcome(peer, conversation, 1, 1, 1, 10),
            Some(LiveEnableGeneration(1)),
            clock(),
        );
        assert!(
            drain_publishable_events(&mut inbound, Some(LiveEnableGeneration(2)), false, 1,)
                .is_empty()
        );
        inbound.publish(
            display_outcome(peer, conversation, 1, 1, 2, 10),
            Some(LiveEnableGeneration(1)),
            clock(),
        );
        assert!(
            drain_publishable_events(&mut inbound, Some(LiveEnableGeneration(1)), true, 1,)
                .is_empty()
        );
        inbound.publish(
            display_outcome(peer, conversation, 1, 1, 3, 10),
            Some(LiveEnableGeneration(1)),
            clock(),
        );
        assert!(
            drain_publishable_events(&mut inbound, Some(LiveEnableGeneration(1)), false, 10,)
                .is_empty()
        );
    }

    #[test]
    fn expiry_and_gateway_intent_never_publish() {
        let peer = DeviceId::new();
        let conversation = ConversationId::new();
        let mut inbound = InboundTyping::default();
        inbound.update_peer(PeerSessionUpdate {
            peer_device_id: peer,
            replaced_session_token: None,
            current_session_token: 1,
            validation_revision: 1,
        });
        inbound.publish(
            display_outcome(peer, conversation, 1, 1, 1, 10),
            Some(LiveEnableGeneration(1)),
            clock(),
        );
        inbound.expire(10);
        assert!(inbound.displays.is_empty());
        let outcome = LiveOutcome {
            generation: LiveEnableGeneration(1),
            session_update: None,
            reply: None,
            follow_ups: Vec::new(),
            action: Some(LiveAction::GatewayTypingIntent {
                peer_device_id: peer,
                session_token: 1,
                sequence: 2,
                conversation_id: conversation,
                participant: None,
                state: TypingStateV2::Started,
                deadline_mono: 11,
            }),
        };
        inbound.publish(outcome, Some(LiveEnableGeneration(1)), clock());
        assert!(inbound.displays.is_empty());
        assert_eq!(inbound.gateway_intent_drops, 1);
    }

    fn upload(client: &Client) -> Vec<peppy_client_core::Envelope> {
        let pending = client.pending_outbox().unwrap();
        for envelope in &pending {
            client.ack_outbox(envelope.envelope_id).unwrap();
        }
        pending
    }

    fn sync(client: &Client, envelopes: &[peppy_client_core::Envelope]) {
        for (index, envelope) in envelopes.iter().enumerate() {
            let cursor = peppy_client_core::Cursor(index as u64 + 1);
            let result = client.ingest(envelope, cursor).unwrap();
            assert!(matches!(
                result,
                peppy_client_core::IngestResult::Journaled
                    | peppy_client_core::IngestResult::Duplicate
            ));
        }
        client.apply_pending(100).unwrap();
    }

    #[test]
    fn real_clients_complete_challenge_ack_then_publish_display() {
        use peppy_client_core::{ClientConfig, DatabaseKey, KeyProfile, VaultId};
        use peppy_crypto::{create_vault_check_header, derive_root_key};
        use peppy_protocol::{TypingOriginV2, TypingStateV2};
        let directory = tempfile::tempdir().unwrap();
        let vault_id = VaultId::new();
        let profile = KeyProfile::new(vault_id.0, 1).unwrap();
        let root = derive_root_key(PHRASE, &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        let sender_config = ClientConfig {
            database_path: directory.path().join("a.db"),
            vault_id,
            device_id: DeviceId::new(),
        };
        let receiver_config = ClientConfig {
            database_path: directory.path().join("b.db"),
            vault_id,
            device_id: DeviceId::new(),
        };
        let sender =
            Client::open(sender_config.clone(), DatabaseKey::new(&[7; 32]).unwrap()).unwrap();
        let receiver =
            Client::open(receiver_config.clone(), DatabaseKey::new(&[7; 32]).unwrap()).unwrap();
        for client in [&sender, &receiver] {
            client.unlock(&profile, &header, PHRASE).unwrap();
        }
        let conversation = ConversationId::new();
        sender
            .publish_rcs_capability(
                &RcsLinkStatusEvent {
                    gateway_device_id: sender_config.device_id,
                    state: RcsCapabilityState::Linked,
                    availability: true,
                    health: true,
                    phone_responsive: true,
                    observed_at_ms: 1_000,
                    capability_revision: 1,
                    feature_bits: 1,
                    linked_since_ms: Some(1_000),
                },
                &[RcsEligibilityProjection {
                    conversation_id: conversation,
                    eligibility: RcsEligibility::Eligible,
                    feature_bits: 1,
                    mapping_revision: 1,
                    observed_at_ms: 1_000,
                    gateway_device_id: sender_config.device_id,
                }],
                1_000,
            )
            .unwrap();
        sync(&receiver, &upload(&sender));

        let roster = vec![sender_config.device_id, receiver_config.device_id];
        for (client, local_executor) in [
            (&sender, LiveExecutor::CurrentGateway),
            (&receiver, LiveExecutor::None),
        ] {
            client
                .enable_live_typing(
                    LiveEnableContext {
                        trusted_roster: roster.clone(),
                        local_gateway_device_id: sender_config.device_id,
                        local_executor,
                    },
                    LiveClock {
                        wall_ms: 1_000,
                        mono_ms: 1_000,
                    },
                )
                .unwrap();
        }
        let first = sender
            .seal_typing_signal_v2(
                conversation,
                sender_config.device_id,
                TypingOriginV2::GoogleContact,
                None,
                TypingStateV2::Started,
                LiveClock {
                    wall_ms: 1_001,
                    mono_ms: 1_001,
                },
            )
            .unwrap()
            .unwrap();
        let mut inbound = InboundTyping::default();
        let challenge = process_inbound_frame(
            &receiver,
            &mut inbound,
            &serde_json::to_string(&first.signal).unwrap(),
            Some(LiveEnableGeneration(1)),
            LiveClock {
                wall_ms: 1_001,
                mono_ms: 1_001,
            },
        )
        .unwrap()
        .unwrap();
        let challenge_clock = LiveClock {
            wall_ms: 1_002,
            mono_ms: 1_002,
        };
        let outcome = sender
            .open_typing_signal_v2_json(&challenge, challenge_clock)
            .unwrap();
        assert_eq!(outcome.follow_ups.len(), 1);
        assert!(InboundTyping::default()
            .publish(
                outcome.clone(),
                Some(LiveEnableGeneration(2)),
                challenge_clock
            )
            .is_none());
        let (_fixture, session, _) = real_supervisor_session("http://127.0.0.1:9");
        let suspend = Arc::new(TestSuspendClock::new());
        session.live_typing.install_suspend_clock(suspend.clone());
        let mut h = harness(&session);
        h.send(Cmd::SocketUp);
        suspend.set(LIVE_SUSPEND_TICK + LIVE_SUSPEND_SKEW + Duration::from_secs(2));
        let suspended = h.actor.publish_inbound(outcome.clone(), challenge_clock);
        assert!(suspended.suspended);
        assert!(suspended.wire.is_none());
        assert!(suspended.follow_ups.is_empty());
        let frames = InboundTyping::default()
            .publish(outcome, Some(LiveEnableGeneration(1)), challenge_clock)
            .unwrap();
        let frames: Vec<_> = std::iter::once(frames.reply)
            .chain(frames.follow_ups)
            .collect();
        assert_eq!(frames.len(), 2, "ack must be followed by the active start");
        let ack = &frames[0];
        assert_eq!(
            process_inbound_frame(
                &receiver,
                &mut inbound,
                ack,
                Some(LiveEnableGeneration(1)),
                LiveClock {
                    wall_ms: 1_003,
                    mono_ms: 1_003,
                },
            ),
            Ok(None)
        );
        assert_eq!(
            process_inbound_frame(
                &receiver,
                &mut inbound,
                &frames[1],
                Some(LiveEnableGeneration(1)),
                LiveClock {
                    wall_ms: 1_003,
                    mono_ms: 1_003,
                },
            ),
            Ok(None)
        );
        assert!(inbound.displays.contains_key(&(conversation, None)));
        let second = sender
            .seal_typing_signal_v2(
                conversation,
                sender_config.device_id,
                TypingOriginV2::GoogleContact,
                None,
                TypingStateV2::Started,
                LiveClock {
                    wall_ms: 4_001,
                    mono_ms: 4_001,
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            process_inbound_frame(
                &receiver,
                &mut inbound,
                &serde_json::to_string(&second.signal).unwrap(),
                Some(LiveEnableGeneration(1)),
                LiveClock {
                    wall_ms: 4_001,
                    mono_ms: 4_001,
                },
            ),
            Ok(None)
        );
        assert!(inbound.displays.contains_key(&(conversation, None)));
    }

    #[test]
    fn host_clock_uses_one_monotonic_origin() {
        let fixture = fixture_at("http://127.0.0.1:9");
        let session = open(&fixture, &fixture.binding, &[]);
        let first = session.live_typing.clock();
        std::thread::sleep(Duration::from_millis(2));
        let second = session.live_typing.clock();

        assert!(second.mono_ms > first.mono_ms);
    }

    #[test]
    fn suspend_detector_retires_on_wall_or_monotonic_gap() {
        let mono = Instant::now();
        let wall = SystemTime::now();
        assert!(suspend_detected(
            (mono, wall),
            (
                mono + LIVE_SUSPEND_TICK,
                wall + LIVE_SUSPEND_TICK + LIVE_SUSPEND_SKEW + Duration::from_millis(1)
            ),
        ));
        assert!(suspend_detected(
            (mono, wall),
            (
                mono + LIVE_SUSPEND_TICK + LIVE_SUSPEND_SKEW + Duration::from_millis(1),
                wall + LIVE_SUSPEND_TICK
            ),
        ));
        assert!(!suspend_detected(
            (mono, wall),
            (mono + LIVE_SUSPEND_TICK, wall + LIVE_SUSPEND_TICK),
        ));
    }

    #[test]
    fn socket_up_enables_and_socket_down_retires_with_a_new_generation_on_reconnect() {
        let (_, session, _) = real_supervisor_session("http://127.0.0.1:9");
        let mut h = harness(&session);
        h.send(Cmd::SocketUp);
        let first = h.actor.state.generation();
        assert!(first.is_some());
        h.send(Cmd::SocketDown);
        assert_eq!(h.actor.state.generation(), None);
        assert_eq!(
            session.client.set_typing_sharing(true),
            Err(LiveError::Disabled)
        );
        h.send(Cmd::SocketUp);
        assert_ne!(first, h.actor.state.generation());
    }

    #[test]
    fn repeated_unstable_connections_escalate_backoff_without_waiting() {
        let mut retry = LiveRetry::default();
        let observed: Vec<_> = (0..7)
            .map(|_| retry.after_connection(Duration::ZERO))
            .collect();
        assert_eq!(observed, [1, 2, 4, 8, 16, 32, 60].map(Duration::from_secs));
    }

    #[test]
    fn disconnected_time_does_not_make_an_unstable_connection_stable() {
        #[derive(Default)]
        struct FakeClock(Duration);

        impl FakeClock {
            fn now(&self) -> Duration {
                self.0
            }

            fn advance(&mut self, duration: Duration) {
                self.0 += duration;
            }
        }

        let mut retry = LiveRetry::default();
        let mut clock = FakeClock::default();
        let first_connected_at = clock.now();
        clock.advance(Duration::from_millis(1));
        assert_eq!(
            retry.after_connection(clock.now() - first_connected_at),
            Duration::from_secs(1)
        );

        clock.advance(Duration::from_secs(64));
        let second_connected_at = clock.now();
        clock.advance(Duration::from_millis(1));
        assert_eq!(
            retry.after_connection(clock.now() - second_connected_at),
            Duration::from_secs(2)
        );
    }

    #[test]
    fn a_stable_connection_resets_the_current_retry_immediately() {
        let mut retry = LiveRetry::default();
        for _ in 0..10 {
            retry.after_connection(Duration::ZERO);
        }

        assert_eq!(
            retry.after_connection(crate::sync::STABLE_CONNECTION),
            Duration::from_secs(1)
        );
        assert_eq!(
            retry.after_connection(Duration::ZERO),
            Duration::from_secs(1)
        );
    }

    #[test]
    fn ineligible_conversation_has_no_target() {
        let (_, session, _) = session_with_linked_eligible_gateway();
        let status = session.status.lock().unwrap();
        assert!(resolve_typing_target(&status, inputs(&session), ConversationId::new()).is_none());
    }

    #[tokio::test]
    async fn coalesced_devices_only_refresh_keeps_pending_capabilities() {
        use axum::{routing::get, Json, Router};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fixture =
            crate::tests::fixture_at(&format!("http://{}", listener.local_addr().unwrap()));
        let peer = uuid::Uuid::new_v4().to_string();
        let devices = serde_json::json!({"devices": [
            {"device_id": fixture.binding.device_id, "role": "device", "revoked": false},
            {"device_id": peer, "role": "gateway", "revoked": false}
        ]});
        let capabilities = serde_json::json!({"capabilities": [{
            "device_id": peer, "simulator": false,
            "capabilities": {"sims": [{"subscription_id": "sim", "sms": "available", "mms": "unavailable"}]}
        }]});
        let calls = Arc::new(AtomicUsize::new(0));
        let app = Router::new()
            .route(
                "/v1/devices",
                get(move || {
                    let devices = devices.clone();
                    async move { Json(devices) }
                }),
            )
            .route(
                "/v1/capabilities",
                get(move || {
                    let first = calls.fetch_add(1, Ordering::SeqCst) == 0;
                    let capabilities = capabilities.clone();
                    async move {
                        if first {
                            (axum::http::StatusCode::OK, Json(capabilities))
                        } else {
                            (
                                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                                Json(serde_json::json!({})),
                            )
                        }
                    }
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let session = Arc::new(crate::tests::open(&fixture, &fixture.binding, &[]));
        let (sender, _receiver) = mpsc::unbounded_channel();
        session.live_typing.install(sender);
        crate::sync::refresh_gateways(&session).await.unwrap();
        assert!(crate::sync::refresh_gateways(&session).await.is_err());
        let pending = session.live_typing.take_refresh().unwrap();
        assert!(pending.superseded);
        assert!(pending
            .refresh
            .gateways
            .iter()
            .any(|view| view.id == peer && view.supports_sms));
        server.abort();
    }

    #[test]
    fn gateway_refresh_roster_enables_live_typing() {
        let (fixture, session, _) = session_with_linked_eligible_gateway();
        roster_refresh(&session, &fixture.binding.device_id, false);
        install_gateway(&session, &fixture.binding.device_id);
        let status = session.status.lock().unwrap();
        let context = enable_context(&status, inputs(&session)).unwrap();
        assert_eq!(
            context.local_executor,
            peppy_client_core::LiveExecutor::None
        );
        assert_eq!(context.trusted_roster.len(), 1);
        let generation = LiveTypingState::default()
            .apply(&session.client, Some(context), clock())
            .unwrap();
        assert!(generation.is_some());
    }

    #[test]
    fn revocation_disables_live_typing() {
        let (fixture, session, _) = session_with_linked_eligible_gateway();
        roster_refresh(&session, &fixture.binding.device_id, false);
        install_gateway(&session, &fixture.binding.device_id);
        let mut state = LiveTypingState::default();
        let context = {
            let status = session.status.lock().unwrap();
            enable_context(&status, inputs(&session))
        };
        state.apply(&session.client, context, clock()).unwrap();
        roster_refresh(&session, &fixture.binding.device_id, true);
        let context = {
            let status = session.status.lock().unwrap();
            enable_context(&status, inputs(&session))
        };
        state.apply(&session.client, context, clock()).unwrap();
        assert_eq!(state.generation(), None);
        assert_eq!(
            session.client.set_typing_sharing(true),
            Err(LiveError::Disabled)
        );
    }

    #[test]
    fn roster_change_creates_a_new_generation() {
        let (fixture, session, _) = session_with_linked_eligible_gateway();
        roster_refresh(&session, &fixture.binding.device_id, false);
        install_gateway(&session, &fixture.binding.device_id);
        let mut state = LiveTypingState::default();
        let first = {
            let status = session.status.lock().unwrap();
            state.apply(
                &session.client,
                enable_context(&status, inputs(&session)),
                clock(),
            )
        }
        .unwrap()
        .unwrap();
        session.set_status(|status| status.rcs_live_roster.push(DeviceId::new().to_string()));
        let second = {
            let status = session.status.lock().unwrap();
            state.apply(
                &session.client,
                enable_context(&status, inputs(&session)),
                clock(),
            )
        }
        .unwrap()
        .unwrap();
        assert_ne!(first, second);
    }

    #[test]
    fn sealed_start_is_rejected_after_gateway_revocation() {
        let (_fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
        let mut h = harness(&session);
        h.send(Cmd::SocketUp);
        assert!(h.send_typing(conversation, TypingStateV2::Started));
        let mark = h.next_mark();

        h.send(Cmd::GatewayRefresh(status_refresh(&session, &[], false)));

        assert_eq!(h.confirm(mark), Admission::Rejected);
        assert_eq!(
            session.client.set_typing_sharing(true),
            Err(LiveError::Disabled)
        );
    }

    #[test]
    fn gateway_round_trip_converges_core_and_host_generations() {
        let (fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
        let gateway_id = fixture.binding.device_id.clone();
        let mut h = harness(&session);
        h.send(Cmd::SocketUp);
        let first = h.actor.state.generation();

        let other = DeviceId::new().to_string();
        h.send(Cmd::GatewayRefresh(status_refresh(
            &session,
            &[other.as_str()],
            true,
        )));
        assert_eq!(h.actor.state.generation(), None);
        assert_eq!(
            session.client.set_typing_sharing(true),
            Err(LiveError::Disabled)
        );

        h.send(Cmd::GatewayRefresh(status_refresh(
            &session,
            &[gateway_id.as_str()],
            true,
        )));
        assert!(h.actor.state.generation().is_some());
        assert_ne!(first, h.actor.state.generation());

        assert!(h.send_typing(conversation, TypingStateV2::Started));
        let mark = h.next_mark();
        assert_eq!(mark.seq, h.actor.enabled_seq);
        assert_eq!(h.confirm(mark), Admission::Transmit);
    }

    #[test]
    fn pre_off_stop_is_admitted_and_post_off_frames_seal_nothing() {
        let (_fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
        let mut h = harness(&session);
        h.send(Cmd::SocketUp);
        assert!(h.send_typing(conversation, TypingStateV2::Started));
        let start = h.next_mark();
        assert!(h.send_typing(conversation, TypingStateV2::Stopped));
        let stop = h.next_mark();

        assert_eq!(h.sharing(false), Ok(()));
        assert_eq!(h.confirm(stop), Admission::Transmit);
        assert_eq!(h.confirm(start), Admission::Rejected);
        assert!(!h.send_typing(conversation, TypingStateV2::Started));
        assert!(!h.send_typing(conversation, TypingStateV2::Stopped));
        assert!(h.sealed.try_recv().is_err());
    }

    #[test]
    fn off_then_on_does_not_admit_a_start_sealed_before_the_off() {
        let (_fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
        let mut h = harness(&session);
        h.send(Cmd::SocketUp);
        assert!(h.send_typing(conversation, TypingStateV2::Started));
        let start = h.next_mark();

        assert_eq!(h.sharing(false), Ok(()));
        assert_eq!(h.sharing(true), Ok(()));

        assert_eq!(h.confirm(start), Admission::Rejected);
    }

    #[test]
    fn sharing_update_while_disabled_commits_the_preference() {
        let (_fixture, session, _) = real_supervisor_session("http://127.0.0.1:9");
        let mut h = harness(&session);
        assert_eq!(h.sharing(false), Ok(()));
        assert!(!h.actor.sharing);
        assert_eq!(h.actor.sharing_epoch, 1);
        assert_eq!(h.sharing(true), Ok(()));
        assert!(h.actor.sharing);
    }

    #[test]
    fn sharing_update_with_a_store_error_commits_nothing() {
        let (_fixture, session, _) = real_supervisor_session("http://127.0.0.1:9");
        let mut h = harness(&session);
        let client = session.client.clone();
        let poisoned = std::thread::spawn(move || {
            let _store = client.hold_store_lock_for_test().unwrap();
            panic!("poisons the synthetic store for this test");
        })
        .join();
        assert!(poisoned.is_err());

        assert_eq!(h.sharing(false), Err(()));
        assert!(h.actor.sharing);
        assert_eq!(h.actor.sharing_epoch, 0);
    }

    #[test]
    fn clock_gap_before_confirm_retires_and_rejects_the_queued_start() {
        let (_fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
        let clock = Arc::new(TestSuspendClock::new());
        session.live_typing.install_suspend_clock(clock.clone());
        let mut h = harness(&session);
        h.send(Cmd::SocketUp);
        assert!(h.send_typing(conversation, TypingStateV2::Started));
        let mark = h.next_mark();

        clock.set(LIVE_SUSPEND_TICK + LIVE_SUSPEND_SKEW + Duration::from_secs(2));

        assert_eq!(h.confirm(mark), Admission::Suspended);
        assert_eq!(
            session.client.set_typing_sharing(true),
            Err(LiveError::Disabled)
        );
    }

    #[test]
    fn clock_gap_before_inbound_withholds_started_and_retires_the_display() {
        let (_fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
        let suspend = Arc::new(TestSuspendClock::new());
        session.live_typing.install_suspend_clock(suspend.clone());
        let mut h = harness(&session);
        h.send(Cmd::SocketUp);
        let generation = h.actor.state.generation().unwrap().0;
        let peer = DeviceId::new();
        h.actor.inbound.update_peer(PeerSessionUpdate {
            peer_device_id: peer,
            replaced_session_token: None,
            current_session_token: 1,
            validation_revision: 1,
        });
        let first = h.actor.publish_inbound(
            display_outcome(peer, conversation, generation, 1, 1, 20_000),
            clock(),
        );
        assert!(!first.suspended);
        assert!(h.actor.inbound.displays.contains_key(&(conversation, None)));

        suspend.set(LIVE_SUSPEND_TICK + LIVE_SUSPEND_SKEW + Duration::from_secs(2));
        let started = h.actor.publish_inbound(
            display_outcome(peer, conversation, generation, 1, 2, 20_000),
            clock(),
        );
        assert!(started.suspended);
        assert!(!h.actor.inbound.displays.contains_key(&(conversation, None)));
        assert_eq!(
            session.client.set_typing_sharing(true),
            Err(LiveError::Disabled)
        );
    }

    #[test]
    fn socket_close_clears_active_display_before_resetting_counts() {
        let (_fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
        let mut h = harness(&session);
        h.send(Cmd::SocketUp);
        let generation = h.actor.state.generation().unwrap().0;
        let peer = DeviceId::new();
        h.actor.inbound.update_peer(PeerSessionUpdate {
            peer_device_id: peer,
            replaced_session_token: None,
            current_session_token: 1,
            validation_revision: 1,
        });
        h.actor.inbound.publish(
            display_outcome(peer, conversation, generation, 1, 1, 20_000),
            Some(LiveEnableGeneration(generation)),
            clock(),
        );
        assert!(h.actor.inbound.displays.contains_key(&(conversation, None)));
        h.actor.counts.displays = 7;
        h.send(Cmd::SocketClosed);
        assert!(h.actor.inbound.displays.is_empty());
        assert!(h.actor.inbound.events.is_empty());
        assert!(h.actor.stopped_emitted_with_counts_open);
        assert_eq!(h.actor.counts.displays, 0);
        assert!(!h.actor.counts_open);
    }

    #[test]
    fn mismatch_before_confirm_rejects_a_queued_start() {
        let (_fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
        let mut h = harness(&session);
        h.send(Cmd::SocketUp);
        assert!(h.send_typing(conversation, TypingStateV2::Started));
        let mark = h.next_mark();

        session.set_mismatch(true);

        assert_eq!(h.confirm(mark), Admission::Rejected);
    }

    #[test]
    fn server_ahead_status_before_confirm_rejects_a_queued_start() {
        let (_fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
        let mut h = harness(&session);
        h.send(Cmd::SocketUp);
        assert!(h.send_typing(conversation, TypingStateV2::Started));
        let mark = h.next_mark();
        let active_epoch = session.client.key_status().unwrap().active_epoch.unwrap();

        session.set_security_status(|status| {
            status.vault = Some(crate::session::VaultSummary {
                epoch: active_epoch + 1,
                fingerprint: "synthetic-fingerprint".into(),
            });
        });

        assert_eq!(h.confirm(mark), Admission::Rejected);
    }

    #[test]
    fn cancellation_before_confirm_rejects_queued_frames() {
        let (_fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
        let mut h = harness(&session);
        h.send(Cmd::SocketUp);
        assert!(h.send_typing(conversation, TypingStateV2::Started));
        let start = h.next_mark();
        assert!(h.send_typing(conversation, TypingStateV2::Stopped));
        let stop = h.next_mark();

        session.cancel.cancel();

        assert_eq!(h.confirm(start), Admission::Rejected);
        assert_eq!(h.confirm(stop), Admission::Rejected);
    }

    #[test]
    fn valid_start_and_queued_stop_are_admitted_in_order() {
        let (_fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
        let mut h = harness(&session);
        h.send(Cmd::SocketUp);
        assert!(h.send_typing(conversation, TypingStateV2::Started));
        let start = h.next_mark();
        assert_eq!(h.confirm(start), Admission::Transmit);
        assert!(h.send_typing(conversation, TypingStateV2::Stopped));
        let stop = h.next_mark();
        assert_eq!(h.confirm(stop), Admission::Transmit);
    }

    #[test]
    fn send_without_an_eligible_target_produces_no_frame() {
        let fixture = fixture_at("http://127.0.0.1:9");
        let session = Arc::new(open(&fixture, &fixture.binding, &[]));
        session
            .client
            .unlock(&fixture.profile, &fixture.header, PHRASE)
            .unwrap();
        let mut h = harness(&session);
        h.send(Cmd::SocketUp);

        assert!(!h.send_typing(ConversationId::new(), TypingStateV2::Started));
        assert!(h.sealed.try_recv().is_err());
    }

    #[test]
    fn disconnected_send_is_dropped_without_replay() {
        let (_fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
        let mut h = harness(&session);

        assert!(!h.send_typing(conversation, TypingStateV2::Started));
        assert!(h.sealed.try_recv().is_err());
        h.send(Cmd::SocketUp);
        assert!(h.send_typing(conversation, TypingStateV2::Started));
        assert!(h.sealed.try_recv().is_ok());
    }

    /// Gateway refreshes are applied by the actor, so tests wait for the applied status instead of
    /// reading it right after `roster_refresh`.
    async fn wait_for_status(session: &Session, ready: impl Fn(&NetStatus) -> bool) {
        timeout(Duration::from_secs(1), async {
            loop {
                let done = {
                    let status = session.status.lock().unwrap();
                    ready(&status)
                };
                if done {
                    return;
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("gateway refresh was not applied")
    }

    async fn wait_for_live_enabled(session: &Session, expected: bool) {
        timeout(Duration::from_secs(1), async {
            loop {
                let enabled = session.client.set_typing_sharing(true).is_ok();
                if enabled == expected {
                    return;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for live typing enabled={expected}"));
    }

    #[tokio::test]
    async fn stalled_transport_io_yields_to_cancel_and_drains() {
        let (stream, _peer_that_stops_reading) = tokio::io::duplex(1);
        let socket =
            WebSocketStream::from_raw_socket(stream, tungstenite::protocol::Role::Client, None)
                .await;
        let cancel = tokio_util::sync::CancellationToken::new();
        let task_cancel = cancel.clone();
        let task = tokio::spawn(async move {
            let mut socket = socket;
            bounded_send(
                &mut socket,
                &task_cancel,
                Message::Text("x".repeat(LIVE_MAX_FRAME).into()),
            )
            .await
        });

        sleep(Duration::from_millis(10)).await;
        cancel.cancel();
        let sent = timeout(Duration::from_millis(200), task)
            .await
            .expect("stalled transport did not drain after cancellation")
            .unwrap();
        assert!(!sent);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn store_contention_keeps_runtime_and_cancellation_live_without_publication() {
        let (_fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
        start(session.clone());
        let store_client = session.client.clone();
        let (held, reached) = std::sync::mpsc::channel();
        let (release, unblock) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            let store_lock = store_client.hold_store_lock_for_test().unwrap();
            held.send(()).unwrap();
            let _ = unblock.recv_timeout(Duration::from_secs(5));
            drop(store_lock);
        });
        reached.recv().unwrap();

        let sending_session = session.clone();
        let sending = tokio::spawn(async move {
            request_send_typing(&sending_session, conversation, TypingStateV2::Started).await
        });

        let heartbeat_started = Instant::now();
        timeout(Duration::from_millis(30), async {
            for _ in 0..3 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("Store contention blocked the current-thread runtime");
        assert!(heartbeat_started.elapsed() < Duration::from_millis(100));

        session.cancel.cancel();
        let sent = timeout(Duration::from_millis(200), sending)
            .await
            .expect("typing command ignored cancellation while the Store was held")
            .unwrap();
        assert!(!sent);
        let _ = release.send(());
        holder.join().unwrap();
        assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
    }

    async fn accept_live_peer(listener: &TcpListener) -> WebSocketStream<tokio::net::TcpStream> {
        let (stream, _) = listener.accept().await.unwrap();
        tokio_tungstenite::accept_async(stream).await.unwrap()
    }

    async fn send_server_hello(socket: &mut WebSocketStream<tokio::net::TcpStream>) {
        socket
            .send(Message::Text(
                serde_json::to_string(&LiveHelloV2::new()).unwrap().into(),
            ))
            .await
            .unwrap();
    }

    async fn started_with_test_suspend_clock() -> (
        Arc<Session>,
        ConversationId,
        Arc<TestSuspendClock>,
        WebSocketStream<tokio::net::TcpStream>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let (_fixture, session, conversation) = real_supervisor_session(&origin);
        let clock = Arc::new(TestSuspendClock::new());
        session.live_typing.install_suspend_clock(clock.clone());
        start(session.clone());
        let mut peer = accept_live_peer(&listener).await;
        send_server_hello(&mut peer).await;
        wait_for_live_enabled(&session, true).await;
        (session, conversation, clock, peer)
    }

    async fn send_frequent_traffic(
        peer: &mut WebSocketStream<tokio::net::TcpStream>,
        clock: &TestSuspendClock,
    ) {
        for second in 1..=10 {
            clock.set(Duration::from_secs(second));
            peer.send(Message::Ping(Vec::new().into())).await.unwrap();
            sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn frequent_socket_traffic_does_not_defer_or_trigger_suspend_retirement() {
        let (session, _, clock, mut peer) = started_with_test_suspend_clock().await;

        send_frequent_traffic(&mut peer, &clock).await;

        assert!(
            clock.sample_count() >= 3,
            "socket traffic deferred periodic suspend observations"
        );
        assert!(session.client.set_typing_sharing(true).is_ok());
        assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
    }

    #[tokio::test]
    async fn idle_after_frequent_traffic_does_not_false_retire_a_consistent_clock() {
        let (session, _, clock, mut peer) = started_with_test_suspend_clock().await;
        send_frequent_traffic(&mut peer, &clock).await;

        clock.set(Duration::from_secs(12));
        sleep(LIVE_SUSPEND_TICK + Duration::from_millis(5)).await;

        assert!(session.client.set_typing_sharing(true).is_ok());
        assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
    }

    #[tokio::test]
    async fn suspend_gap_retires_before_a_ready_outbound_frame_is_transmitted() {
        let (session, conversation, clock, mut peer) = started_with_test_suspend_clock().await;
        clock.set(Duration::from_secs(1));
        sleep(LIVE_SUSPEND_TICK + Duration::from_millis(2)).await;
        clock.set(LIVE_SUSPEND_TICK + LIVE_SUSPEND_SKEW + Duration::from_secs(2));

        assert!(request_send_typing(&session, conversation, TypingStateV2::Started).await);

        match timeout(Duration::from_millis(100), peer.next()).await {
            Err(_) => {}
            Ok(Some(Ok(Message::Text(_)))) => panic!("post-resume frame crossed the suspend fence"),
            Ok(_) => {}
        }
        timeout(Duration::from_millis(100), async {
            while session.client.set_typing_sharing(true).is_ok() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("suspend gap did not retire the live generation");
        assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
    }

    #[tokio::test]
    async fn supervisor_negotiation_failures_escalate_backoff_without_resetting() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let (_, session, _) = real_supervisor_session(&origin);
        start(session.clone());
        let mut peer = accept_live_peer(&listener).await;
        for base in [
            Duration::from_secs(1),
            Duration::from_secs(2),
            Duration::from_secs(4),
        ] {
            peer.send(Message::Text("{}".into())).await.unwrap();
            let rejected_at = Instant::now();
            let (stream, _) = timeout(base * 2 + Duration::from_secs(6), listener.accept())
                .await
                .expect("supervisor did not retry after rejected hello")
                .unwrap();
            let delay = rejected_at.elapsed();
            assert!(
                delay
                    >= base
                        .max(Duration::from_secs(5))
                        .saturating_sub(Duration::from_millis(100)),
                "retry {delay:?} was below the {base:?} backoff"
            );
            assert!(
                delay <= (base + base / 4).max(Duration::from_secs(5)) + Duration::from_millis(500),
                "retry {delay:?} exceeded the 25% jitter bound for {base:?}"
            );
            peer = tokio_tungstenite::accept_async(stream).await.unwrap();
        }

        send_server_hello(&mut peer).await;
        wait_for_live_enabled(&session, true).await;
        assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
    }

    #[tokio::test]
    async fn accepted_hello_then_immediate_close_retains_reconnect_backoff() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let (_, session, _) = real_supervisor_session(&origin);
        start(session.clone());
        let mut peer = accept_live_peer(&listener).await;
        send_server_hello(&mut peer).await;

        let closed_at = Instant::now();
        drop(peer);
        let (stream, _) = timeout(Duration::from_secs(7), listener.accept())
            .await
            .expect("supervisor did not reconnect after an unstable hello")
            .unwrap();
        assert!(
            closed_at.elapsed() >= Duration::from_secs(1).saturating_sub(Duration::from_millis(50)),
            "the first unstable reconnect did not use the initial backoff"
        );
        drop(stream);
        assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
    }

    #[tokio::test]
    async fn supervisor_socket_loss_reconnects_with_a_new_generation() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let (fixture, session, conversation_id) = real_supervisor_session(&origin);
        let gateway: DeviceId = fixture.binding.device_id.parse().unwrap();
        start(session.clone());

        let mut first_peer = accept_live_peer(&listener).await;
        send_server_hello(&mut first_peer).await;
        wait_for_live_enabled(&session, true).await;
        let first_generation = session
            .client
            .seal_typing_signal_v2(
                conversation_id,
                gateway,
                peppy_protocol::TypingOriginV2::VaultDevice,
                None,
                peppy_protocol::TypingStateV2::Started,
                session.live_typing.clock(),
            )
            .unwrap()
            .unwrap()
            .generation;
        drop(first_peer);
        wait_for_live_enabled(&session, false).await;

        let mut second_peer = timeout(Duration::from_secs(7), accept_live_peer(&listener))
            .await
            .expect("supervisor did not reconnect after socket loss");
        send_server_hello(&mut second_peer).await;
        wait_for_live_enabled(&session, true).await;
        let second_generation = session
            .client
            .seal_typing_signal_v2(
                conversation_id,
                gateway,
                peppy_protocol::TypingOriginV2::VaultDevice,
                None,
                peppy_protocol::TypingStateV2::Started,
                session.live_typing.clock(),
            )
            .unwrap()
            .unwrap()
            .generation;
        assert_ne!(first_generation, second_generation);

        assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
    }

    async fn queue_sealed_for_test(session: &Session, json: String) -> bool {
        ask(session, |reply| Cmd::QueueSealedForTest { json, reply })
            .await
            .unwrap_or(false)
    }

    #[tokio::test]
    async fn supervisor_session_drain_cancels_a_stalled_tcp_write() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let (fixture, session, conversation_id) = real_supervisor_session(&origin);
        start(session.clone());

        let mut stalled_peer = accept_live_peer(&listener).await;
        send_server_hello(&mut stalled_peer).await;
        wait_for_live_enabled(&session, true).await;

        let outbound = session
            .client
            .seal_typing_signal_v2(
                conversation_id,
                fixture.binding.device_id.parse().unwrap(),
                peppy_protocol::TypingOriginV2::VaultDevice,
                None,
                peppy_protocol::TypingStateV2::Started,
                session.live_typing.clock(),
            )
            .unwrap()
            .unwrap();
        let mut payload = serde_json::to_string(&outbound.signal).unwrap();
        payload.push_str(&" ".repeat(LIVE_MAX_FRAME - payload.len()));
        let accepted = timeout(Duration::from_secs(5), async {
            let mut accepted = 0usize;
            loop {
                if queue_sealed_for_test(&session, payload.clone()).await {
                    accepted += 1;
                    assert!(accepted < 1_024, "TCP peer never applied backpressure");
                    tokio::task::yield_now().await;
                    continue;
                }
                sleep(Duration::from_millis(100)).await;
                if queue_sealed_for_test(&session, payload.clone()).await {
                    accepted += 1;
                    continue;
                }
                if accepted >= 4 {
                    return accepted;
                }
            }
        })
        .await
        .expect("failed to fill the stalled peer receive window");
        assert!(accepted >= 4);
        assert!(session.client.set_typing_sharing(true).is_ok());

        assert!(crate::sync::drain(&session, Duration::from_millis(300)).await);
        assert_eq!(
            session.client.set_typing_sharing(true),
            Err(LiveError::Disabled)
        );
        drop(stalled_peer);
    }

    #[tokio::test]
    async fn supervisor_retires_and_reenables_after_roster_refresh() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let (fixture, session, conversation_id) = session_with_linked_eligible_gateway_at(&origin);
        let gateway_device_id: DeviceId = fixture.binding.device_id.parse().unwrap();
        let now_ms = wall_ms();
        session
            .client
            .publish_rcs_capability(
                &RcsLinkStatusEvent {
                    gateway_device_id,
                    state: RcsCapabilityState::Linked,
                    availability: true,
                    health: true,
                    phone_responsive: true,
                    observed_at_ms: now_ms,
                    capability_revision: 2,
                    feature_bits: 1,
                    linked_since_ms: Some(now_ms),
                },
                &[RcsEligibilityProjection {
                    conversation_id,
                    eligibility: RcsEligibility::Eligible,
                    feature_bits: 1,
                    mapping_revision: 2,
                    observed_at_ms: now_ms,
                    gateway_device_id,
                }],
                now_ms,
            )
            .unwrap();
        roster_refresh(&session, &fixture.binding.device_id, false);
        install_gateway(&session, &fixture.binding.device_id);
        let session = Arc::new(session);

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            socket
                .send(Message::Text(
                    serde_json::to_string(&LiveHelloV2::new()).unwrap().into(),
                ))
                .await
                .unwrap();
            while socket.next().await.is_some() {}
        });
        start(session.clone());

        wait_for_live_enabled(&session, true).await;
        roster_refresh(&session, &fixture.binding.device_id, true);
        wait_for_status(&session, |status| !status.rcs_roster_validated).await;
        wait_for_live_enabled(&session, false).await;
        roster_refresh(&session, &fixture.binding.device_id, false);
        wait_for_status(&session, |status| status.rcs_roster_validated).await;
        install_gateway(&session, &fixture.binding.device_id);
        session.notify();
        wait_for_live_enabled(&session, true).await;

        assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
        server.abort();
    }

    #[tokio::test]
    async fn cancellation_wakes_supervisor_wait_without_enabling() {
        let (_, session, _) = session_with_linked_eligible_gateway();
        session.cancel.cancel();
        assert!(
            !wait_or_cancel(
                &session,
                Duration::from_secs(1),
                tokio::time::Instant::now()
            )
            .await
        );
        assert_eq!(
            session.client.set_typing_sharing(true),
            Err(LiveError::Disabled)
        );
    }

    impl Harness {
        fn inbound(&mut self, json: &str) -> InboundOutcome {
            self.call(|reply| Cmd::InboundFrame {
                json: json.to_owned(),
                reply,
            })
        }
    }

    /// A second device on the same vault that drives valid challenge, ack, and typing traffic.
    /// Its clock stays on the receiver's timeline: the wall is the latest challenge the peer saw and
    /// the monotonic reading is constant, so the core never advances the peer's wall past the
    /// receiver's clock (a millisecond of monotonic rounding otherwise makes frames look future).
    struct PeerSender {
        client: Client,
        device: DeviceId,
        generation: LiveEnableGeneration,
        wall: std::cell::Cell<i64>,
        _directory: tempfile::TempDir,
    }

    fn peer_clock(peer: &PeerSender) -> LiveClock {
        LiveClock {
            wall_ms: peer.wall.get(),
            mono_ms: 0,
        }
    }

    fn peer_sender(
        fixture: &crate::tests::Fixture,
        gateway: DeviceId,
        conversations: &[ConversationId],
    ) -> PeerSender {
        use peppy_client_core::{ClientConfig, DatabaseKey, VaultId};
        let directory = tempfile::tempdir().unwrap();
        let device = DeviceId::new();
        let vault: uuid::Uuid = fixture.binding.vault_id.parse().unwrap();
        let client = Client::open(
            ClientConfig {
                database_path: directory.path().join("peer.db"),
                vault_id: VaultId(vault),
                device_id: device,
            },
            DatabaseKey::new(&[9; 32]).unwrap(),
        )
        .unwrap();
        client
            .unlock(&fixture.profile, &fixture.header, PHRASE)
            .unwrap();
        let now = wall_ms();
        let projections: Vec<_> = conversations
            .iter()
            .map(|conversation_id| RcsEligibilityProjection {
                conversation_id: *conversation_id,
                eligibility: RcsEligibility::Eligible,
                feature_bits: 1,
                mapping_revision: 1,
                observed_at_ms: now,
                gateway_device_id: device,
            })
            .collect();
        client
            .publish_rcs_capability(
                &RcsLinkStatusEvent {
                    gateway_device_id: device,
                    state: RcsCapabilityState::Linked,
                    availability: true,
                    health: true,
                    phone_responsive: true,
                    observed_at_ms: now,
                    capability_revision: 1,
                    feature_bits: 1,
                    linked_since_ms: Some(now),
                },
                &projections,
                now,
            )
            .unwrap();
        let peer = PeerSender {
            generation: LiveEnableGeneration(0),
            wall: std::cell::Cell::new(now),
            client,
            device,
            _directory: directory,
        };
        let generation = peer
            .client
            .enable_live_typing(
                LiveEnableContext {
                    trusted_roster: vec![device, gateway],
                    local_gateway_device_id: device,
                    local_executor: LiveExecutor::CurrentGateway,
                },
                peer_clock(&peer),
            )
            .unwrap();
        PeerSender { generation, ..peer }
    }

    /// Ingests the peer's capability journal into the receiver so it can judge the peer's typing.
    fn share_capabilities(peer: &PeerSender, receiver: &Client) {
        let pending = peer.client.pending_outbox().unwrap();
        for envelope in &pending {
            peer.client.ack_outbox(envelope.envelope_id).unwrap();
        }
        for (index, envelope) in pending.iter().enumerate() {
            let cursor = peppy_client_core::Cursor(index as u64 + 1);
            let result = receiver.ingest(envelope, cursor).unwrap();
            assert!(matches!(
                result,
                peppy_client_core::IngestResult::Journaled
                    | peppy_client_core::IngestResult::Duplicate
            ));
        }
        receiver.apply_pending(100).unwrap();
    }

    fn seal_started(peer: &PeerSender, conversation: ConversationId) -> String {
        let outbound = peer
            .client
            .seal_typing_signal_v2(
                conversation,
                peer.device,
                TypingOriginV2::GoogleContact,
                None,
                TypingStateV2::Started,
                peer_clock(peer),
            )
            .unwrap()
            .unwrap();
        serde_json::to_string(&outbound.signal).unwrap()
    }

    fn peer_answer(peer: &PeerSender, challenge: &str) -> String {
        // The receiver's effective wall clock can run ahead of real time by a millisecond. The peer
        // must not judge the challenge to be from the future, so its clock is at least the challenge's.
        let header: serde_json::Value = serde_json::from_str(challenge).unwrap();
        let challenge_sent: i64 = header["sent_at_ms"].as_str().unwrap().parse().unwrap();
        peer.wall.set(peer.wall.get().max(challenge_sent));
        process_inbound_frame(
            &peer.client,
            &mut InboundTyping::default(),
            challenge,
            Some(peer.generation),
            peer_clock(peer),
        )
        .unwrap()
        .expect("peer answers the challenge")
    }

    #[tokio::test(flavor = "current_thread")]
    async fn refused_first_follow_up_stops_remaining_frames() {
        let (_fixture, session, _) = real_supervisor_session("http://127.0.0.1:9");
        let (commands, mut received) = mpsc::unbounded_channel();
        session.live_typing.install(commands);
        let (left, right) = tokio::io::duplex(4096);
        let mut socket =
            WebSocketStream::from_raw_socket(left, tungstenite::protocol::Role::Client, None).await;
        let mut peer =
            WebSocketStream::from_raw_socket(right, tungstenite::protocol::Role::Server, None)
                .await;
        let outcome = InboundOutcome {
            wire: Some("reply".into()),
            follow_ups: vec!["first".into(), "second".into()],
            mark: Some(SealMark {
                seq: 1,
                sharing_epoch: 0,
                state: TypingStateV2::Stopped,
            }),
            suspended: false,
        };
        let attempts = Arc::new(Mutex::new(Vec::new()));
        let observed = attempts.clone();
        let actor = tokio::spawn(async move {
            while let Some(Cmd::ConfirmTransmit { mark, reply }) = received.recv().await {
                observed.lock().unwrap().push(mark.state);
                let _ = reply.send(Admission::Rejected);
            }
        });
        let end = send_inbound_outcome(&session, &mut socket, outcome).await;
        assert!(end.is_none());
        assert_eq!(*attempts.lock().unwrap(), [TypingStateV2::Started]);
        actor.abort();
        let message = futures_util::poll!(peer.next());
        assert!(
            matches!(message, std::task::Poll::Ready(Some(Ok(Message::Text(text)))) if text == "reply")
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn sharing_off_still_sends_control_reply_without_vault_follow_up() {
        let (fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
        let local = fixture.binding.device_id.parse().unwrap();
        let peer = peer_sender(&fixture, local, &[conversation]);
        share_capabilities(&peer, &session.client);
        install_gateway(&session, &peer.device.to_string());
        session.set_status(|status| status.rcs_live_roster.push(peer.device.to_string()));
        let mut h = harness(&session);
        h.send(Cmd::SocketUp);
        assert!(h.send_typing(conversation, TypingStateV2::Started));
        let start = h.sealed.try_recv().unwrap().json;
        let sent_at: i64 = serde_json::from_str::<serde_json::Value>(&start).unwrap()["sent_at_ms"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        peer.wall.set(peer.wall.get().max(sent_at));
        let challenge = peer
            .client
            .open_typing_signal_v2_json(&start, peer_clock(&peer))
            .unwrap()
            .reply
            .unwrap();
        assert!(h.sharing(false).is_ok());
        let outcome = h.inbound(&serde_json::to_string(&challenge).unwrap());
        assert!(outcome.wire.is_some());
        assert!(outcome.follow_ups.is_empty());
        let (left, right) = tokio::io::duplex(4096);
        let mut socket =
            WebSocketStream::from_raw_socket(left, tungstenite::protocol::Role::Client, None).await;
        let mut remote =
            WebSocketStream::from_raw_socket(right, tungstenite::protocol::Role::Server, None)
                .await;
        assert!(send_inbound_outcome(&session, &mut socket, outcome)
            .await
            .is_none());
        assert!(matches!(
            futures_util::poll!(remote.next()),
            std::task::Poll::Ready(Some(Ok(Message::Text(_))))
        ));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn socket_sends_ack_then_active_start_after_challenge() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let (fixture, session, conversation) = real_supervisor_session(&origin);
        let local: DeviceId = fixture.binding.device_id.parse().unwrap();
        let peer = peer_sender(&fixture, local, &[conversation]);
        share_capabilities(&peer, &session.client);
        install_gateway(&session, &peer.device.to_string());
        session.set_status(|status| status.rcs_live_roster.push(peer.device.to_string()));
        start(session.clone());
        let mut socket = accept_live_peer(&listener).await;
        send_server_hello(&mut socket).await;
        wait_for_live_enabled(&session, true).await;

        assert!(request_send_typing(&session, conversation, TypingStateV2::Started).await);
        let Some(Ok(Message::Text(start))) = timeout(Duration::from_secs(5), socket.next())
            .await
            .unwrap()
        else {
            panic!("missing start");
        };
        let sent_at: i64 = serde_json::from_str::<serde_json::Value>(&start).unwrap()["sent_at_ms"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        peer.wall.set(peer.wall.get().max(sent_at));
        let challenge = peer
            .client
            .open_typing_signal_v2_json(&start, peer_clock(&peer))
            .unwrap()
            .reply
            .expect("peer challenges the start");
        socket
            .send(Message::Text(
                serde_json::to_string(&challenge).unwrap().into(),
            ))
            .await
            .unwrap();
        let Some(Ok(Message::Text(ack))) = timeout(Duration::from_secs(5), socket.next())
            .await
            .unwrap()
        else {
            panic!("missing ack");
        };
        let Some(Ok(Message::Text(replay))) = timeout(Duration::from_secs(2), socket.next())
            .await
            .expect("missing replay")
        else {
            panic!("missing replay");
        };
        let ack_sent: i64 = serde_json::from_str::<serde_json::Value>(&ack).unwrap()["sent_at_ms"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        peer.wall.set(peer.wall.get().max(ack_sent));
        peer.client
            .open_typing_signal_v2_json(&ack, peer_clock(&peer))
            .unwrap();
        let replay_sent: i64 = serde_json::from_str::<serde_json::Value>(&replay).unwrap()
            ["sent_at_ms"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        peer.wall.set(peer.wall.get().max(replay_sent));
        let result = peer
            .client
            .open_typing_signal_v2_json(&replay, peer_clock(&peer))
            .unwrap();
        assert!(matches!(
            result.action,
            Some(LiveAction::GatewayTypingIntent { .. })
        ));
        assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
    }

    /// Drives challenge then ack through the actor, leaving the peer validated on the receiver.
    fn complete_handshake(h: &mut Harness, peer: &PeerSender, conversation: ConversationId) {
        let challenge = h
            .inbound(&seal_started(peer, conversation))
            .wire
            .expect("challenge for an unknown session");
        let ack = peer_answer(peer, &challenge);
        assert!(h.inbound(&ack).wire.is_none());
    }

    #[test]
    fn reply_counter_reports_produced_even_before_transport_sends() {
        let (fixture, session, _) = real_supervisor_session("http://127.0.0.1:9");
        let conversation = ConversationId::new();
        let local = fixture.binding.device_id.parse().unwrap();
        let peer = peer_sender(&fixture, local, &[conversation]);
        share_capabilities(&peer, &session.client);
        let mut h = harness(&session);
        h.send(Cmd::GatewayRefresh(status_refresh(
            &session,
            &[&fixture.binding.device_id, &peer.device.to_string()],
            true,
        )));
        h.send(Cmd::SocketUp);
        assert!(h.inbound(&seal_started(&peer, conversation)).wire.is_some());
        assert!(h.actor.counts.summary().contains("replies_produced=1"));
    }

    /// A produced reply that reaches the final boundary cancelled is withheld with its follow-ups
    /// and classified as `reply_refused`. Cancellation cannot be injected between the two reads in
    /// `publish_inbound` without a production seam, so this covers the cancelled-at-boundary branch.
    #[test]
    fn cancelled_final_boundary_withholds_the_reply_and_records_reply_refused() {
        let (fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
        let local = fixture.binding.device_id.parse().unwrap();
        let peer = peer_sender(&fixture, local, &[conversation]);
        share_capabilities(&peer, &session.client);
        let mut h = harness(&session);
        h.send(Cmd::GatewayRefresh(status_refresh(
            &session,
            &[&fixture.binding.device_id, &peer.device.to_string()],
            true,
        )));
        h.send(Cmd::SocketUp);
        let clock = session.live_typing.clock();
        let outcome = session
            .client
            .open_typing_signal_v2_json(&seal_started(&peer, conversation), clock)
            .unwrap();
        assert!(outcome.reply.is_some(), "the start is challenged");
        session.cancel.cancel();
        let capture = diagnostics::start_capture();
        let inbound = h.actor.publish_inbound(outcome, clock);
        let records = diagnostics::finish_capture(capture);
        assert!(inbound.wire.is_none());
        assert!(inbound.follow_ups.is_empty());
        assert!(inbound.mark.is_none());
        assert!(recorded(
            &records,
            EVENT_TYPING_INBOUND,
            &[(FIELD_OUTCOME, typing_inbound_outcome::REPLY_REFUSED)],
        ));
        assert!(!recorded(
            &records,
            EVENT_TYPING_INBOUND,
            &[(FIELD_OUTCOME, typing_inbound_outcome::REPLY_SENT)],
        ));
    }

    /// A receiver with a linked gateway and a peer device that can start and answer typing.
    fn peer_ready_session(
        origin: &str,
    ) -> (
        crate::tests::Fixture,
        Arc<Session>,
        ConversationId,
        PeerSender,
    ) {
        let (fixture, session, conversation) = real_supervisor_session(origin);
        let local: DeviceId = fixture.binding.device_id.parse().unwrap();
        let peer = peer_sender(&fixture, local, &[conversation]);
        share_capabilities(&peer, &session.client);
        install_gateway(&session, &peer.device.to_string());
        session.set_status(|status| status.rcs_live_roster.push(peer.device.to_string()));
        (fixture, session, conversation, peer)
    }

    /// The peer's challenge to a start the receiver sealed.
    fn peer_challenge(peer: &PeerSender, start: &str) -> String {
        let sent_at: i64 = serde_json::from_str::<serde_json::Value>(start).unwrap()["sent_at_ms"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        peer.wall.set(peer.wall.get().max(sent_at));
        let challenge = peer
            .client
            .open_typing_signal_v2_json(start, peer_clock(peer))
            .unwrap()
            .reply
            .expect("peer challenges the start");
        serde_json::to_string(&challenge).unwrap()
    }

    /// The peer's answer to a challenge: its acknowledgement and the replayed starts that follow it.
    fn peer_answer_with_replays(peer: &PeerSender, challenge: &str) -> (String, Vec<String>) {
        let header: serde_json::Value = serde_json::from_str(challenge).unwrap();
        let challenge_sent: i64 = header["sent_at_ms"].as_str().unwrap().parse().unwrap();
        peer.wall.set(peer.wall.get().max(challenge_sent));
        let outcome = peer
            .client
            .open_typing_signal_v2_json(challenge, peer_clock(peer))
            .unwrap();
        let ack =
            serde_json::to_string(&outcome.reply.expect("peer answers the challenge")).unwrap();
        let replays = outcome
            .follow_ups
            .iter()
            .map(|frame| serde_json::to_string(frame).unwrap())
            .collect();
        (ack, replays)
    }

    /// Whether `records` holds `event` with exactly these fields, in this order.
    fn recorded(records: &diagnostics::Captured, event: u32, fields: &[(u32, i64)]) -> bool {
        records
            .iter()
            .any(|(seen, seen_fields)| *seen == event && seen_fields == fields)
    }

    /// Sums the event 29 deltas per cause code.
    fn core_deltas(records: &diagnostics::Captured) -> HashMap<i64, u64> {
        let mut deltas = HashMap::new();
        for (_, fields) in records
            .iter()
            .filter(|(event, _)| *event == EVENT_LIVE_TYPING)
        {
            let field = |code: u32| {
                fields
                    .iter()
                    .find(|(seen, _)| *seen == code)
                    .map(|(_, value)| *value)
                    .expect("event 29 carries the field")
            };
            let delta = u64::try_from(field(FIELD_COUNT)).expect("deltas are positive");
            *deltas.entry(field(FIELD_REASON)).or_insert(0) += delta;
        }
        deltas
    }

    /// Cumulative core cause counters by code, zero counts included.
    fn core_counters(session: &Session) -> HashMap<i64, u64> {
        session
            .client
            .live_typing_counters()
            .unwrap()
            .into_iter()
            .map(|(cause, count)| (i64::from(cause as u16), count))
            .collect()
    }

    #[test]
    fn diagnostics_off_makes_no_core_counter_read() {
        let (_fixture, session, conversation, peer) = peer_ready_session("http://127.0.0.1:9");
        let mut h = harness(&session);
        h.send(Cmd::SocketUp);
        assert!(h.send_typing(conversation, TypingStateV2::Started));
        let _ = h.sealed.try_recv();
        assert!(h.inbound(&seal_started(&peer, conversation)).wire.is_some());
        assert!(!diagnostics::enabled());
        assert_eq!(h.actor.counter_reads, 0);
    }

    #[test]
    fn first_read_after_diagnostics_turns_on_sets_the_baseline() {
        let (_fixture, session, conversation, _peer) = peer_ready_session("http://127.0.0.1:9");
        let mut h = harness(&session);
        h.send(Cmd::SocketUp);
        assert!(h.send_typing(conversation, TypingStateV2::Started));
        let _ = h.sealed.try_recv();
        let capture = diagnostics::start_capture();
        // The first read (the stop) sets the baseline at seal_stopped = 1 and records nothing. The
        // second stop has no active start to end, so the core refuses it: seal_budget moves by one.
        assert!(h.send_typing(conversation, TypingStateV2::Stopped));
        let _ = h.sealed.try_recv();
        assert!(!h.send_typing(conversation, TypingStateV2::Stopped));
        let records = diagnostics::finish_capture(capture);
        assert_eq!(h.actor.counter_reads, 2);
        assert_eq!(core_deltas(&records), HashMap::from([(6, 1)]));
        assert!(recorded(
            &records,
            EVENT_LIVE_TYPING,
            &[(FIELD_REASON, 6), (FIELD_COUNT, 1)],
        ));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn cold_start_exchange_records_socket_send_and_inbound_events_with_core_deltas() {
        let (_fixture, session, conversation, peer) = peer_ready_session("http://127.0.0.1:9");
        let (commands, mut received) = mpsc::unbounded_channel();
        session.live_typing.install(commands);
        let responder = tokio::spawn(async move {
            while let Some(Cmd::ConfirmTransmit { reply, .. }) = received.recv().await {
                let _ = reply.send(Admission::Transmit);
            }
        });
        let (left, right) = tokio::io::duplex(4096);
        let mut socket =
            WebSocketStream::from_raw_socket(left, tungstenite::protocol::Role::Client, None).await;
        let mut remote =
            WebSocketStream::from_raw_socket(right, tungstenite::protocol::Role::Server, None)
                .await;
        let mut h = harness(&session);

        let capture = diagnostics::start_capture();
        h.send(Cmd::SocketUp);
        let before = core_counters(&session);
        // The receiver starts typing, the peer challenges it, and the receiver answers.
        assert!(h.send_typing(conversation, TypingStateV2::Started));
        let start = h.sealed.try_recv().expect("the start is sealed").json;
        let challenge = peer_challenge(&peer, &start);
        let outcome = h.inbound(&challenge);
        assert!(outcome.wire.is_some(), "receiver answers the challenge");
        let follow_ups = outcome.follow_ups.len() as i64;
        assert!(send_inbound_outcome(&session, &mut socket, outcome)
            .await
            .is_none());
        assert!(matches!(
            futures_util::poll!(remote.next()),
            std::task::Poll::Ready(Some(Ok(Message::Text(_))))
        ));
        // The peer's own start is challenged, answered, and its replayed start then displays.
        let challenge = h
            .inbound(&seal_started(&peer, conversation))
            .wire
            .expect("receiver challenges the peer's start");
        let (ack, replays) = peer_answer_with_replays(&peer, &challenge);
        assert!(h.inbound(&ack).wire.is_none());
        assert_eq!(replays.len(), 1, "the answer replays one active start");
        for replay in &replays {
            assert!(h.inbound(replay).wire.is_none());
        }
        let records = diagnostics::finish_capture(capture);
        responder.abort();

        let after = core_counters(&session);
        let expected: HashMap<i64, u64> = after
            .iter()
            .filter_map(|(code, end)| {
                let start = before[code];
                (*end > start).then_some((*code, end - start))
            })
            .collect();
        assert_eq!(core_deltas(&records), expected);
        for code in [21, 26, 28, 30, 32] {
            assert!(expected.contains_key(&code), "cause {code} moved");
        }
        assert!(recorded(
            &records,
            EVENT_LIVE_SOCKET,
            &[(FIELD_REASON, live_socket_reason::TYPING_ENABLED)],
        ));
        assert!(recorded(
            &records,
            EVENT_TYPING_SEND,
            &[(FIELD_OUTCOME, typing_send_outcome::SEALED)],
        ));
        assert!(recorded(
            &records,
            EVENT_TYPING_INBOUND,
            &[(FIELD_OUTCOME, typing_inbound_outcome::REPLY_SENT)],
        ));
        assert!(recorded(
            &records,
            EVENT_TYPING_INBOUND,
            &[
                (FIELD_OUTCOME, typing_inbound_outcome::FOLLOW_UPS_SENT),
                (FIELD_COUNT, follow_ups),
            ],
        ));
        assert!(recorded(
            &records,
            EVENT_TYPING_INBOUND,
            &[(FIELD_OUTCOME, typing_inbound_outcome::DISPLAY_STARTED)],
        ));
    }

    fn session_id_of(frame: &str) -> String {
        let value: serde_json::Value = serde_json::from_str(frame).unwrap();
        value["session_id"].as_str().unwrap().to_owned()
    }

    #[test]
    fn inbound_publication_follows_the_incarnation_that_admitted_it() {
        let (fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
        // Frozen suspend clock: the harness must not depend on real elapsed time under test load.
        session
            .live_typing
            .install_suspend_clock(Arc::new(TestSuspendClock::new()));
        let gateway = fixture.binding.device_id.parse().unwrap();
        let (conv_a, conv_b, conv_c) = (
            ConversationId::new(),
            ConversationId::new(),
            ConversationId::new(),
        );
        let peer = peer_sender(&fixture, gateway, &[conv_a, conv_b, conv_c]);
        share_capabilities(&peer, &session.client);
        let peer_id = peer.device.to_string();
        let mut h = harness(&session);
        h.send(Cmd::GatewayRefresh(status_refresh(
            &session,
            &[&fixture.binding.device_id, &peer_id],
            true,
        )));
        h.send(Cmd::SocketUp);
        let first = h.actor.state.generation().unwrap();
        complete_handshake(&mut h, &peer, conv_a);

        let frame_b = seal_started(&peer, conv_b);
        assert!(h.inbound(&frame_b).wire.is_none());
        assert_eq!(h.actor.inbound.displays[&(conv_b, None)].generation, first);
        assert!(!h.actor.inbound.displays.contains_key(&(conversation, None)));

        let extra = DeviceId::new().to_string();
        h.send(Cmd::GatewayRefresh(status_refresh(
            &session,
            &[&fixture.binding.device_id, &peer_id, &extra],
            true,
        )));
        let second = h.actor.state.generation().unwrap();
        assert_ne!(first, second);
        assert!(h.actor.inbound.displays.is_empty());

        let challenge = h
            .inbound(&frame_b)
            .wire
            .expect("the replayed frame is a new demand under the new incarnation");
        assert!(h.actor.inbound.displays.is_empty());
        let ack = peer_answer(&peer, &challenge);
        assert!(h.inbound(&ack).wire.is_none());
        assert!(h.inbound(&seal_started(&peer, conv_c)).wire.is_none());
        assert_eq!(h.actor.inbound.displays[&(conv_c, None)].generation, second);
    }

    #[test]
    fn revoke_then_restore_refreshes_pending_together_are_applied_in_order() {
        let (fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
        session
            .live_typing
            .install_suspend_clock(Arc::new(TestSuspendClock::new()));
        let gateway = fixture.binding.device_id.clone();
        let (conv_a, conv_b) = (ConversationId::new(), ConversationId::new());
        let peer = peer_sender(&fixture, gateway.parse().unwrap(), &[conv_a, conv_b]);
        share_capabilities(&peer, &session.client);
        let peer_id = peer.device.to_string();
        let mut h = harness(&session);
        h.send(Cmd::GatewayRefresh(status_refresh(
            &session,
            &[&gateway, &peer_id],
            true,
        )));
        h.send(Cmd::SocketUp);
        let first = h.actor.state.generation().unwrap();
        complete_handshake(&mut h, &peer, conv_a);
        assert!(h.inbound(&seal_started(&peer, conv_b)).wire.is_none());
        assert!(h.actor.inbound.displays.contains_key(&(conv_b, None)));
        assert!(!h.actor.inbound.peers.is_empty());

        assert!(h.send_typing(conversation, TypingStateV2::Started));
        let mark = h.next_mark();

        // The harness applies each message in arrival order, so this checks the payload ordering only.
        // Coalescing of two refreshes queued while the actor is busy is covered by
        // `coalesced_refreshes_revoke_then_restore_retire_the_pending_incarnation`.
        h.send(Cmd::GatewayRefresh(status_refresh(&session, &[], false)));
        h.send(Cmd::GatewayRefresh(status_refresh(
            &session,
            &[&gateway, &peer_id],
            true,
        )));

        assert_eq!(h.confirm(mark), Admission::Rejected);
        assert!(h.actor.inbound.displays.is_empty());
        assert!(h.actor.inbound.peers.is_empty());
        assert_ne!(Some(first), h.actor.state.generation());
        assert!(h.actor.state.generation().is_some());
    }

    /// Status copies happen under a brief lock. A Store-waiting actor must leave the status path and
    /// Tokio cancellation live; the Store is released by an independent OS thread with a bound.
    #[tokio::test(flavor = "current_thread")]
    async fn actor_waiting_on_store_holds_no_status_lock_for_refresh_or_cancellation() {
        let (fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
        let (probe_tx, probe_rx) = std::sync::mpsc::channel();
        session.live_typing.install_status_probe(probe_tx);
        start(session.clone());
        let store_client = session.client.clone();
        let (held, reached) = std::sync::mpsc::channel();
        let (release, unblock) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            let store_lock = store_client.hold_store_lock_for_test().unwrap();
            held.send(()).unwrap();
            let _ = unblock.recv_timeout(Duration::from_secs(5));
            drop(store_lock);
        });
        reached.recv().unwrap();

        let sending_session = session.clone();
        let sending = tokio::spawn(async move {
            request_send_typing(&sending_session, conversation, TypingStateV2::Started).await
        });
        timeout(Duration::from_secs(2), async {
            loop {
                if probe_rx.try_recv().is_ok() {
                    return;
                }
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the actor never reached the Store after reading status");

        let started = Instant::now();
        roster_refresh(&session, &fixture.binding.device_id, false);
        session.set_status(|status| status.rcs_live_roster.clear());
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "status path blocked behind a Store-waiting actor"
        );
        session.cancel.cancel();
        let sent = timeout(Duration::from_secs(2), sending)
            .await
            .expect("cancellation was blocked behind the Store")
            .unwrap();
        assert!(!sent);
        let _ = release.send(());
        holder.join().unwrap();
        assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
    }

    #[tokio::test]
    async fn internal_clock_retirement_reconnects_for_a_fresh_incarnation() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let (fixture, session, first_conversation) = real_supervisor_session(&origin);
        let second_conversation = ConversationId::new();
        let gateway: DeviceId = fixture.binding.device_id.parse().unwrap();
        let now = wall_ms();
        // A capability publish replaces the gateway's eligibility set, so both conversations go in one.
        session
            .client
            .publish_rcs_capability(
                &RcsLinkStatusEvent {
                    gateway_device_id: gateway,
                    state: RcsCapabilityState::Linked,
                    availability: true,
                    health: true,
                    phone_responsive: true,
                    observed_at_ms: now,
                    capability_revision: 3,
                    feature_bits: 1,
                    linked_since_ms: Some(now),
                },
                &[first_conversation, second_conversation].map(|conversation_id| {
                    RcsEligibilityProjection {
                        conversation_id,
                        eligibility: RcsEligibility::Eligible,
                        feature_bits: 1,
                        mapping_revision: 3,
                        observed_at_ms: now,
                        gateway_device_id: gateway,
                    }
                }),
                now,
            )
            .unwrap();
        start(session.clone());

        let mut first_peer = accept_live_peer(&listener).await;
        send_server_hello(&mut first_peer).await;
        wait_for_live_enabled(&session, true).await;
        assert!(request_send_typing(&session, first_conversation, TypingStateV2::Started).await);
        let Ok(Some(Ok(Message::Text(frame)))) =
            timeout(Duration::from_secs(5), first_peer.next()).await
        else {
            panic!("the first incarnation did not transmit");
        };
        let first_session = session_id_of(&frame);

        // Force the supported core Clock outcome: a monotonic reading behind the core's last one.
        session.live_typing.override_mono(Some(0));
        assert!(!request_send_typing(&session, second_conversation, TypingStateV2::Started).await);
        session.live_typing.override_mono(None);

        let mut second_peer = timeout(Duration::from_secs(7), accept_live_peer(&listener))
            .await
            .expect("the supervisor did not reconnect after an internal retirement");
        send_server_hello(&mut second_peer).await;
        wait_for_live_enabled(&session, true).await;
        assert!(request_send_typing(&session, second_conversation, TypingStateV2::Started).await);
        let Ok(Some(Ok(Message::Text(frame)))) =
            timeout(Duration::from_secs(5), second_peer.next()).await
        else {
            panic!("the fresh incarnation did not transmit");
        };
        assert_ne!(first_session, session_id_of(&frame));
        assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
    }

    /// Publishes eligibility for every given conversation at once; a publish replaces the set.
    fn publish_gateway_conversations(
        fixture: &crate::tests::Fixture,
        session: &Session,
        conversations: &[ConversationId],
    ) {
        let gateway: DeviceId = fixture.binding.device_id.parse().unwrap();
        let now = wall_ms();
        let projections: Vec<_> = conversations
            .iter()
            .map(|conversation_id| RcsEligibilityProjection {
                conversation_id: *conversation_id,
                eligibility: RcsEligibility::Eligible,
                feature_bits: 1,
                mapping_revision: 100,
                observed_at_ms: now,
                gateway_device_id: gateway,
            })
            .collect();
        session
            .client
            .publish_rcs_capability(
                &RcsLinkStatusEvent {
                    gateway_device_id: gateway,
                    state: RcsCapabilityState::Linked,
                    availability: true,
                    health: true,
                    phone_responsive: true,
                    observed_at_ms: now,
                    capability_revision: 100,
                    feature_bits: 1,
                    linked_since_ms: Some(now),
                },
                &projections,
                now,
            )
            .unwrap();
    }

    async fn wait_until(what: &str, ready: impl Fn() -> bool) {
        timeout(Duration::from_secs(5), async {
            while !ready() {
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
    }

    async fn display_count(session: &Session) -> usize {
        ask(session, |reply| Cmd::DisplayCount { reply })
            .await
            .unwrap_or(0)
    }

    async fn wait_for_expire_requests(session: &Session, expected: usize) {
        timeout(Duration::from_secs(5), async {
            loop {
                let progress = session.live_typing.expire_progress.notified();
                if session.live_typing.expire_requests.load(Ordering::Acquire) >= expected {
                    return;
                }
                progress.await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {expected} queued Expire requests"));
    }

    async fn advance_supervisor_turns(session: &Session, additional_turns: usize) {
        let target =
            session.live_typing.supervisor_turns.load(Ordering::Acquire) + additional_turns;
        while session.live_typing.supervisor_turns.load(Ordering::Acquire) < target {
            let progress = session.live_typing.supervisor_progress.notified();
            session.live_context_wake.notify_one();
            if session.live_typing.supervisor_turns.load(Ordering::Acquire) < target {
                timeout(Duration::from_secs(5), progress)
                    .await
                    .expect("timed out waiting for a supervisor turn");
            }
        }
    }

    fn hold_store(session: &Session) -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>) {
        let store_client = session.client.clone();
        let (held, reached) = std::sync::mpsc::channel();
        let (release, unblock) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            let store_lock = store_client.hold_store_lock_for_test().unwrap();
            held.send(()).unwrap();
            let _ = unblock.recv_timeout(Duration::from_secs(10));
            drop(store_lock);
        });
        reached.recv().unwrap();
        (release, holder)
    }

    /// DAR2-01: all user slots occupied while the Store is held. Control asks keep the supervisor
    /// alive; after release the same session transmits, and cancellation was live throughout.
    #[tokio::test(flavor = "current_thread")]
    async fn user_request_saturation_does_not_stop_the_supervisor() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let (fixture, session, conversation) = real_supervisor_session(&origin);
        let second = ConversationId::new();
        publish_gateway_conversations(&fixture, &session, &[conversation, second]);
        start(session.clone());
        let mut peer = accept_live_peer(&listener).await;
        send_server_hello(&mut peer).await;
        wait_for_live_enabled(&session, true).await;

        let (release, holder) = hold_store(&session);
        let mut senders = Vec::new();
        for _ in 0..REQUEST_LIMIT {
            let sending = session.clone();
            senders.push(tokio::spawn(async move {
                request_send_typing(&sending, conversation, TypingStateV2::Started).await
            }));
        }
        wait_until("the user budget to saturate", || {
            session.live_typing.in_flight.load(Ordering::Acquire) == REQUEST_LIMIT
        })
        .await;
        // Overload is a refusal, not a cancellation: the call returns at once with `false`.
        assert!(!request_send_typing(&session, second, TypingStateV2::Started).await);
        assert!(!session.cancel.is_cancelled());

        // Inbound traffic and supervisor ticks arrive while saturated.
        peer.send(Message::Text("{}".into())).await.unwrap();
        sleep(Duration::from_millis(60)).await;

        release.send(()).unwrap();
        holder.join().unwrap();
        for sending in senders {
            timeout(Duration::from_secs(5), sending)
                .await
                .expect("a saturated request never completed")
                .unwrap();
        }
        assert!(request_send_typing(&session, second, TypingStateV2::Started).await);
        let transmitted = timeout(Duration::from_secs(5), async {
            loop {
                if let Some(Ok(Message::Text(_))) = peer.next().await {
                    return;
                }
            }
        })
        .await;
        assert!(
            transmitted.is_ok(),
            "the supervisor stopped transmitting after saturation"
        );
        assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
    }

    /// Cancellation stays live while every user slot is occupied and the Store is held.
    #[tokio::test(flavor = "current_thread")]
    async fn cancellation_completes_saturated_requests_while_the_store_is_held() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let (_fixture, session, conversation) = real_supervisor_session(&origin);
        start(session.clone());
        let mut peer = accept_live_peer(&listener).await;
        send_server_hello(&mut peer).await;
        wait_for_live_enabled(&session, true).await;

        let (release, holder) = hold_store(&session);
        let mut senders = Vec::new();
        for _ in 0..REQUEST_LIMIT {
            let sending = session.clone();
            senders.push(tokio::spawn(async move {
                request_send_typing(&sending, conversation, TypingStateV2::Started).await
            }));
        }
        wait_until("the user budget to saturate", || {
            session.live_typing.in_flight.load(Ordering::Acquire) == REQUEST_LIMIT
        })
        .await;

        session.cancel.cancel();
        for sending in senders {
            timeout(Duration::from_secs(2), sending)
                .await
                .expect("cancellation was blocked behind the saturated Store")
                .unwrap();
        }
        release.send(()).unwrap();
        holder.join().unwrap();
        assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
    }

    /// DAR2-02: the actor is blocked on the Store with an expired display deadline. Many supervisor
    /// turns queue exactly one Expire; after release the flag clears and cancellation still drains.
    #[tokio::test(flavor = "current_thread")]
    async fn expiry_requests_coalesce_while_the_actor_is_blocked() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let (fixture, session, conversation) = real_supervisor_session(&origin);
        // Pin before admission so slow setup cannot put the display deadline beyond 60_000.
        session.live_typing.override_mono(Some(0));
        session.live_typing.set_suspend_ticks_enabled(false);
        let (conv_a, conv_b) = (ConversationId::new(), ConversationId::new());
        let gateway: DeviceId = fixture.binding.device_id.parse().unwrap();
        let peer = peer_sender(&fixture, gateway, &[conv_a, conv_b]);
        share_capabilities(&peer, &session.client);
        session.set_status(|status| status.rcs_live_roster.push(peer.device.to_string()));
        start(session.clone());
        let mut server = accept_live_peer(&listener).await;
        send_server_hello(&mut server).await;
        wait_for_live_enabled(&session, true).await;

        // Challenge, ack, and a display, all over the real socket.
        server
            .send(Message::Text(seal_started(&peer, conv_a).into()))
            .await
            .unwrap();
        let Ok(Some(Ok(Message::Text(challenge)))) =
            timeout(Duration::from_secs(5), server.next()).await
        else {
            panic!("the receiver did not challenge the peer");
        };
        server
            .send(Message::Text(peer_answer(&peer, &challenge).into()))
            .await
            .unwrap();
        server
            .send(Message::Text(seal_started(&peer, conv_b).into()))
            .await
            .unwrap();
        timeout(Duration::from_secs(5), async {
            while display_count(&session).await == 0 {
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the display was not published");

        let (probe_tx, probe_rx) = std::sync::mpsc::channel();
        session.live_typing.install_status_probe(probe_tx);
        let (release, holder) = hold_store(&session);
        // Enqueue the blocking request and make the deadline due without yielding, so the supervisor
        // cannot park on a tick between the two: the expiry is due while the actor is busy.
        let (reply, blocked) = oneshot::channel();
        session
            .live_typing
            .sender()
            .unwrap()
            .send(Cmd::SendTyping {
                conversation_id: conversation,
                state: TypingStateV2::Started,
                reply,
            })
            .unwrap();
        session.live_typing.override_mono(Some(60_000));
        timeout(Duration::from_secs(5), async {
            loop {
                if probe_rx.try_recv().is_ok() {
                    return;
                }
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the actor never reached the Store");

        // Wake the supervisor so it recomputes the now-overdue deadline, then observe the enqueue
        // before driving more turns. This establishes both sides of the exactly-one assertion.
        session.live_context_wake.notify_one();
        wait_for_expire_requests(&session, 1).await;
        advance_supervisor_turns(&session, 8).await;
        assert_eq!(
            session.live_typing.expire_requests.load(Ordering::Acquire),
            1,
            "supervisor turns must queue exactly one Expire"
        );
        assert_eq!(
            session
                .live_typing
                .expiry_offers_while_pending
                .load(Ordering::Acquire),
            0,
            "a pending expiry must not be offered again"
        );

        release.send(()).unwrap();
        holder.join().unwrap();
        timeout(Duration::from_secs(5), blocked)
            .await
            .expect("the blocked request never completed")
            .unwrap();
        wait_until("the queued expiry to be handled", || {
            !session.live_typing.expire_pending()
        })
        .await;
        session.live_typing.override_mono(None);
        assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
    }

    /// Two refreshes arrive while the actor is still inside a Store-blocked typing request, so both
    /// are pending when the actor next runs: one wake is queued and the second refresh coalesces into
    /// the first. The superseded refresh must start a fresh incarnation, so a frame sealed before the
    /// revocation is rejected at the final boundary and never reaches the socket.
    #[tokio::test(flavor = "current_thread")]
    async fn coalesced_refreshes_revoke_then_restore_retire_the_pending_incarnation() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let (fixture, session, conversation) = real_supervisor_session(&origin);
        let second = ConversationId::new();
        publish_gateway_conversations(&fixture, &session, &[conversation, second]);
        start(session.clone());
        let mut peer = accept_live_peer(&listener).await;
        send_server_hello(&mut peer).await;
        wait_for_live_enabled(&session, true).await;
        let gateway = fixture.binding.device_id.clone();

        let (probe_tx, probe_rx) = std::sync::mpsc::channel();
        session.live_typing.install_status_probe(probe_tx);
        let (release, holder) = hold_store(&session);
        let pre_revocation = tokio::spawn({
            let sending = session.clone();
            async move { request_send_typing(&sending, conversation, TypingStateV2::Started).await }
        });
        timeout(Duration::from_secs(5), async {
            loop {
                if probe_rx.try_recv().is_ok() {
                    return;
                }
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the actor never reached the Store");

        // Revoke, then restore the same roster; both arrive before the actor handles either.
        session
            .live_typing
            .submit_gateway_refresh(&session, status_refresh(&session, &[], false));
        session.live_typing.submit_gateway_refresh(
            &session,
            status_refresh(&session, &[gateway.as_str()], true),
        );
        assert_eq!(
            session.live_typing.refresh_wakes.load(Ordering::Acquire),
            1,
            "the refresh inbox must queue exactly one wake"
        );

        release.send(()).unwrap();
        holder.join().unwrap();
        timeout(Duration::from_secs(5), pre_revocation)
            .await
            .expect("the blocked request never completed")
            .unwrap();

        match timeout(Duration::from_millis(500), peer.next()).await {
            Err(_) => {}
            Ok(Some(Ok(Message::Text(_)))) => {
                panic!("a frame sealed before the coalesced revocation reached the socket")
            }
            Ok(_) => {}
        }
        assert!(request_send_typing(&session, second, TypingStateV2::Started).await);
        let transmitted = timeout(Duration::from_secs(5), async {
            loop {
                if let Some(Ok(Message::Text(_))) = peer.next().await {
                    return;
                }
            }
        })
        .await;
        assert!(
            transmitted.is_ok(),
            "the fresh incarnation did not transmit"
        );
        assert!(crate::sync::drain(&session, Duration::from_secs(5)).await);
    }

    /// The actor on its own thread with no supervisor, so each test controls every wake.
    struct BareActor {
        commands: mpsc::UnboundedSender<Cmd>,
        thread: Option<thread::JoinHandle<()>>,
        sealed: mpsc::Receiver<SealedFrame>,
    }

    fn spawn_bare_actor(session: &Arc<Session>) -> BareActor {
        let (commands, command_rx) = mpsc::unbounded_channel();
        let (sealed_tx, sealed) = mpsc::channel(SEALED_QUEUE_LIMIT);
        let (published_tx, _published) = watch::channel(Published::default());
        let actor = TypingActor::new(session.clone(), sealed_tx, published_tx);
        session.live_typing.install(commands.clone());
        let thread = thread::spawn(move || actor.run(command_rx));
        BareActor {
            commands,
            thread: Some(thread),
            sealed,
        }
    }

    impl BareActor {
        /// Round-trips a query behind everything already queued, so earlier wakes have run.
        fn sync(&self) -> usize {
            let (reply, received) = oneshot::channel();
            self.commands
                .send(Cmd::DisplayCount { reply })
                .expect("the actor is running");
            received.blocking_recv().expect("the actor replied")
        }
    }

    impl Drop for BareActor {
        fn drop(&mut self) {
            let _ = self.commands.send(Cmd::Shutdown);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    fn wait_sync(what: &str, ready: impl Fn() -> bool) {
        let started = std::time::Instant::now();
        while !ready() {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "timed out waiting for {what}"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Enabled-incarnation probe that does not consume a start: a seal for a conversation nothing else
    /// has started returns the outbound generation.
    fn incarnation_of(
        session: &Session,
        conversation: ConversationId,
        device: DeviceId,
    ) -> LiveEnableGeneration {
        session
            .client
            .seal_typing_signal_v2(
                conversation,
                device,
                TypingOriginV2::VaultDevice,
                None,
                TypingStateV2::Started,
                session.live_typing.clock(),
            )
            .unwrap()
            .expect("an enabled incarnation seals")
            .generation
    }

    /// DAR3-01: a blocked actor and many wakes leave exactly one Reevaluate queued; the flag clears
    /// when the actor handles it.
    #[test]
    fn reevaluate_wakes_coalesce_while_the_actor_is_blocked() {
        let (_fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
        let bare = spawn_bare_actor(&session);
        let (probe_tx, probe_rx) = std::sync::mpsc::channel();
        session.live_typing.install_status_probe(probe_tx);
        let (release, holder) = hold_store(&session);
        let (reply, blocked) = oneshot::channel();
        bare.commands
            .send(Cmd::SendTyping {
                conversation_id: conversation,
                state: TypingStateV2::Started,
                reply,
            })
            .unwrap();
        probe_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the actor never reached the Store");

        for _ in 0..100 {
            session.live_typing.request_reevaluate();
        }
        assert_eq!(
            session.live_typing.reevaluate_sends.load(Ordering::Acquire),
            1,
            "blocked wakes must queue exactly one Reevaluate"
        );

        release.send(()).unwrap();
        holder.join().unwrap();
        blocked.blocking_recv().unwrap();
        wait_sync("the queued Reevaluate to be handled", || {
            !session
                .live_typing
                .reevaluate_queued
                .load(Ordering::Acquire)
        });
        session.live_typing.request_reevaluate();
        assert_eq!(
            session.live_typing.reevaluate_sends.load(Ordering::Acquire),
            2,
            "a wake after handling was absorbed"
        );
        drop(bare);
    }

    /// DAR3-01: socket flaps while the actor is blocked produce one queued wake, and the final Up
    /// starts a fresh incarnation (Up→Down→Up is not a single Up).
    #[test]
    fn socket_flaps_while_the_actor_is_blocked_coalesce_and_restart_the_incarnation() {
        let (fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
        let (first_conversation, second_conversation, third_conversation) =
            (conversation, ConversationId::new(), ConversationId::new());
        publish_gateway_conversations(
            &fixture,
            &session,
            &[first_conversation, second_conversation, third_conversation],
        );
        let device: DeviceId = fixture.binding.device_id.parse().unwrap();
        let bare = spawn_bare_actor(&session);
        session.live_typing.set_socket(true);
        wait_sync("the first socket to enable", || {
            session.client.set_typing_sharing(true).is_ok()
        });
        assert_eq!(bare.sync(), 0);
        let first = incarnation_of(&session, first_conversation, device);
        let wakes_before = session.live_typing.socket_wakes.load(Ordering::Acquire);

        let (probe_tx, probe_rx) = std::sync::mpsc::channel();
        session.live_typing.install_status_probe(probe_tx);
        let (release, holder) = hold_store(&session);
        let (reply, blocked) = oneshot::channel();
        bare.commands
            .send(Cmd::SendTyping {
                conversation_id: second_conversation,
                state: TypingStateV2::Started,
                reply,
            })
            .unwrap();
        probe_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the actor never reached the Store");

        for _ in 0..200 {
            session.live_typing.set_socket(false);
            session.live_typing.set_socket(true);
        }
        assert_eq!(
            session.live_typing.socket_wakes.load(Ordering::Acquire) - wakes_before,
            1,
            "socket flaps must queue exactly one wake"
        );

        release.send(()).unwrap();
        holder.join().unwrap();
        blocked.blocking_recv().unwrap();
        assert_eq!(bare.sync(), 0);
        let second = incarnation_of(&session, third_conversation, device);
        assert_ne!(first, second, "Up→Down→Up kept the old incarnation");
        assert!(session.client.set_typing_sharing(true).is_ok());
        drop(bare);
    }

    /// DAR3-01: flaps that end Down leave the core disabled and still queue one wake.
    #[test]
    fn socket_flaps_ending_down_disable_the_core() {
        let (_fixture, session, conversation) = real_supervisor_session("http://127.0.0.1:9");
        let bare = spawn_bare_actor(&session);
        session.live_typing.set_socket(true);
        wait_sync("the socket to enable", || {
            session.client.set_typing_sharing(true).is_ok()
        });
        assert_eq!(bare.sync(), 0);
        let wakes_before = session.live_typing.socket_wakes.load(Ordering::Acquire);

        let (probe_tx, probe_rx) = std::sync::mpsc::channel();
        session.live_typing.install_status_probe(probe_tx);
        let (release, holder) = hold_store(&session);
        let (reply, blocked) = oneshot::channel();
        bare.commands
            .send(Cmd::SendTyping {
                conversation_id: conversation,
                state: TypingStateV2::Started,
                reply,
            })
            .unwrap();
        probe_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the actor never reached the Store");
        for _ in 0..200 {
            session.live_typing.set_socket(true);
            session.live_typing.set_socket(false);
        }
        assert_eq!(
            session.live_typing.socket_wakes.load(Ordering::Acquire) - wakes_before,
            1,
            "socket flaps must queue exactly one wake"
        );
        release.send(()).unwrap();
        holder.join().unwrap();
        blocked.blocking_recv().unwrap();
        assert_eq!(bare.sync(), 0);
        assert_eq!(
            session.client.set_typing_sharing(true),
            Err(LiveError::Disabled)
        );
        drop(bare);
    }
}
