//! Rust side of the bridge socket (spec §5.2.1): boot token, peer check, handshake, and one reader
//! and one writer task per connection. Both tasks stop when the connection's cancellation token is
//! cancelled, and `BridgeHandle::close` cancels and joins them.

use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use peppy_hosted_api::connectors::ConnectorAccountState;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{
        UnixStream,
        unix::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::timeout,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

use crate::bridge_protocol::{
    self as wire, Ack, Body, Empty, Frame, FrameError, Hello, HelloOk, LoginCancel, LoginInput,
    LoginStart, LoginStepFrame, Logout, MAX_FRAME_BYTES, MAX_QUEUED_CALLBACKS, SendResult,
};

/// Socket file name inside `socket_dir`.
pub const SOCKET_NAME: &str = "bridge.sock";
/// Boot token file name inside `token_dir`.
pub const BOOT_TOKEN_NAME: &str = "boot-token";
/// Hello must be answered within this bound.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// Rest of a frame (after its first byte) must arrive within this bound.
pub const FRAME_BODY_TIMEOUT: Duration = Duration::from_secs(10);
/// One write, or one handle call, waits at most this long.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// A logout waits this long for the bridge to confirm `logged_out` or refuse.
pub const LOGOUT_TIMEOUT: Duration = Duration::from_secs(30);

/// Where the bridge listens and where the boot token is written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BridgeEndpoint {
    pub socket_dir: PathBuf,
    pub token_dir: PathBuf,
    pub bridge_uid: u32,
}

/// Everything the bridge sends after the handshake.
#[derive(Debug, PartialEq)]
pub enum BridgeInbound {
    Event(wire::Event),
    LoginStep(LoginStepFrame),
    Account(wire::AccountState),
    SendResult(SendResult),
    MediaChunk(MediaChunkInbound),
    MediaError(wire::MediaError),
    /// The connection ended, or the bridge sent something the protocol forbids after handshake.
    Closed,
}

#[derive(Debug, PartialEq)]
pub struct MediaChunkInbound {
    pub fetch_id: Uuid,
    pub offset: u64,
    pub data_base64: Zeroizing<String>,
    pub last: bool,
}

/// Why a socket operation failed.
#[derive(Debug, thiserror::Error)]
pub enum BridgeError {
    #[error("bridge socket is not a socket owned by the bridge user")]
    SocketRefused,
    #[error("bridge peer uid does not match")]
    PeerRefused,
    #[error("bridge handshake or write timed out")]
    Timeout,
    #[error("bridge refused hello: {0}")]
    HelloRefused(String),
    #[error("bridge sent an unexpected frame: {0}")]
    Protocol(&'static str),
    #[error("bridge frame rejected: {0}")]
    Frame(#[from] FrameError),
    #[error("bridge i/o failed")]
    Io(#[from] std::io::Error),
    #[error("bridge connection is closed")]
    Closed,
    #[error("ack names no delivered event")]
    UnknownEvent,
    #[error("bridge refused logout: {0}")]
    LogoutRefused(String),
}

/// Event frame ids awaiting an ack, keyed by seq, plus the highest acked seq. Logouts awaiting the
/// bridge's confirmation, keyed by the logout frame id.
#[derive(Default)]
struct Tracking {
    delivered: BTreeMap<u64, Uuid>,
    acked_through: u64,
    /// Highest event seq delivered on this connection. Seqs must strictly increase.
    last_seq: Option<u64>,
    logouts: HashMap<Uuid, LogoutWaiter>,
}

struct LogoutWaiter {
    network: String,
    account_id: String,
    sender: oneshot::Sender<Result<(), BridgeError>>,
}

/// Removes a logout's `tracking.logouts` entry when its `BridgeHandle::logout` future ends,
/// including when the future is dropped mid-await.
struct LogoutSlot<'a> {
    tracking: &'a Mutex<Tracking>,
    id: Uuid,
}

impl Drop for LogoutSlot<'_> {
    fn drop(&mut self) {
        if let Ok(mut tracking) = self.tracking.lock() {
            tracking.logouts.remove(&self.id);
        }
    }
}

struct Outbound {
    bytes: Vec<u8>,
    done: oneshot::Sender<Result<(), BridgeError>>,
}

/// The connection's two tasks and the token that stops them.
struct Tasks {
    lifecycle: Arc<ConnectionLifecycle>,
    joins: Mutex<Option<Vec<JoinHandle<()>>>>,
}

struct ConnectionLifecycle {
    cancel: CancellationToken,
    transition: Mutex<()>,
}

impl ConnectionLifecycle {
    fn close(&self) {
        let _guard = self
            .transition
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.cancel.cancel();
    }

