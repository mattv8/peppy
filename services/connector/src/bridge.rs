//! Worker-level bridge supervisor (spec §5.2.1, decisions "Connector worker runtime split").
//!
//! One bridge connection serves the whole worker. The supervisor owns the Go store key, the
//! reconnect loop, inbound dispatch and the login, send and pause relays. Vault work sits behind
//! `InboundSink`, which the bound vault runtime implements.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::{self, OpenOptions},
    io::{self, ErrorKind, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use peppy_hosted_api::connectors::LoginStep;
use tokio::{
    sync::{Mutex as AsyncMutex, Notify, Semaphore, mpsc, oneshot},
    task,
    time::{Instant, MissedTickBehavior, interval, sleep, timeout_at},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    bridge_protocol::{
        self as wire, AccountState, Event, LoginInput, LoginStart, LoginStepFrame,
        NetworkDescriptor, SendResult,
    },
    login::{LoginError, LoginRegistry},
    socket::{self, BridgeEndpoint, BridgeError, BridgeHandle, BridgeInbound, MediaChunkInbound},
};

/// First reconnect delay; also the delay after a connection that served traffic.
pub const RECONNECT_MIN: Duration = Duration::from_secs(1);
/// Longest reconnect delay.
pub const RECONNECT_MAX: Duration = Duration::from_secs(30);
/// How often idle logins are checked for expiry.
const LOGIN_EXPIRY_TICK: Duration = Duration::from_secs(30);
/// Size of the Go store key.
const STORE_KEY_BYTES: usize = 32;
const MEDIA_DEADLINE: Duration = Duration::from_secs(120);
const MEDIA_IDLE: Duration = Duration::from_secs(30);
/// Pre-allocation cap for a media buffer; it grows toward `max_bytes` as chunks arrive.
const MEDIA_INITIAL_CAPACITY: u64 = 64 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum MediaFetchError {
    #[error("bridge unavailable")]
    Unavailable,
    #[error("bridge media error: {0}")]
    Bridge(String),
    #[error("media protocol violation")]
    Protocol,
    #[error("media fetch timed out")]
    Timeout,
    #[error("media exceeds the limit")]
    TooLarge,
}

enum AssemblyState {
    Open,
    Done,
    Failed(MediaFetchError),
}

struct Assembly {
    buffer: Zeroizing<Vec<u8>>,
    max_bytes: u64,
    state: AssemblyState,
}

struct MediaWaiter {
    assembly: Mutex<Assembly>,
    notify: Notify,
}

/// Whether an inbound event was applied and may be acknowledged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disposition {
    /// Applied, or rejected and logged: acknowledge it.
    Ack,
    /// A retryable failure: do not acknowledge, and apply no later event on this connection.
    Hold,
}

/// The vault side of the bridge. Called on a blocking thread.
pub trait InboundSink: Send + Sync + 'static {
    /// Persisted cursor: the highest seq already applied.
    fn acked_through(&self) -> Option<u64>;
    fn event(&self, event: &Event) -> Disposition;
    fn account(&self, state: &AccountState);
}

/// Why a bridge operation could not run.
#[derive(Debug, thiserror::Error)]
pub enum BridgeOpError {
    #[error("bridge is not connected")]
    Unavailable,
    #[error(transparent)]
    Login(#[from] LoginError),
    #[error(transparent)]
    Bridge(#[from] BridgeError),
}

/// The live connection the supervisor serves.
struct Session {
    id: u64,
    handle: BridgeHandle,
    cancel: CancellationToken,
    /// The pause state the bridge confirmed for this connection (written, not just requested).
    paused: bool,
}

/// One authenticated connection retained for a revoke attempt.
pub(crate) struct RevokeSession {
    id: u64,
    handle: BridgeHandle,
}

#[derive(Default)]
struct Shared {
    session: Option<Session>,
    next_session: u64,
    networks: Vec<NetworkDescriptor>,
    sink: Option<Arc<dyn InboundSink>>,
    /// An event was held on this connection; the session ends so it is redelivered.
    holding: bool,
    /// Logins started on the current connection that are not yet finished.
    open_logins: BTreeSet<Uuid>,
    pending_sends: HashMap<Uuid, oneshot::Sender<SendResult>>,
    pending_media: HashMap<Uuid, Arc<MediaWaiter>>,
}

struct MediaSlot<'a> {
    supervisor: &'a BridgeSupervisor,
    handle: BridgeHandle,
    fetch_id: Uuid,
    finished: bool,
}

impl Drop for MediaSlot<'_> {
    fn drop(&mut self) {
        self.supervisor
            .shared()
            .pending_media
            .remove(&self.fetch_id);
        if !self.finished {
            self.handle.try_cancel_media(self.fetch_id);
        }
    }
}

