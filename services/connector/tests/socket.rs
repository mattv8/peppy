//! Socket client against an in-test peer that speaks the §5.2.1 frames: token lifecycle, peer
//! checks, handshake, oversize frames, ack correlation and the handshake timeout.

use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::PathBuf,
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use peppy_connector::{
    bridge_protocol::{
        AccountState, Body, ErrorBody, Event, EventKind, Frame, Hello, HelloOk, LoginStepFrame,
        MAX_FRAME_BYTES, decode, encode,
    },
    socket::{BOOT_TOKEN_NAME, BridgeEndpoint, BridgeError, BridgeInbound, SOCKET_NAME, connect},
};
use peppy_hosted_api::connectors::{ConnectorAccountState, LoginStep};
use serde_json::json;
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    time::timeout,
};
use uuid::Uuid;
use zeroize::Zeroizing;

const PEER_WAIT: Duration = Duration::from_secs(10);

struct Rig {
    _dir: TempDir,
    socket_dir: PathBuf,
    token_dir: PathBuf,
    uid: u32,
}

impl Rig {
    /// The rig plus the peer's listener, which the test hands to `serve_once`.
    fn new() -> (Self, UnixListener) {
        let dir = TempDir::new().unwrap();
        let socket_dir = dir.path().join("bridge");
        let token_dir = dir.path().join("runtime");
        fs::create_dir(&socket_dir).unwrap();
        fs::create_dir(&token_dir).unwrap();
        let listener = UnixListener::bind(socket_dir.join(SOCKET_NAME)).unwrap();
        let uid = fs::metadata(&socket_dir).unwrap().uid();
        let rig = Self {
            _dir: dir,
            socket_dir,
            token_dir,
            uid,
        };
        (rig, listener)
    }

    fn endpoint(&self) -> BridgeEndpoint {
        BridgeEndpoint {
            socket_dir: self.socket_dir.clone(),
            token_dir: self.token_dir.clone(),
            bridge_uid: self.uid,
        }
    }
}

fn key() -> Zeroizing<[u8; 32]> {
    Zeroizing::new([7_u8; 32])
}

fn token_path(rig: &Rig) -> PathBuf {
    rig.token_dir.join(BOOT_TOKEN_NAME)
}

async fn read_frame(stream: &mut UnixStream) -> Frame {
    let mut header = [0_u8; 4];
    timeout(PEER_WAIT, stream.read_exact(&mut header))
        .await
        .unwrap()
        .unwrap();
    let mut body = vec![0_u8; u32::from_be_bytes(header) as usize];
    timeout(PEER_WAIT, stream.read_exact(&mut body))
        .await
        .unwrap()
        .unwrap();
    decode(&body).unwrap()
}

async fn write_frame(stream: &mut UnixStream, frame: &Frame) {
    stream.write_all(&encode(frame).unwrap()).await.unwrap();
}

fn reply(to: Uuid, body: Body) -> Frame {
    Frame {
        id: Uuid::new_v4(),
        reply_to: Some(to),
        body,
    }
}

fn hello_ok() -> HelloOk {
    HelloOk {
        bridge_version: "test".into(),
        networks: Vec::new(),
    }
}

fn event(seq: u64) -> Event {
    Event {
        seq,
        network: "whatsapp".into(),
        account_id: "acct1".into(),
        kind: EventKind::Conversation,
        payload: json!({}),
    }
}

/// Accepts one connection, reads hello, runs `script` with the hello and the stream, then
/// returns the stream state for assertions.
fn serve_once<F, Fut>(listener: UnixListener, script: F) -> tokio::task::JoinHandle<()>
where
    F: FnOnce(UnixStream, Frame) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send,
{
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let hello = read_frame(&mut stream).await;
        script(stream, hello).await;
    })
}