    fn retire(&self, unlink: impl FnOnce() -> std::io::Result<()>) -> std::io::Result<()> {
        let _guard = self
            .transition
            .lock()
            .map_err(|_| std::io::Error::other("bridge lifecycle unavailable"))?;
        if self.cancel.is_cancelled() {
            return Err(std::io::Error::other("bridge connection closed"));
        }
        unlink()
    }
}

#[cfg(test)]
mod logout_cancel_tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn dropping_a_logout_mid_await_removes_its_waiter() {
        let (outbound, _outbound_rx) = mpsc::channel(4);
        let tracking = Arc::new(Mutex::new(Tracking::default()));
        let handle = BridgeHandle {
            outbound,
            tracking: Arc::clone(&tracking),
            tasks: Arc::new(Tasks {
                lifecycle: Arc::new(ConnectionLifecycle {
                    cancel: CancellationToken::new(),
                    transition: Mutex::new(()),
                }),
                joins: Mutex::new(Some(Vec::new())),
            }),
        };

        // No writer replies, so the logout stays pending until the outer timeout drops it.
        let outcome = timeout(Duration::from_secs(1), handle.logout("whatsapp", "acct1")).await;

        assert!(outcome.is_err(), "logout should still be pending");
        assert!(tracking.lock().unwrap().logouts.is_empty());
    }
}

#[cfg(test)]
mod retirement_tests {
    use super::*;
    use std::sync::{Barrier, mpsc};

    fn lifecycle() -> Arc<ConnectionLifecycle> {
        Arc::new(ConnectionLifecycle {
            cancel: CancellationToken::new(),
            transition: Mutex::new(()),
        })
    }

    #[test]
    fn observed_close_before_retirement_preserves_key() {
        let directory = tempfile::tempdir().unwrap();
        let key = directory.path().join("key");
        fs::write(&key, b"key").unwrap();
        let lifecycle = lifecycle();
        let barrier = Arc::new(Barrier::new(2));
        let worker = {
            let lifecycle = lifecycle.clone();
            let barrier = barrier.clone();
            let key = key.clone();
            std::thread::spawn(move || {
                barrier.wait();
                lifecycle.retire(|| fs::remove_file(key))
            })
        };
        lifecycle.close();
        barrier.wait();
        assert!(worker.join().unwrap().is_err());
        assert!(key.exists());
    }

    #[test]
    fn close_waits_for_retirement_that_has_already_entered() {
        let directory = tempfile::tempdir().unwrap();
        let key = directory.path().join("key");
        fs::write(&key, b"key").unwrap();
        let lifecycle = lifecycle();
        let (entered, waiting) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let worker = {
            let lifecycle = lifecycle.clone();
            let key = key.clone();
            std::thread::spawn(move || {
                lifecycle.retire(|| {
                    entered.send(()).unwrap();
                    resume.recv().unwrap();
                    fs::remove_file(key)
                })
            })
        };
        waiting.recv().unwrap();
        let (close_started, close_waiting) = mpsc::channel();
        let (close_finished, close_result) = mpsc::channel();
        let close = {
            let lifecycle = lifecycle.clone();
            std::thread::spawn(move || {
                close_started.send(()).unwrap();
                lifecycle.close();
                close_finished.send(()).unwrap();
            })
        };
        close_waiting.recv().unwrap();
        assert!(
            close_result
                .recv_timeout(std::time::Duration::from_millis(50))
                .is_err()
        );
        release.send(()).unwrap();
        worker.join().unwrap().unwrap();
        close.join().unwrap();
        assert!(!key.exists());
        assert!(lifecycle.cancel.is_cancelled());
    }
}

/// Connection handle. Cheap to clone; each method writes one frame and returns once it is on the
/// socket or fails.
#[derive(Clone)]
pub struct BridgeHandle {
    outbound: mpsc::Sender<Outbound>,
    tracking: Arc<Mutex<Tracking>>,
    tasks: Arc<Tasks>,
}

impl std::fmt::Debug for BridgeHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BridgeHandle")
    }
}