/// Releases a request id's `pending_sends` entry when the send that claimed it ends.
struct PendingSlot<'a> {
    supervisor: &'a BridgeSupervisor,
    request_id: Uuid,
}

impl Drop for PendingSlot<'_> {
    fn drop(&mut self) {
        self.supervisor
            .shared()
            .pending_sends
            .remove(&self.request_id);
    }
}

/// A freshly authenticated connection, ready for dispatch.
struct Live {
    id: u64,
    handle: BridgeHandle,
    cancel: CancellationToken,
    inbound: mpsc::Receiver<BridgeInbound>,
}

/// Connection, reconnect and relays for the worker's one bridge.
pub struct BridgeSupervisor {
    endpoint: BridgeEndpoint,
    store_key_path: PathBuf,
    logins: LoginRegistry,
    shared: Mutex<Shared>,
    /// Serialises store-key use: connect and install under it, revoke deletes under it.
    key_gate: AsyncMutex<()>,
    media_permits: Semaphore,
}

impl BridgeSupervisor {
    pub fn new(endpoint: BridgeEndpoint, store_key_path: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            endpoint,
            store_key_path,
            logins: LoginRegistry::new(),
            shared: Mutex::new(Shared::default()),
            key_gate: AsyncMutex::new(()),
            media_permits: Semaphore::new(wire::MAX_MEDIA_FETCHES),
        })
    }

    /// Connects, serves the bridge and reconnects until `shutdown` is cancelled.
    pub async fn run(self: Arc<Self>, shutdown: CancellationToken) {
        let expiry = tokio::spawn(Arc::clone(&self).expire_logins_until(shutdown.clone()));
        let mut backoff = RECONNECT_MIN;
        while !shutdown.is_cancelled() {
            let delay = match self.open_session(&shutdown).await {
                Ok(live) => {
                    self.dispatch(&live.handle, live.inbound, &live.cancel)
                        .await;
                    self.detach(live.id);
                    live.handle.close().await;
                    backoff = RECONNECT_MIN;
                    RECONNECT_MIN
                }
                Err(error) => {
                    tracing::warn!(%error, "bridge connect failed");
                    let delay = backoff;
                    backoff = (backoff * 2).min(RECONNECT_MAX);
                    delay
                }
            };
            tokio::select! {
                () = shutdown.cancelled() => break,
                () = sleep(delay) => {}
            }
        }
        let _ = expiry.await;
    }

    /// Binds the vault. A held event is redelivered on the next connection.
    pub async fn bind(&self, sink: Arc<dyn InboundSink>) {
        self.shared().sink = Some(sink);
    }

    pub async fn unbind(&self) {
        self.shared().sink = None;
    }

    /// The networks from the last `hello_ok`; empty until the first connection.
    pub async fn networks(&self) -> Vec<NetworkDescriptor> {
        self.shared().networks.clone()
    }

    pub fn connected(&self) -> bool {
        self.shared().session.is_some()
    }

    pub async fn login_start(&self, network: &str, flow: &str) -> Result<Uuid, BridgeOpError> {
        let handle = self.live_handle().ok_or(BridgeOpError::Unavailable)?;
        let login_id = self.logins.start(network, flow)?;
        self.shared().open_logins.insert(login_id);
        let start = LoginStart {
            login_id,
            network: network.to_owned(),
            flow: flow.to_owned(),
        };
        if let Err(error) = handle.login_start(start).await {
            self.shared().open_logins.remove(&login_id);
            let _ = self.logins.finish(login_id);
            return Err(error.into());
        }
        Ok(login_id)
    }

    pub(crate) fn login_network(&self, login_id: Uuid) -> Result<String, LoginError> {
        self.logins
            .describe(login_id)
            .map(|(network, _)| network)
            .ok_or(LoginError::NotFound)
    }

    pub async fn login_input(
        &self,
        login_id: Uuid,
        fields: BTreeMap<String, String>,
    ) -> Result<(), BridgeOpError> {
        let handle = self.live_handle().ok_or(BridgeOpError::Unavailable)?;
        if self.logins.describe(login_id).is_none() {
            return Err(LoginError::NotFound.into());
        }
        Ok(handle.login_input(LoginInput { login_id, fields }).await?)
    }

    /// Cancels locally, which frees the login's slot, then tells the bridge when connected.
    pub async fn login_cancel(&self, login_id: Uuid) -> Result<(), BridgeOpError> {
        self.logins.cancel(login_id)?;
        self.shared().open_logins.remove(&login_id);
        match self.live_handle() {
            Some(handle) => Ok(handle.login_cancel(login_id).await?),
            None => Ok(()),
        }
    }

    pub async fn login_steps(
        &self,
        login_id: Uuid,
        after: u32,
        wait: Duration,
    ) -> Result<Vec<LoginStepFrame>, BridgeOpError> {
        Ok(self.logins.steps(login_id, after, wait).await?)
    }

    pub async fn logout(&self, network: &str, account_id: &str) -> Result<(), BridgeOpError> {
        let handle = self.live_handle().ok_or(BridgeOpError::Unavailable)?;
        Ok(handle.logout(network, account_id).await?)
    }

    /// Captures the current authenticated generation before reading the revoke inventory.
    pub(crate) async fn revoke_session(&self) -> io::Result<Option<RevokeSession>> {
        let _gate = self.key_gate.lock().await;
        let shared = self.shared();
        if shared.holding || !shared.open_logins.is_empty() {
            return Err(io::Error::other("bridge session unavailable for revoke"));
        }
        match shared.session.as_ref() {
            Some(session) if !session.cancel.is_cancelled() && session.handle.is_live() => {
                Ok(Some(RevokeSession {
                    id: session.id,
                    handle: session.handle.clone(),
                }))
            }
            Some(_) => Err(io::Error::other("bridge session unavailable for revoke")),
            None => match fs::symlink_metadata(&self.store_key_path) {
                Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error),
                Ok(_) => Err(io::Error::other("bridge key exists while disconnected")),
            },
        }
    }

    fn revoke_session_live(&self, expected: &RevokeSession) -> bool {
        let shared = self.shared();
        !shared.holding
            && shared.open_logins.is_empty()
            && shared.session.as_ref().is_some_and(|session| {
                session.id == expected.id
                    && !session.cancel.is_cancelled()
                    && session.handle.is_live()
                    && expected.handle.is_live()
            })
    }

    pub(crate) async fn revoke_logout(
        &self,
        session: &RevokeSession,
        network: &str,
        account_id: &str,
    ) -> Result<(), BridgeOpError> {
        if !self.revoke_session_live(session) {
            return Err(BridgeOpError::Unavailable);
        }
        Ok(session.handle.logout(network, account_id).await?)
    }

    /// Retires only the captured, locally live generation. A successful check is not proof of
    /// remote health or of a complete provider inventory.
    pub(crate) async fn retire_revoke_session(
        &self,
        expected: Option<&RevokeSession>,
    ) -> io::Result<()> {
        let _gate = self.key_gate.lock().await;
        let shared = self.shared();
        if shared.holding || !shared.open_logins.is_empty() {
            return Err(io::Error::other("bridge session unavailable for revoke"));
        }
        match expected {
            Some(expected)
                if shared.session.as_ref().is_some_and(|session| {
                    session.id == expected.id
                        && !session.cancel.is_cancelled()
                        && session.handle.is_live()
                        && expected.handle.is_live()
                }) =>
            {
                expected.handle.retire_if_live(|| {
                    fs::remove_file(&self.store_key_path)?;
                    let parent = self
                        .store_key_path
                        .parent()
                        .ok_or_else(|| io::Error::other("bridge key has no parent directory"))?;
                    fs::File::open(parent)?.sync_all()
                })?;
            }
            None if shared.session.is_none() => match fs::symlink_metadata(&self.store_key_path) {
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
                Err(error) => return Err(error),
                Ok(_) => return Err(io::Error::other("bridge key exists while disconnected")),
            },
            _ => return Err(io::Error::other("bridge session changed during revoke")),
        }
        drop(shared);
        if let Some(expected) = expected {
            self.detach(expected.id);
        }
        Ok(())
    }

    /// Pauses or resumes the bridge. A state already written on this connection is not written
    /// again. Refused with `Unavailable` when disconnected, and the state is cached only after the
    /// write succeeds, so the caller's next pass retries.
    pub async fn set_paused(&self, paused: bool) -> Result<(), BridgeOpError> {
        let (handle, id, applied) = {
            let shared = self.shared();
            let session = shared.session.as_ref().ok_or(BridgeOpError::Unavailable)?;
            (session.handle.clone(), session.id, session.paused)
        };
        if applied == paused {
            return Ok(());
        }
        if paused {
            handle.pause().await?;
        } else {
            handle.resume().await?;
        }
        if let Some(session) = self
            .shared()
            .session
            .as_mut()
            .filter(|session| session.id == id)
        {
            session.paused = paused;
        }
        Ok(())
    }

    /// Sends one message and waits for its `send_result`. Fails with `Unavailable` if the
    /// connection ends first; the bridge then reports `unknown` after a restart.
    pub async fn send(&self, request: wire::Send) -> Result<SendResult, BridgeOpError> {
        let handle = self.live_handle().ok_or(BridgeOpError::Unavailable)?;
        let request_id = request.request_id;
        let (waiter, result) = oneshot::channel();
        {
            let mut shared = self.shared();
            if shared.pending_sends.contains_key(&request_id) {
                return Err(BridgeError::Protocol("send already in flight").into());
            }
            shared.pending_sends.insert(request_id, waiter);
        }
        // A caller that stops waiting (a timeout or a cancelled task) frees the slot, so the
        // request id is never stuck as in flight.
        let _slot = PendingSlot {
            supervisor: self,
            request_id,
        };
        if let Err(error) = handle.send_message(request).await {
            self.shared().pending_sends.remove(&request_id);
            return Err(error.into());
        }
        result.await.map_err(|_| BridgeOpError::Unavailable)
    }

    pub async fn fetch_media(
        &self,
        network: &str,
        account_id: &str,
        media_ref: &str,
        max_bytes: u64,
    ) -> Result<Zeroizing<Vec<u8>>, MediaFetchError> {
        if max_bytes == 0 || max_bytes > wire::MEDIA_MAX_BYTES {
            return Err(MediaFetchError::TooLarge);
        }
        let _permit = self
            .media_permits
            .acquire()
            .await
            .map_err(|_| MediaFetchError::Unavailable)?;
        let fetch_id = Uuid::new_v4();
        let waiter = Arc::new(MediaWaiter {
            assembly: Mutex::new(Assembly {
                buffer: Zeroizing::new(Vec::with_capacity(
                    max_bytes.min(MEDIA_INITIAL_CAPACITY) as usize
                )),
                max_bytes,
                state: AssemblyState::Open,
            }),
            notify: Notify::new(),
        });
        let handle = {
            let mut shared = self.shared();
            let handle = shared
                .session
                .as_ref()
                .ok_or(MediaFetchError::Unavailable)?
                .handle
                .clone();
            shared.pending_media.insert(fetch_id, Arc::clone(&waiter));
            handle
        };
        let mut slot = MediaSlot {
            supervisor: self,
            handle: handle.clone(),
            fetch_id,
            finished: false,
        };
        let deadline = Instant::now() + MEDIA_DEADLINE;
        handle
            .send_media_fetch(wire::MediaFetch {
                fetch_id,
                network: network.to_owned(),
                account_id: account_id.to_owned(),
                media_ref: media_ref.to_owned(),
                max_bytes,
            })
            .await
            .map_err(|_| MediaFetchError::Unavailable)?;
        loop {
            let notified = waiter.notify.notified();
            {
                let mut assembly = waiter
                    .assembly
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if !matches!(assembly.state, AssemblyState::Open) {
                    match std::mem::replace(&mut assembly.state, AssemblyState::Open) {
                        AssemblyState::Done => {
                            slot.finished = true;
                            return Ok(std::mem::take(&mut assembly.buffer));
                        }
                        AssemblyState::Failed(error) => {
                            slot.finished = matches!(error, MediaFetchError::Bridge(_));
                            return Err(error);
                        }
                        AssemblyState::Open => unreachable!(),
                    }
                }
            }
            timeout_at(deadline.min(Instant::now() + MEDIA_IDLE), notified)
                .await
                .map_err(|_| MediaFetchError::Timeout)?;
        }
    }

    /// Retires the current bridge key only while its captured session remains locally live.
    pub async fn forget_store_key(&self) -> io::Result<()> {
        let session = self.revoke_session().await?;
        self.retire_revoke_session(session.as_ref()).await
    }

    fn shared(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn sink(&self) -> Option<Arc<dyn InboundSink>> {
        self.shared().sink.clone()
    }

    fn live_handle(&self) -> Option<BridgeHandle> {
        self.shared()
            .session
            .as_ref()
            .map(|session| session.handle.clone())
    }

    /// Loads the store key, connects and installs the session, all under the key gate, so that a
    /// revocation cannot delete the key between the connect and the install.
    async fn open_session(&self, shutdown: &CancellationToken) -> Result<Live, BridgeError> {
        let _gate = self.key_gate.lock().await;
        let store_key = load_or_create_store_key(&self.store_key_path)?;
        let acked_through = self.acked_through().await;
        let (handle, hello_ok, inbound) =
            socket::connect(&self.endpoint, &store_key, acked_through).await?;
        drop(store_key);

        let cancel = shutdown.child_token();
        let id = {
            let mut shared = self.shared();
            shared.next_session += 1;
            let id = shared.next_session;
            shared.session = Some(Session {
                id,
                handle: handle.clone(),
                cancel: cancel.clone(),
                paused: false,
            });
            shared.networks = hello_ok.networks;
            shared.holding = false;
            id
        };
        Ok(Live {
            id,
            handle,
            cancel,
            inbound,
        })
    }

    async fn acked_through(&self) -> Option<u64> {
        let sink = self.sink()?;
        task::spawn_blocking(move || sink.acked_through())
            .await
            .ok()
            .flatten()
    }

    /// Serves inbound frames until the connection closes, is cancelled, or the bridge goes away.
    async fn dispatch(
        &self,
        handle: &BridgeHandle,
        mut inbound: mpsc::Receiver<BridgeInbound>,
        cancel: &CancellationToken,
    ) {
        loop {
            if self.shared().holding {
                return;
            }
            let item = tokio::select! {
                () = cancel.cancelled() => return,
                item = inbound.recv() => item,
            };
            match item {
                None | Some(BridgeInbound::Closed) => return,
                Some(BridgeInbound::Event(event)) => self.deliver_event(handle, event).await,
                Some(BridgeInbound::LoginStep(frame)) => self.relay_login_step(frame),
                Some(BridgeInbound::Account(state)) => self.deliver_account(state).await,
                Some(BridgeInbound::SendResult(result)) => self.complete_send(result),
                Some(BridgeInbound::MediaChunk(chunk)) => self.relay_media_chunk(chunk),
                Some(BridgeInbound::MediaError(error)) => self.relay_media_error(error),
            }
        }
    }

    async fn deliver_event(&self, handle: &BridgeHandle, event: Event) {
        let Some(sink) = self.sink() else {
            self.hold();
            return;
        };
        let seq = event.seq;
        let disposition = task::spawn_blocking(move || sink.event(&event))
            .await
            .unwrap_or(Disposition::Hold);
        match disposition {
            Disposition::Ack => {
                if let Err(error) = handle.ack(seq).await {
                    tracing::warn!(seq, %error, "bridge ack failed");
                    self.hold();
                }
            }
            Disposition::Hold => self.hold(),
        }
    }

    fn hold(&self) {
        self.shared().holding = true;
    }

    async fn deliver_account(&self, state: AccountState) {
        let Some(sink) = self.sink() else {
            return;
        };
        if let Err(error) = task::spawn_blocking(move || sink.account(&state)).await {
            tracing::warn!(%error, "account state delivery failed");
        }
    }

    fn relay_login_step(&self, frame: LoginStepFrame) {
        let login_id = frame.login_id;
        if is_terminal(&frame.step) {
            self.shared().open_logins.remove(&login_id);
        }
        if let Err(error) = self.logins.push(frame) {
            tracing::warn!(%login_id, %error, "login step not relayed");
        }
    }

    fn complete_send(&self, result: SendResult) {
        let waiter = self.shared().pending_sends.remove(&result.request_id);
        match waiter {
            Some(waiter) => {
                let _ = waiter.send(result);
            }
            None => tracing::warn!(request_id = %result.request_id, "send result has no caller"),
        }
    }

    fn relay_media_chunk(&self, chunk: MediaChunkInbound) {
        let shared = self.shared();
        let Some(waiter) = shared.pending_media.get(&chunk.fetch_id) else {
            tracing::debug!("media frame has no caller");
            return;
        };
        let mut assembly = waiter
            .assembly
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if matches!(assembly.state, AssemblyState::Failed(_)) {
            return;
        }
        let result = if !matches!(assembly.state, AssemblyState::Open)
            || chunk.offset != assembly.buffer.len() as u64
        {
            Err(MediaFetchError::Protocol)
        } else {
            wire::decode_media_chunk(&chunk.data_base64)
                .map_err(|_| MediaFetchError::Protocol)
                .and_then(|data| {
                    if data.len() > wire::MEDIA_CHUNK_MAX_BYTES {
                        Err(MediaFetchError::Protocol)
                    } else if assembly.buffer.len() as u64 + data.len() as u64 > assembly.max_bytes
                    {
                        Err(MediaFetchError::TooLarge)
                    } else {
                        let needed = assembly.buffer.len() + data.len();
                        if needed > assembly.buffer.capacity() {
                            // Growing via `extend_from_slice` would free the old heap buffer
                            // without zeroizing it; assigning a fresh `Zeroizing` buffer drops
                            // (and zeroizes) the previous one.
                            let new_cap = (assembly
                                .buffer
                                .capacity()
                                .max(MEDIA_INITIAL_CAPACITY as usize)
                                * 2)
                            .max(needed)
                            .min(assembly.max_bytes as usize);
                            let mut next = Zeroizing::new(Vec::with_capacity(new_cap));
                            next.extend_from_slice(&assembly.buffer);
                            next.extend_from_slice(&data);
                            assembly.buffer = next;
                        } else {
                            assembly.buffer.extend_from_slice(&data);
                        }
                        Ok(())
                    }
                })
        };
        match result {
            Err(error) => assembly.state = AssemblyState::Failed(error),
            Ok(()) if chunk.last => assembly.state = AssemblyState::Done,
            Ok(()) => {}
        }
        waiter.notify.notify_one();
    }

    fn relay_media_error(&self, error: wire::MediaError) {
        let shared = self.shared();
        let Some(waiter) = shared.pending_media.get(&error.fetch_id) else {
            return;
        };
        let mut assembly = waiter
            .assembly
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if matches!(assembly.state, AssemblyState::Failed(_)) {
            return;
        }
        assembly.state = AssemblyState::Failed(if matches!(assembly.state, AssemblyState::Open) {
            MediaFetchError::Bridge(error.code)
        } else {
            MediaFetchError::Protocol
        });
        waiter.notify.notify_one();
    }

    async fn expire_logins_until(self: Arc<Self>, shutdown: CancellationToken) {
        let mut ticks = interval(LOGIN_EXPIRY_TICK);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                _ = ticks.tick() => self.expire_idle_logins().await,
            }
        }
    }

    async fn expire_idle_logins(&self) {
        for login_id in self.logins.expire_idle() {
            self.shared().open_logins.remove(&login_id);
            let Some(handle) = self.live_handle() else {
                continue;
            };
            if let Err(error) = handle.login_cancel(login_id).await {
                tracing::warn!(%login_id, %error, "idle login cancel not sent");
            }
        }
    }

    /// Clears the connection when `session_id` is still current.
    fn detach(&self, session_id: u64) {
        let (pending, logins) = {
            let mut shared = self.shared();
            let current = shared.session.as_ref().map(|session| session.id);
            if Some(session_id) != current {
                return;
            }
            if let Some(session) = shared.session.take() {
                session.cancel.cancel();
            }
            shared.holding = false;
            for waiter in shared.pending_media.values() {
                let mut assembly = waiter
                    .assembly
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if matches!(assembly.state, AssemblyState::Open) {
                    assembly.state = AssemblyState::Failed(MediaFetchError::Unavailable);
                    waiter.notify.notify_one();
                }
            }
            shared.pending_media.clear();
            (
                std::mem::take(&mut shared.pending_sends),
                std::mem::take(&mut shared.open_logins),
            )
        };
        drop(pending);
        for login_id in logins {
            let _ = self.logins.cancel(login_id);
        }
    }
}