#[tokio::test]
async fn token_is_written_for_hello_and_removed_after_success() {
    let (rig, listener) = Rig::new();
    let token_dir = rig.token_dir.clone();
    let peer = serve_once(listener, move |mut stream, hello| async move {
        let path = token_dir.join(BOOT_TOKEN_NAME);
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o440, "boot token mode");
        let dir_gid = fs::metadata(&token_dir).unwrap().gid();
        assert_eq!(
            fs::metadata(&path).unwrap().gid(),
            dir_gid,
            "boot token takes the shared group"
        );
        let Body::Hello(Hello { token, .. }) = hello.body.clone() else {
            panic!("first frame is not hello");
        };
        assert_eq!(fs::read_to_string(&path).unwrap(), token);
        let decoded = STANDARD.decode(&token).unwrap();
        assert_eq!(decoded.len(), 32, "token is 32 random bytes");
        write_frame(&mut stream, &reply(hello.id, Body::HelloOk(hello_ok()))).await;
        // Keep the connection open until the client drops it.
        let mut buf = [0_u8; 1];
        let _ = stream.read(&mut buf).await;
    });

    let (_handle, _ok, _rx) = connect(&rig.endpoint(), &key(), None).await.unwrap();

    assert!(
        !token_path(&rig).exists(),
        "token is unlinked after success"
    );
    peer.abort();
}

#[tokio::test]
async fn hello_carries_the_store_key_and_acked_through() {
    let (rig, listener) = Rig::new();
    let peer = serve_once(listener, |mut stream, hello| async move {
        let Body::Hello(body) = hello.body.clone() else {
            panic!("first frame is not hello");
        };
        assert_eq!(STANDARD.decode(&body.store_key).unwrap(), [7_u8; 32]);
        assert_eq!(body.acked_through, Some(41));
        write_frame(&mut stream, &reply(hello.id, Body::HelloOk(hello_ok()))).await;
        let mut buf = [0_u8; 1];
        let _ = stream.read(&mut buf).await;
    });

    let (_handle, _ok, _rx) = connect(&rig.endpoint(), &key(), Some(41)).await.unwrap();
    peer.abort();
}

#[tokio::test]
async fn token_is_removed_after_a_failed_handshake() {
    let (rig, listener) = Rig::new();
    let path = token_path(&rig);
    let peer = serve_once(listener, |stream, _hello| async move {
        drop(stream);
    });

    let result = connect(&rig.endpoint(), &key(), None).await;

    assert!(matches!(result, Err(BridgeError::Closed)), "got {result:?}");
    assert!(!path.exists(), "token is unlinked after a failed attempt");
    peer.await.unwrap();
}