/// Opens one authenticated connection. Writes `boot-token`, connects, checks the peer UID, sends
/// `hello` and waits for `hello_ok`. The token file is removed after every attempt, success or
/// failure.
pub async fn connect(
    endpoint: &BridgeEndpoint,
    store_key: &Zeroizing<[u8; 32]>,
    acked_through: Option<u64>,
) -> Result<(BridgeHandle, HelloOk, mpsc::Receiver<BridgeInbound>), BridgeError> {
    let token = new_boot_token();
    let attempt = match write_boot_token(&endpoint.token_dir, &token) {
        Ok(()) => handshake(endpoint, &token, store_key, acked_through).await,
        Err(error) => Err(BridgeError::Io(error)),
    };
    let removed = remove_boot_token(&endpoint.token_dir);
    match (attempt, removed) {
        (Ok(done), Ok(())) => Ok(done),
        (Err(error), _) => Err(error),
        (Ok(_), Err(error)) => Err(BridgeError::Io(error)),
    }
}

fn new_boot_token() -> Zeroizing<String> {
    let mut bytes = Zeroizing::new([0_u8; 32]);
    libsodium_rs::random::fill_bytes(&mut *bytes);
    Zeroizing::new(STANDARD.encode(*bytes))
}

/// Writes the token as mode 0440 in the shared group of `dir` (spec §5.2.1). Creation is exclusive
/// and never follows a symlink.
fn write_boot_token(dir: &Path, token: &str) -> std::io::Result<()> {
    let path = dir.join(BOOT_TOKEN_NAME);
    match fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o440)
        .open(&path)?;
    file.write_all(token.as_bytes())?;
    file.sync_all()?;
    let shared_group = fs::metadata(dir)?.gid();
    std::os::unix::fs::chown(&path, None, Some(shared_group))
}