fn is_terminal(step: &LoginStep) -> bool {
    matches!(
        step,
        LoginStep::Complete { .. } | LoginStep::Failed { .. } | LoginStep::Cancelled {}
    )
}

/// Reads the store key, creating it on first use.
fn load_or_create_store_key(path: &Path) -> io::Result<Zeroizing<[u8; STORE_KEY_BYTES]>> {
    let bytes = match peppy_worker_custody::read_private(path) {
        Ok(bytes) => Zeroizing::new(bytes),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            create_store_key(path)?;
            Zeroizing::new(peppy_worker_custody::read_private(path)?)
        }
        Err(error) => return Err(error),
    };
    let key: [u8; STORE_KEY_BYTES] = bytes
        .as_slice()
        .try_into()
        .map_err(|_| io::Error::new(ErrorKind::InvalidData, "bridge store key is not 32 bytes"))?;
    Ok(Zeroizing::new(key))
}

/// Writes 32 CSPRNG bytes to a new 0600 file. An existing file is left to the reader to check.
fn create_store_key(path: &Path) -> io::Result<()> {
    let mut key = Zeroizing::new([0_u8; STORE_KEY_BYTES]);
    libsodium_rs::random::fill_bytes(&mut *key);
    let mut file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::AlreadyExists => return Ok(()),
        Err(error) => return Err(error),
    };
    let written = file.write_all(&*key).and_then(|()| file.sync_all());
    if let Err(error) = written {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod revoke_tests {
    use super::*;

    #[tokio::test]
    async fn unbootstrapped_empty_bridge_retires_without_a_key() {
        let directory = tempfile::tempdir().unwrap();
        let key = directory.path().join("key");
        let bridge = BridgeSupervisor::new(
            BridgeEndpoint {
                socket_dir: directory.path().into(),
                token_dir: directory.path().into(),
                bridge_uid: 0,
            },
            key.clone(),
        );
        let session = bridge.revoke_session().await.unwrap();
        assert!(session.is_none());
        bridge
            .retire_revoke_session(session.as_ref())
            .await
            .unwrap();
        assert!(!key.exists());
    }
}

#[cfg(test)]
mod media_tests {
    use super::*;
    use base64::{Engine as _, engine::general_purpose::STANDARD};

    fn setup(max_bytes: u64) -> (Arc<BridgeSupervisor>, Uuid, Arc<MediaWaiter>) {
        let supervisor = BridgeSupervisor::new(
            BridgeEndpoint {
                socket_dir: PathBuf::new(),
                token_dir: PathBuf::new(),
                bridge_uid: 0,
            },
            PathBuf::new(),
        );
        let fetch_id = Uuid::new_v4();
        let waiter = Arc::new(MediaWaiter {
            assembly: Mutex::new(Assembly {
                buffer: Zeroizing::new(Vec::with_capacity(max_bytes as usize)),
                max_bytes,
                state: AssemblyState::Open,
            }),
            notify: Notify::new(),
        });
        supervisor
            .shared()
            .pending_media
            .insert(fetch_id, Arc::clone(&waiter));
        (supervisor, fetch_id, waiter)
    }

    fn chunk(fetch_id: Uuid, offset: u64, encoded: &str, last: bool) -> MediaChunkInbound {
        MediaChunkInbound {
            fetch_id,
            offset,
            data_base64: Zeroizing::new(encoded.to_owned()),
            last,
        }
    }

    #[test]
    fn full_media_burst_fits_without_consumer_progress() {
        for size in [512 * 1024, 8 * 1024] {
            let (supervisor, id, waiter) = setup(wire::MEDIA_MAX_BYTES);
            let encoded = STANDARD.encode(vec![42_u8; size]);
            for index in 0..(wire::MEDIA_MAX_BYTES as usize / size) {
                supervisor.relay_media_chunk(chunk(id, (index * size) as u64, &encoded, false));
            }
            supervisor.relay_media_chunk(chunk(id, wire::MEDIA_MAX_BYTES, "", true));
            let assembly = waiter.assembly.lock().unwrap();
            assert!(matches!(assembly.state, AssemblyState::Done));
            assert_eq!(assembly.buffer.len() as u64, wire::MEDIA_MAX_BYTES);
            assert!(assembly.buffer.iter().all(|byte| *byte == 42));
        }
    }

    #[test]
    fn queued_chunk_after_terminal_is_a_protocol_violation() {
        let (supervisor, id, waiter) = setup(8);
        supervisor.relay_media_chunk(chunk(id, 0, "", true));
        supervisor.relay_media_chunk(chunk(id, 0, "", false));
        assert!(matches!(
            waiter.assembly.lock().unwrap().state,
            AssemblyState::Failed(MediaFetchError::Protocol)
        ));
        supervisor.shared().pending_media.remove(&id);
        supervisor.relay_media_chunk(chunk(id, 0, "", false));
    }
}