#[tokio::test]
async fn wrong_peer_uid_is_refused_before_any_byte_is_sent() {
    let (rig, listener) = Rig::new();
    let path = token_path(&rig);
    let endpoint = BridgeEndpoint {
        bridge_uid: rig.uid.wrapping_add(1),
        ..rig.endpoint()
    };

    let result = connect(&endpoint, &key(), None).await;

    assert!(
        matches!(
            result,
            Err(BridgeError::SocketRefused | BridgeError::PeerRefused)
        ),
        "got {result:?}"
    );
    assert!(!path.exists(), "token is unlinked after a refused attempt");
    // Nothing was accepted: the listener has no pending connection.
    assert!(
        timeout(Duration::from_millis(100), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn symlinked_socket_is_refused() {
    let (rig, _listener) = Rig::new();
    let other = TempDir::new().unwrap();
    let link_dir = other.path().join("bridge");
    fs::create_dir(&link_dir).unwrap();
    symlink(rig.socket_dir.join(SOCKET_NAME), link_dir.join(SOCKET_NAME)).unwrap();
    let endpoint = BridgeEndpoint {
        socket_dir: link_dir,
        ..rig.endpoint()
    };

    let result = connect(&endpoint, &key(), None).await;

    assert!(
        matches!(result, Err(BridgeError::SocketRefused)),
        "got {result:?}"
    );
}

#[tokio::test]
async fn handshake_timeout_removes_the_token() {
    let (rig, listener) = Rig::new();
    let path = token_path(&rig);
    let peer = serve_once(listener, |stream, _hello| async move {
        // Hold the connection and never answer hello.
        tokio::time::sleep(Duration::from_secs(20)).await;
        drop(stream);
    });

    let result = connect(&rig.endpoint(), &key(), None).await;

    assert!(
        matches!(result, Err(BridgeError::Timeout)),
        "got {result:?}"
    );
    assert!(!path.exists());
    peer.abort();
}

#[tokio::test]
async fn reply_that_does_not_match_hello_is_a_protocol_error() {
    let (rig, listener) = Rig::new();
    let peer = serve_once(listener, |mut stream, _hello| async move {
        write_frame(
            &mut stream,
            &reply(Uuid::new_v4(), Body::HelloOk(hello_ok())),
        )
        .await;
        let mut buf = [0_u8; 1];
        let _ = stream.read(&mut buf).await;
    });

    let result = connect(&rig.endpoint(), &key(), None).await;

    assert!(
        matches!(result, Err(BridgeError::Protocol(_))),
        "got {result:?}"
    );
    peer.abort();
}

#[tokio::test]
async fn oversized_frame_closes_the_connection() {
    let (rig, listener) = Rig::new();
    let peer = serve_once(listener, |mut stream, hello| async move {
        write_frame(&mut stream, &reply(hello.id, Body::HelloOk(hello_ok()))).await;
        let length = u32::try_from(MAX_FRAME_BYTES + 1).unwrap();
        stream.write_all(&length.to_be_bytes()).await.unwrap();
        let mut buf = [0_u8; 1];
        let _ = stream.read(&mut buf).await;
    });

    let (_handle, _ok, mut rx) = connect(&rig.endpoint(), &key(), None).await.unwrap();

    assert_eq!(rx.recv().await, Some(BridgeInbound::Closed));
    peer.abort();
}

#[tokio::test]
async fn zero_length_frame_closes_the_connection() {
    let (rig, listener) = Rig::new();
    let peer = serve_once(listener, |mut stream, hello| async move {
        write_frame(&mut stream, &reply(hello.id, Body::HelloOk(hello_ok()))).await;
        stream.write_all(&0_u32.to_be_bytes()).await.unwrap();
        let mut buf = [0_u8; 1];
        let _ = stream.read(&mut buf).await;
    });

    let (_handle, _ok, mut rx) = connect(&rig.endpoint(), &key(), None).await.unwrap();

    assert_eq!(rx.recv().await, Some(BridgeInbound::Closed));
    peer.abort();
}

#[tokio::test]
async fn forbidden_frame_after_handshake_closes_the_connection() {
    let (rig, listener) = Rig::new();
    let peer = serve_once(listener, |mut stream, hello| async move {
        write_frame(&mut stream, &reply(hello.id, Body::HelloOk(hello_ok()))).await;
        // `ack` is client-to-bridge only.
        write_frame(
            &mut stream,
            &Frame {
                id: Uuid::new_v4(),
                reply_to: None,
                body: Body::Ack(peppy_connector::bridge_protocol::Ack { seq: 1 }),
            },
        )
        .await;
        let mut buf = [0_u8; 1];
        let _ = stream.read(&mut buf).await;
    });

    let (_handle, _ok, mut rx) = connect(&rig.endpoint(), &key(), None).await.unwrap();

    assert_eq!(rx.recv().await, Some(BridgeInbound::Closed));
    peer.abort();
}

#[tokio::test]
async fn events_are_acked_in_any_order_with_their_own_frame_id() {
    let (rig, listener) = Rig::new();
    let peer = serve_once(listener, |mut stream, hello| async move {
        write_frame(&mut stream, &reply(hello.id, Body::HelloOk(hello_ok()))).await;
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        write_frame(
            &mut stream,
            &Frame {
                id: first,
                reply_to: None,
                body: Body::Event(event(1)),
            },
        )
        .await;
        write_frame(
            &mut stream,
            &Frame {
                id: second,
                reply_to: None,
                body: Body::Event(event(2)),
            },
        )
        .await;
        // Two acks must arrive, each replying to its own event frame.
        let ack_two = read_frame(&mut stream).await;
        let ack_one = read_frame(&mut stream).await;
        assert_eq!(ack_two.reply_to, Some(second));
        assert!(matches!(ack_two.body, Body::Ack(ref ack) if ack.seq == 2));
        assert_eq!(ack_one.reply_to, Some(first));
        assert!(matches!(ack_one.body, Body::Ack(ref ack) if ack.seq == 1));
    });

    let (handle, _ok, mut rx) = connect(&rig.endpoint(), &key(), None).await.unwrap();
    assert!(matches!(rx.recv().await, Some(BridgeInbound::Event(ref e)) if e.seq == 1));
    assert!(matches!(rx.recv().await, Some(BridgeInbound::Event(ref e)) if e.seq == 2));

    handle.ack(2).await.unwrap();
    handle.ack(1).await.unwrap();
    // A repeat of an acked seq is a no-op, and a seq never delivered is refused.
    handle.ack(1).await.unwrap();
    assert!(matches!(
        handle.ack(9).await,
        Err(BridgeError::UnknownEvent)
    ));

    timeout(PEER_WAIT, peer).await.unwrap().unwrap();
}

#[tokio::test]
async fn account_login_and_send_frames_reach_the_receiver() {
    let (rig, listener) = Rig::new();
    let login_id = Uuid::new_v4();
    let peer = serve_once(listener, move |mut stream, hello| async move {
        write_frame(&mut stream, &reply(hello.id, Body::HelloOk(hello_ok()))).await;
        write_frame(
            &mut stream,
            &Frame {
                id: Uuid::new_v4(),
                reply_to: None,
                body: Body::AccountState(AccountState {
                    network: "whatsapp".into(),
                    account_id: "acct1".into(),
                    state: ConnectorAccountState::Connected,
                    display_name: Some("Alice".into()),
                }),
            },
        )
        .await;
        write_frame(
            &mut stream,
            &Frame {
                id: Uuid::new_v4(),
                reply_to: None,
                body: Body::LoginStep(LoginStepFrame {
                    login_id,
                    step_seq: 1,
                    step: LoginStep::Wait { message: None },
                }),
            },
        )
        .await;
        let mut buf = [0_u8; 1];
        let _ = stream.read(&mut buf).await;
    });

    let (_handle, _ok, mut rx) = connect(&rig.endpoint(), &key(), None).await.unwrap();

    assert!(
        matches!(rx.recv().await, Some(BridgeInbound::Account(ref a)) if a.account_id == "acct1")
    );
    assert!(
        matches!(rx.recv().await, Some(BridgeInbound::LoginStep(ref s)) if s.login_id == login_id)
    );
    peer.abort();
}

#[tokio::test]
async fn control_frames_are_written_with_their_wire_types() {
    let (rig, listener) = Rig::new();
    let login_id = Uuid::new_v4();
    let peer = serve_once(listener, move |mut stream, hello| async move {
        write_frame(&mut stream, &reply(hello.id, Body::HelloOk(hello_ok()))).await;
        let mut types = Vec::new();
        for _ in 0..5 {
            let frame = read_frame(&mut stream).await;
            types.push(match frame.body {
                Body::LoginCancel(ref body) => {
                    assert_eq!(body.login_id, login_id);
                    "login_cancel"
                }
                Body::Logout(ref body) => {
                    assert_eq!(body.network, "whatsapp");
                    write_frame(
                        &mut stream,
                        &reply(
                            frame.id,
                            Body::AccountState(account_state(ConnectorAccountState::LoggedOut)),
                        ),
                    )
                    .await;
                    "logout"
                }
                Body::Pause(_) => "pause",
                Body::Resume(_) => "resume",
                Body::Send(_) => "send",
                _ => "other",
            });
        }
        assert_eq!(types, ["login_cancel", "logout", "pause", "resume", "send"]);
    });

    let (handle, _ok, _rx) = connect(&rig.endpoint(), &key(), None).await.unwrap();
    handle.login_cancel(login_id).await.unwrap();
    handle.logout("whatsapp", "acct1").await.unwrap();
    handle.pause().await.unwrap();
    handle.resume().await.unwrap();
    handle
        .send_message(peppy_connector::bridge_protocol::Send {
            request_id: Uuid::new_v4(),
            network: "whatsapp".into(),
            account_id: "acct1".into(),
            conversation_ref: "chat1".into(),
            text: "hi".into(),
            reply_to_ref: None,
        })
        .await
        .unwrap();

    timeout(PEER_WAIT, peer).await.unwrap().unwrap();
}

fn account_state(state: ConnectorAccountState) -> AccountState {
    AccountState {
        network: "whatsapp".into(),
        account_id: "acct1".into(),
        state,
        display_name: None,
    }
}

/// Reads until the peer closes the stream. Any frame before that is a failure.
async fn expect_closed(stream: &mut UnixStream) {
    let mut buf = [0_u8; 1];
    let read = timeout(PEER_WAIT, stream.read(&mut buf))
        .await
        .expect("bridge did not close the stream");
    assert!(
        matches!(read, Ok(0) | Err(_)),
        "expected close, got {read:?}"
    );
}

#[tokio::test]
async fn logout_resolves_on_the_logged_out_confirmation() {
    let (rig, listener) = Rig::new();
    let peer = serve_once(listener, |mut stream, hello| async move {
        write_frame(&mut stream, &reply(hello.id, Body::HelloOk(hello_ok()))).await;
        let logout = read_frame(&mut stream).await;
        assert!(matches!(logout.body, Body::Logout(_)));
        // A state that is not logged_out does not confirm; keep waiting.
        let connected = account_state(ConnectorAccountState::Connected);
        write_frame(
            &mut stream,
            &reply(logout.id, Body::AccountState(connected)),
        )
        .await;
        write_frame(
            &mut stream,
            &reply(
                logout.id,
                Body::AccountState(account_state(ConnectorAccountState::LoggedOut)),
            ),
        )
        .await;
        let mut buf = [0_u8; 1];
        let _ = stream.read(&mut buf).await;
    });

    let (handle, _ok, _rx) = connect(&rig.endpoint(), &key(), None).await.unwrap();
    handle.logout("whatsapp", "acct1").await.unwrap();
    peer.abort();
}

#[tokio::test]
async fn logout_rejects_correlated_confirmation_for_another_identity() {
    for (network, account_id) in [("signal", "acct1"), ("whatsapp", "other")] {
        let (rig, listener) = Rig::new();
        let peer = serve_once(listener, move |mut stream, hello| async move {
            write_frame(&mut stream, &reply(hello.id, Body::HelloOk(hello_ok()))).await;
            let logout = read_frame(&mut stream).await;
            let mut state = account_state(ConnectorAccountState::LoggedOut);
            state.network = network.into();
            state.account_id = account_id.into();
            write_frame(&mut stream, &reply(logout.id, Body::AccountState(state))).await;
            let mut buf = [0_u8; 1];
            let _ = stream.read(&mut buf).await;
        });
        let (handle, _ok, _rx) = connect(&rig.endpoint(), &key(), None).await.unwrap();
        assert!(matches!(
            handle.logout("whatsapp", "acct1").await,
            Err(BridgeError::Protocol(
                "logout confirmation identity mismatch"
            ))
        ));
        peer.abort();
    }
}

#[tokio::test]
async fn logout_fails_with_the_bridge_error_code() {
    let (rig, listener) = Rig::new();
    let peer = serve_once(listener, |mut stream, hello| async move {
        write_frame(&mut stream, &reply(hello.id, Body::HelloOk(hello_ok()))).await;
        let logout = read_frame(&mut stream).await;
        let refused = ErrorBody {
            code: "logout_failed".into(),
            message: "store busy".into(),
        };
        write_frame(&mut stream, &reply(logout.id, Body::Error(refused))).await;
        let mut buf = [0_u8; 1];
        let _ = stream.read(&mut buf).await;
    });

    let (handle, _ok, _rx) = connect(&rig.endpoint(), &key(), None).await.unwrap();
    let result = handle.logout("whatsapp", "acct1").await;
    assert!(
        matches!(result, Err(BridgeError::LogoutRefused(ref code)) if code == "logout_failed"),
        "got {result:?}"
    );
    peer.abort();
}

#[tokio::test(start_paused = true)]
async fn logout_times_out_when_the_bridge_never_confirms() {
    let (rig, listener) = Rig::new();
    let peer = serve_once(listener, |mut stream, hello| async move {
        write_frame(&mut stream, &reply(hello.id, Body::HelloOk(hello_ok()))).await;
        let logout = read_frame(&mut stream).await;
        assert!(matches!(logout.body, Body::Logout(_)));
        let mut buf = [0_u8; 1];
        let _ = stream.read(&mut buf).await;
    });

    let (handle, _ok, _rx) = connect(&rig.endpoint(), &key(), None).await.unwrap();
    let result = handle.logout("whatsapp", "acct1").await;
    assert!(
        matches!(result, Err(BridgeError::Timeout)),
        "got {result:?}"
    );
    peer.abort();
}

#[tokio::test]
async fn close_cancels_both_tasks_and_closes_the_stream() {
    let (rig, listener) = Rig::new();
    let peer = serve_once(listener, |mut stream, hello| async move {
        write_frame(&mut stream, &reply(hello.id, Body::HelloOk(hello_ok()))).await;
        // Nothing is sent after hello: the close must reach the peer as EOF.
        expect_closed(&mut stream).await;
    });

    let (handle, _ok, _rx) = connect(&rig.endpoint(), &key(), None).await.unwrap();
    timeout(PEER_WAIT, handle.close()).await.unwrap();
    timeout(PEER_WAIT, peer).await.unwrap().unwrap();
}

fn event_frame(seq: u64) -> Frame {
    Frame {
        id: Uuid::new_v4(),
        reply_to: None,
        body: Body::Event(event(seq)),
    }
}

#[tokio::test]
async fn event_seq_regression_closes_the_session() {
    let (rig, listener) = Rig::new();
    let peer = serve_once(listener, |mut stream, hello| async move {
        write_frame(&mut stream, &reply(hello.id, Body::HelloOk(hello_ok()))).await;
        write_frame(&mut stream, &event_frame(5)).await;
        write_frame(&mut stream, &event_frame(4)).await;
        expect_closed(&mut stream).await;
    });

    let (_handle, _ok, mut rx) = connect(&rig.endpoint(), &key(), None).await.unwrap();

    assert!(matches!(rx.recv().await, Some(BridgeInbound::Event(ref e)) if e.seq == 5));
    assert!(
        matches!(rx.recv().await, Some(BridgeInbound::Closed)),
        "a regressed seq must end the session, not reach the sink"
    );
    peer.await.unwrap();
}

#[tokio::test]
async fn duplicate_event_seq_closes_the_session() {
    let (rig, listener) = Rig::new();
    let peer = serve_once(listener, |mut stream, hello| async move {
        write_frame(&mut stream, &reply(hello.id, Body::HelloOk(hello_ok()))).await;
        write_frame(&mut stream, &event_frame(5)).await;
        write_frame(&mut stream, &event_frame(5)).await;
        expect_closed(&mut stream).await;
    });

    let (_handle, _ok, mut rx) = connect(&rig.endpoint(), &key(), None).await.unwrap();

    assert!(matches!(rx.recv().await, Some(BridgeInbound::Event(ref e)) if e.seq == 5));
    assert!(matches!(rx.recv().await, Some(BridgeInbound::Closed)));
    peer.await.unwrap();
}