fn remove_boot_token(dir: &Path) -> std::io::Result<()> {
    match fs::remove_file(dir.join(BOOT_TOKEN_NAME)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

async fn handshake(
    endpoint: &BridgeEndpoint,
    token: &Zeroizing<String>,
    store_key: &Zeroizing<[u8; 32]>,
    acked_through: Option<u64>,
) -> Result<(BridgeHandle, HelloOk, mpsc::Receiver<BridgeInbound>), BridgeError> {
    check_socket(endpoint)?;
    let stream = timeout(
        HANDSHAKE_TIMEOUT,
        UnixStream::connect(endpoint.socket_dir.join(SOCKET_NAME)),
    )
    .await
    .map_err(|_| BridgeError::Timeout)??;
    if stream.peer_cred()?.uid() != endpoint.bridge_uid {
        return Err(BridgeError::PeerRefused);
    }
    let (mut reader, mut writer) = stream.into_split();

    let hello_id = Uuid::new_v4();
    let mut frame = Frame {
        id: hello_id,
        reply_to: None,
        body: Body::Hello(Hello {
            token: token.to_string(),
            store_key: STANDARD.encode(**store_key),
            networks: None,
            acked_through,
        }),
    };
    let encoded = wire::encode(&frame)?;
    if let Body::Hello(hello) = &mut frame.body {
        hello.token.zeroize();
        hello.store_key.zeroize();
    }
    timeout(HANDSHAKE_TIMEOUT, writer.write_all(&encoded))
        .await
        .map_err(|_| BridgeError::Timeout)??;
    let mut encoded = Zeroizing::new(encoded);
    encoded.zeroize();

    let reply = timeout(HANDSHAKE_TIMEOUT, read_frame(&mut reader))
        .await
        .map_err(|_| BridgeError::Timeout)??;
    let hello_ok = match reply.body {
        Body::HelloOk(ok) if reply.reply_to == Some(hello_id) => ok,
        Body::Error(error) if reply.reply_to == Some(hello_id) => {
            return Err(BridgeError::HelloRefused(error.code));
        }
        _ => return Err(BridgeError::Protocol("expected hello_ok")),
    };

    let tracking = Arc::new(Mutex::new(Tracking {
        acked_through: acked_through.unwrap_or(0),
        ..Tracking::default()
    }));
    let (outbound, outbound_rx) = mpsc::channel(MAX_QUEUED_CALLBACKS);
    let (inbound_tx, inbound_rx) = mpsc::channel(MAX_QUEUED_CALLBACKS);
    let lifecycle = Arc::new(ConnectionLifecycle {
        cancel: CancellationToken::new(),
        transition: Mutex::new(()),
    });
    let writer_task = tokio::spawn(write_loop(writer, outbound_rx, lifecycle.clone()));
    let reader_task = tokio::spawn(read_loop(
        reader,
        inbound_tx,
        outbound.clone(),
        Arc::clone(&tracking),
        lifecycle.clone(),
    ));
    let tasks = Arc::new(Tasks {
        lifecycle,
        joins: Mutex::new(Some(vec![writer_task, reader_task])),
    });
    Ok((
        BridgeHandle {
            outbound,
            tracking,
            tasks,
        },
        hello_ok,
        inbound_rx,
    ))
}

/// Refuses a socket path that is a symlink, is not a socket, or is not owned by the bridge.
fn check_socket(endpoint: &BridgeEndpoint) -> Result<(), BridgeError> {
    let metadata = fs::symlink_metadata(endpoint.socket_dir.join(SOCKET_NAME))
        .map_err(|_| BridgeError::SocketRefused)?;
    if metadata.file_type().is_socket() && metadata.uid() == endpoint.bridge_uid {
        Ok(())
    } else {
        Err(BridgeError::SocketRefused)
    }
}

/// Reads one frame. The length is checked before the body buffer is allocated.
async fn read_frame(reader: &mut OwnedReadHalf) -> Result<Frame, BridgeError> {
    let mut header = [0_u8; 4];
    reader
        .read_exact(&mut header)
        .await
        .map_err(|_| BridgeError::Closed)?;
    let length = u32::from_be_bytes(header) as usize;
    if length == 0 || length > MAX_FRAME_BYTES {
        return Err(FrameError::BadLength(length).into());
    }
    let mut body = Zeroizing::new(vec![0_u8; length]);
    timeout(FRAME_BODY_TIMEOUT, reader.read_exact(&mut body))
        .await
        .map_err(|_| BridgeError::Timeout)?
        .map_err(|_| BridgeError::Closed)?;
    Ok(wire::decode(&body)?)
}

/// Writes queued frames until cancelled, a write fails, or every handle is gone. Ends by
/// cancelling the connection so the reader stops too.
async fn write_loop(
    mut writer: OwnedWriteHalf,
    mut outbound: mpsc::Receiver<Outbound>,
    lifecycle: Arc<ConnectionLifecycle>,
) {
    loop {
        let out = tokio::select! {
            () = lifecycle.cancel.cancelled() => break,
            out = outbound.recv() => match out {
                Some(out) => out,
                None => break,
            },
        };
        let result = tokio::select! {
            () = lifecycle.cancel.cancelled() => Err(BridgeError::Closed),
            written = timeout(REQUEST_TIMEOUT, writer.write_all(&out.bytes)) => match written {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(BridgeError::Io(error)),
                Err(_) => Err(BridgeError::Timeout),
            },
        };
        let failed = result.is_err();
        if failed {
            lifecycle.close();
        }
        let _ = out.done.send(result);
        if failed {
            break;
        }
    }
    lifecycle.close();
    let _ = writer.shutdown().await;
}

/// Reads frames until cancelled, the peer closes, or the bridge breaks the protocol. Ends by
/// cancelling the connection and telling the receiver the connection closed.
async fn read_loop(
    mut reader: OwnedReadHalf,
    inbound: mpsc::Sender<BridgeInbound>,
    outbound: mpsc::Sender<Outbound>,
    tracking: Arc<Mutex<Tracking>>,
    lifecycle: Arc<ConnectionLifecycle>,
) {
    loop {
        let frame = tokio::select! {
            () = lifecycle.cancel.cancelled() => break,
            frame = read_frame(&mut reader) => frame,
        };
        let frame = match frame {
            Ok(frame) => frame,
            Err(BridgeError::Frame(FrameError::Unsupported { id })) => {
                // Unknown type: reply `unsupported` and keep the connection.
                let reply = unsupported_reply(id);
                if send_now(&outbound, reply).await.is_err() {
                    break;
                }
                continue;
            }
            Err(_) => break,
        };
        match inbound_item(frame, &tracking) {
            Step::Deliver(item) => {
                let delivered = tokio::select! {
                    () = lifecycle.cancel.cancelled() => false,
                    sent = inbound.send(item) => sent.is_ok(),
                };
                if !delivered {
                    break;
                }
            }
            Step::Skip => {}
            Step::Violation => break,
        }
    }
    lifecycle.close();
    let _ = inbound.try_send(BridgeInbound::Closed);
    if let Ok(mut tracking) = tracking.lock() {
        tracking.logouts.clear();
    }
}

/// What one post-handshake frame does to the connection.
enum Step {
    Deliver(BridgeInbound),
    /// Nothing to deliver; the connection continues.
    Skip,
    /// A frame the protocol forbids here; the caller closes the connection.
    Violation,
}

fn inbound_item(frame: Frame, tracking: &Mutex<Tracking>) -> Step {
    let reply_to = frame.reply_to;
    match frame.body {
        Body::Event(event) => {
            let Ok(mut tracking) = tracking.lock() else {
                return Step::Violation;
            };
            if tracking.delivered.len() >= MAX_QUEUED_CALLBACKS {
                return Step::Violation;
            }
            // A regression or duplicate ends the session; the supervisor reconnects from the
            // persisted cursor, so the bridge redelivers in order.
            if tracking.last_seq.is_some_and(|last| event.seq <= last) {
                return Step::Violation;
            }
            tracking.last_seq = Some(event.seq);
            tracking.delivered.insert(event.seq, frame.id);
            Step::Deliver(BridgeInbound::Event(event))
        }
        Body::LoginStep(step) => Step::Deliver(BridgeInbound::LoginStep(step)),
        Body::AccountState(state) => {
            if let (ConnectorAccountState::LoggedOut, Some(to)) = (state.state, reply_to) {
                resolve_logout(tracking, to, Some(&state), Ok(()));
            }
            Step::Deliver(BridgeInbound::Account(state))
        }
        Body::SendResult(result) => Step::Deliver(BridgeInbound::SendResult(result)),
        Body::MediaChunk(chunk) => Step::Deliver(BridgeInbound::MediaChunk(MediaChunkInbound {
            fetch_id: chunk.fetch_id,
            offset: chunk.offset,
            data_base64: Zeroizing::new(chunk.data_base64),
            last: chunk.last,
        })),
        Body::MediaError(error) => Step::Deliver(BridgeInbound::MediaError(error)),
        Body::Error(error) => {
            if let Some(to) = reply_to {
                resolve_logout(
                    tracking,
                    to,
                    None,
                    Err(BridgeError::LogoutRefused(error.code.clone())),
                );
            }
            tracing::warn!(code = %error.code, "bridge reported an error");
            Step::Skip
        }
        _ => Step::Violation,
    }
}

/// Completes the logout waiting on `request`, if there is one. Other replies pass through.
fn resolve_logout(
    tracking: &Mutex<Tracking>,
    request: Uuid,
    state: Option<&wire::AccountState>,
    result: Result<(), BridgeError>,
) {
    let waiter = tracking
        .lock()
        .ok()
        .and_then(|mut tracking| tracking.logouts.remove(&request));
    if let Some(waiter) = waiter {
        let result = match state {
            Some(state)
                if state.network != waiter.network || state.account_id != waiter.account_id =>
            {
                Err(BridgeError::Protocol(
                    "logout confirmation identity mismatch",
                ))
            }
            _ => result,
        };
        let _ = waiter.sender.send(result);
    }
}

fn unsupported_reply(reply_to: Uuid) -> Frame {
    Frame {
        id: Uuid::new_v4(),
        reply_to: Some(reply_to),
        body: Body::Error(wire::ErrorBody {
            code: "unsupported".into(),
            message: String::new(),
        }),
    }
}

async fn send_now(outbound: &mpsc::Sender<Outbound>, frame: Frame) -> Result<(), BridgeError> {
    let bytes = wire::encode(&frame)?;
    let (done, done_rx) = oneshot::channel();
    timeout(REQUEST_TIMEOUT, outbound.send(Outbound { bytes, done }))
        .await
        .map_err(|_| BridgeError::Timeout)?
        .map_err(|_| BridgeError::Closed)?;
    timeout(REQUEST_TIMEOUT, done_rx)
        .await
        .map_err(|_| BridgeError::Timeout)?
        .map_err(|_| BridgeError::Closed)?
}

impl BridgeHandle {
    /// Local task liveness only; it is not a probe of the remote peer.
    pub(crate) fn is_live(&self) -> bool {
        !self.tasks.lifecycle.cancel.is_cancelled()
    }

    /// Orders key retirement against all socket close transitions.
    pub(crate) fn retire_if_live(
        &self,
        unlink: impl FnOnce() -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        self.tasks.lifecycle.retire(unlink)
    }

    async fn send(&self, body: Body) -> Result<(), BridgeError> {
        send_now(
            &self.outbound,
            Frame {
                id: Uuid::new_v4(),
                reply_to: None,
                body,
            },
        )
        .await
    }

    /// Stops both tasks and waits for them to finish. Closes the stream once both halves are
    /// dropped. Safe to call more than once.
    pub async fn close(&self) {
        self.tasks.lifecycle.close();
        let joins = self
            .tasks
            .joins
            .lock()
            .ok()
            .and_then(|mut joins| joins.take())
            .unwrap_or_default();
        for join in joins {
            let _ = join.await;
        }
    }

    /// Acknowledges one delivered event. Acking a seq already acknowledged is a no-op.
    pub async fn ack(&self, seq: u64) -> Result<(), BridgeError> {
        let reply_to = {
            let tracking = self.tracking.lock().map_err(|_| BridgeError::Closed)?;
            match tracking.delivered.get(&seq) {
                Some(id) => *id,
                None if seq <= tracking.acked_through => return Ok(()),
                None => return Err(BridgeError::UnknownEvent),
            }
        };
        send_now(
            &self.outbound,
            Frame {
                id: Uuid::new_v4(),
                reply_to: Some(reply_to),
                body: Body::Ack(Ack { seq }),
            },
        )
        .await?;
        let mut tracking = self.tracking.lock().map_err(|_| BridgeError::Closed)?;
        tracking.delivered.remove(&seq);
        tracking.acked_through = tracking.acked_through.max(seq);
        Ok(())
    }

    pub async fn login_start(&self, start: LoginStart) -> Result<(), BridgeError> {
        self.send(Body::LoginStart(start)).await
    }

    pub async fn login_input(&self, input: LoginInput) -> Result<(), BridgeError> {
        self.send(Body::LoginInput(input)).await
    }

    pub async fn login_cancel(&self, login_id: Uuid) -> Result<(), BridgeError> {
        self.send(Body::LoginCancel(LoginCancel { login_id })).await
    }

    /// Logs one account out. Returns once the bridge confirms `logged_out` for this frame, fails
    /// with the bridge's error code, or after `LOGOUT_TIMEOUT`.
    pub async fn logout(&self, network: &str, account_id: &str) -> Result<(), BridgeError> {
        let id = Uuid::new_v4();
        let (waiter, confirmed) = oneshot::channel();
        self.tracking
            .lock()
            .map_err(|_| BridgeError::Closed)?
            .logouts
            .insert(
                id,
                LogoutWaiter {
                    network: network.to_owned(),
                    account_id: account_id.to_owned(),
                    sender: waiter,
                },
            );
        let _slot = LogoutSlot {
            tracking: &self.tracking,
            id,
        };
        let frame = Frame {
            id,
            reply_to: None,
            body: Body::Logout(Logout {
                network: network.to_owned(),
                account_id: account_id.to_owned(),
            }),
        };
        match send_now(&self.outbound, frame).await {
            Ok(()) => match timeout(LOGOUT_TIMEOUT, confirmed).await {
                Ok(Ok(result)) => result,
                Ok(Err(_)) => Err(BridgeError::Closed),
                Err(_) => Err(BridgeError::Timeout),
            },
            Err(error) => Err(error),
        }
    }

    pub async fn pause(&self) -> Result<(), BridgeError> {
        self.send(Body::Pause(Empty {})).await
    }

    pub async fn resume(&self) -> Result<(), BridgeError> {
        self.send(Body::Resume(Empty {})).await
    }

    /// Added beyond the seam: one `send` frame. The result arrives as `BridgeInbound::SendResult`.
    pub async fn send_message(&self, send: wire::Send) -> Result<(), BridgeError> {
        self.send(Body::Send(send)).await
    }

    pub async fn send_media_fetch(&self, fetch: wire::MediaFetch) -> Result<(), BridgeError> {
        self.send(Body::MediaFetch(fetch)).await
    }

    pub(crate) fn try_cancel_media(&self, fetch_id: Uuid) {
        let frame = Frame {
            id: Uuid::new_v4(),
            reply_to: None,
            body: Body::MediaCancel(wire::MediaCancel { fetch_id }),
        };
        if let Ok(bytes) = wire::encode(&frame) {
            let (done, _) = oneshot::channel();
            let _ = self.outbound.try_send(Outbound { bytes, done });
        }
    }
}
