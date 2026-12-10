//! Worker-level bridge supervisor against an in-test fake Go peer that speaks the §5.2.1 frames:
//! store key lifecycle, reconnect, inbound dispatch and acks, the login relay, send correlation,
//! pause re-application and revocation.

use std::{
    collections::VecDeque,
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use peppy_connector::{
    bridge::{BridgeOpError, BridgeSupervisor, Disposition, InboundSink},
    bridge_protocol::{
        self as wire, AccountState, Body, Event, EventKind, Frame, Hello, HelloOk, LoginStart,
        LoginStepFrame, NetworkDescriptor, SendOutcome, SendResult, decode, encode,
    },
    socket::{BridgeEndpoint, BridgeError, SOCKET_NAME},
};
use peppy_hosted_api::connectors::{ConnectorAccountState, LoginStep};
use serde_json::json;
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    task::JoinHandle,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const PEER_WAIT: Duration = Duration::from_secs(10);
const QUIET: Duration = Duration::from_millis(300);

struct Rig {
    _dir: TempDir,
    socket_dir: PathBuf,
    token_dir: PathBuf,
    store_key: PathBuf,
    uid: u32,
    listener: UnixListener,
}

impl Rig {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let socket_dir = dir.path().join("bridge");
        let token_dir = dir.path().join("runtime");
        fs::create_dir(&socket_dir).unwrap();
        fs::create_dir(&token_dir).unwrap();
        let listener = UnixListener::bind(socket_dir.join(SOCKET_NAME)).unwrap();
        let uid = fs::metadata(&socket_dir).unwrap().uid();
        let store_key = dir.path().join("bridge-store.key");
        Self {
            _dir: dir,
            socket_dir,
            token_dir,
            store_key,
            uid,
            listener,
        }
    }

    fn supervisor(&self) -> Arc<BridgeSupervisor> {
        let endpoint = BridgeEndpoint {
            socket_dir: self.socket_dir.clone(),
            token_dir: self.token_dir.clone(),
            bridge_uid: self.uid,
        };
        BridgeSupervisor::new(endpoint, self.store_key.clone())
    }
}

#[derive(Default)]
struct Sink {
    script: Mutex<VecDeque<Disposition>>,
    seen: Mutex<Vec<u64>>,
    accounts: Mutex<Vec<AccountState>>,
    cursor: Mutex<Option<u64>>,
}

impl Sink {
    fn scripted(script: impl IntoIterator<Item = Disposition>) -> Self {
        Self {
            script: Mutex::new(script.into_iter().collect()),
            ..Self::default()
        }
    }
}

impl InboundSink for Sink {
    fn acked_through(&self) -> Option<u64> {
        *self.cursor.lock().unwrap()
    }

    fn event(&self, event: &Event) -> Disposition {
        self.seen.lock().unwrap().push(event.seq);
        let disposition = self
            .script
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Disposition::Ack);
        if disposition == Disposition::Ack {
            *self.cursor.lock().unwrap() = Some(event.seq);
        }
        disposition
    }

    fn account(&self, state: &AccountState) {
        self.accounts.lock().unwrap().push(state.clone());
    }
}

fn start(bridge: &Arc<BridgeSupervisor>) -> (CancellationToken, JoinHandle<()>) {
    let shutdown = CancellationToken::new();
    let task = tokio::spawn(Arc::clone(bridge).run(shutdown.clone()));
    (shutdown, task)
}

async fn stop(shutdown: CancellationToken, task: JoinHandle<()>) {
    shutdown.cancel();
    timeout(PEER_WAIT, task).await.unwrap().unwrap();
}

/// Accepts one connection, answers `hello` with `hello_ok`, and returns the stream and the hello.
async fn accept_hello(
    listener: &UnixListener,
    networks: Vec<NetworkDescriptor>,
) -> (UnixStream, Hello) {
    let (mut stream, _) = timeout(PEER_WAIT, listener.accept())
        .await
        .unwrap()
        .unwrap();
    let frame = read_frame(&mut stream).await;
    let Body::Hello(hello) = frame.body.clone() else {
        panic!("first frame was not hello");
    };
    let ok = reply(
        frame.id,
        Body::HelloOk(HelloOk {
            bridge_version: "test".into(),
            networks,
        }),
    );
    write_frame(&mut stream, &ok).await;
    (stream, hello)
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

async fn expect_silence(stream: &mut UnixStream) {
    assert!(
        timeout(QUIET, read_frame(stream)).await.is_err(),
        "peer received a frame it should not have"
    );
}

fn reply(to: Uuid, body: Body) -> Frame {
    Frame {
        id: Uuid::new_v4(),
        reply_to: Some(to),
        body,
    }
}

fn event_frame(seq: u64) -> Frame {
    Frame {
        id: Uuid::new_v4(),
        reply_to: None,
        body: Body::Event(Event {
            seq,
            network: "whatsapp".into(),
            account_id: "acct1".into(),
            kind: EventKind::Conversation,
            payload: json!({}),
        }),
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

fn unsolicited(body: Body) -> Frame {
    Frame {
        id: Uuid::new_v4(),
        reply_to: None,
        body,
    }
}

async fn wait_connected(bridge: &BridgeSupervisor) {
    timeout(PEER_WAIT, async {
        while !bridge.connected() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("bridge never connected");
}

#[tokio::test]
async fn media_fetch_reassembles_contiguous_chunks() {
    let rig = Rig::new();
    let bridge = rig.supervisor();
    let (shutdown, task) = start(&bridge);
    let (mut peer, _) = accept_hello(&rig.listener, whatsapp()).await;
    wait_connected(&bridge).await;
    let fetcher = Arc::clone(&bridge);
    let fetch =
        tokio::spawn(async move { fetcher.fetch_media("whatsapp", "acct1", "media", 8).await });
    let Body::MediaFetch(request) = read_frame(&mut peer).await.body else {
        panic!("expected media_fetch");
    };
    for (offset, data, last) in [(0, "aGk=", false), (2, "IQ==", true)] {
        write_frame(
            &mut peer,
            &unsolicited(Body::MediaChunk(
                peppy_connector::bridge_protocol::MediaChunk {
                    fetch_id: request.fetch_id,
                    offset,
                    data_base64: data.into(),
                    last,
                },
            )),
        )
        .await;
    }
    assert_eq!(&*fetch.await.unwrap().unwrap(), b"hi!");
    stop(shutdown, task).await;
}

#[tokio::test]
async fn media_fetch_accepts_maximum_sized_burst() {
    let rig = Rig::new();
    let bridge = rig.supervisor();
    let (shutdown, task) = start(&bridge);
    let (mut peer, _) = accept_hello(&rig.listener, whatsapp()).await;
    wait_connected(&bridge).await;
    let fetcher = Arc::clone(&bridge);
    let fetch = tokio::spawn(async move {
        fetcher
            .fetch_media("whatsapp", "acct1", "media", 32 * 1024 * 1024)
            .await
    });
    let Body::MediaFetch(request) = read_frame(&mut peer).await.body else {
        panic!("expected fetch");
    };
    let data = STANDARD.encode(vec![42_u8; wire::MEDIA_CHUNK_MAX_BYTES]);
    for i in 0..64 {
        write_frame(
            &mut peer,
            &unsolicited(Body::MediaChunk(wire::MediaChunk {
                fetch_id: request.fetch_id,
                offset: i * wire::MEDIA_CHUNK_MAX_BYTES as u64,
                data_base64: data.clone(),
                last: i == 63,
            })),
        )
        .await;
    }
    let result = fetch.await.unwrap().unwrap();
    assert_eq!(result.len(), 32 * 1024 * 1024);
    assert!(result.iter().all(|byte| *byte == 42));
    stop(shutdown, task).await;
}

#[tokio::test]
async fn media_fetch_rejects_invalid_limits_without_sending() {
    let rig = Rig::new();
    let bridge = rig.supervisor();
    let (shutdown, task) = start(&bridge);
    let (mut peer, _) = accept_hello(&rig.listener, whatsapp()).await;
    wait_connected(&bridge).await;
    for limit in [0, 32 * 1024 * 1024 + 1] {
        assert!(matches!(
            bridge
                .fetch_media("whatsapp", "acct1", "media", limit)
                .await,
            Err(peppy_connector::bridge::MediaFetchError::TooLarge)
        ));
    }
    expect_silence(&mut peer).await;
    stop(shutdown, task).await;
}

#[tokio::test]
async fn media_fetch_rejects_offset_gap_and_cancels() {
    let rig = Rig::new();
    let bridge = rig.supervisor();
    let (shutdown, task) = start(&bridge);
    let (mut peer, _) = accept_hello(&rig.listener, whatsapp()).await;
    wait_connected(&bridge).await;
    let fetcher = Arc::clone(&bridge);
    let fetch =
        tokio::spawn(async move { fetcher.fetch_media("whatsapp", "acct1", "media", 8).await });
    let Body::MediaFetch(request) = read_frame(&mut peer).await.body else {
        panic!("expected media_fetch");
    };
    write_frame(
        &mut peer,
        &unsolicited(Body::MediaChunk(
            peppy_connector::bridge_protocol::MediaChunk {
                fetch_id: request.fetch_id,
                offset: 1,
                data_base64: "YQ==".into(),
                last: true,
            },
        )),
    )
    .await;
    assert!(matches!(
        fetch.await.unwrap(),
        Err(peppy_connector::bridge::MediaFetchError::Protocol)
    ));
    let Body::MediaCancel(cancel) = read_frame(&mut peer).await.body else {
        panic!("expected media_cancel");
    };
    assert_eq!(cancel.fetch_id, request.fetch_id);
    stop(shutdown, task).await;
}

#[tokio::test]
async fn media_fetch_over_limit_cancels() {
    let rig = Rig::new();
    let bridge = rig.supervisor();
    let (shutdown, task) = start(&bridge);
    let (mut peer, _) = accept_hello(&rig.listener, whatsapp()).await;
    wait_connected(&bridge).await;
    let fetcher = Arc::clone(&bridge);
    let fetch =
        tokio::spawn(async move { fetcher.fetch_media("whatsapp", "acct1", "media", 1).await });
    let Body::MediaFetch(request) = read_frame(&mut peer).await.body else {
        panic!("expected fetch")
    };
    write_frame(
        &mut peer,
        &unsolicited(Body::MediaChunk(
            peppy_connector::bridge_protocol::MediaChunk {
                fetch_id: request.fetch_id,
                offset: 0,
                data_base64: "aGk=".into(),
                last: true,
            },
        )),
    )
    .await;
    assert!(matches!(
        fetch.await.unwrap(),
        Err(peppy_connector::bridge::MediaFetchError::TooLarge)
    ));
    assert!(
        matches!(read_frame(&mut peer).await.body, Body::MediaCancel(cancel) if cancel.fetch_id == request.fetch_id)
    );
    stop(shutdown, task).await;
}

#[tokio::test]
async fn media_fetch_reports_bridge_error() {
    let rig = Rig::new();
    let bridge = rig.supervisor();
    let (shutdown, task) = start(&bridge);
    let (mut peer, _) = accept_hello(&rig.listener, whatsapp()).await;
    wait_connected(&bridge).await;
    let fetcher = Arc::clone(&bridge);
    let fetch =
        tokio::spawn(async move { fetcher.fetch_media("whatsapp", "acct1", "media", 8).await });
    let Body::MediaFetch(request) = read_frame(&mut peer).await.body else {
        panic!("expected fetch")
    };
    write_frame(
        &mut peer,
        &unsolicited(Body::MediaError(
            peppy_connector::bridge_protocol::MediaError {
                fetch_id: request.fetch_id,
                code: "not_found".into(),
            },
        )),
    )
    .await;
    assert!(
        matches!(fetch.await.unwrap(), Err(peppy_connector::bridge::MediaFetchError::Bridge(code)) if code == "not_found")
    );
    stop(shutdown, task).await;
}

#[tokio::test]
async fn media_fetch_reports_disconnect() {
    let rig = Rig::new();
    let bridge = rig.supervisor();
    let (shutdown, task) = start(&bridge);
    let (mut peer, _) = accept_hello(&rig.listener, whatsapp()).await;
    wait_connected(&bridge).await;
    let fetcher = Arc::clone(&bridge);
    let fetch =
        tokio::spawn(async move { fetcher.fetch_media("whatsapp", "acct1", "media", 8).await });
    assert!(matches!(
        read_frame(&mut peer).await.body,
        Body::MediaFetch(_)
    ));
    drop(peer);
    assert!(matches!(
        fetch.await.unwrap(),
        Err(peppy_connector::bridge::MediaFetchError::Unavailable)
    ));
    stop(shutdown, task).await;
}

#[tokio::test]
async fn media_fetch_concurrency_is_bounded() {
    let rig = Rig::new();
    let bridge = rig.supervisor();
    let (shutdown, task) = start(&bridge);
    let (mut peer, _) = accept_hello(&rig.listener, whatsapp()).await;
    wait_connected(&bridge).await;
    let mut fetches = Vec::new();
    for _ in 0..5 {
        let fetcher = Arc::clone(&bridge);
        fetches.push(tokio::spawn(async move {
            fetcher.fetch_media("whatsapp", "acct1", "media", 8).await
        }));
    }
    let mut ids = Vec::new();
    for _ in 0..4 {
        let Body::MediaFetch(request) = read_frame(&mut peer).await.body else {
            panic!("expected fetch")
        };
        ids.push(request.fetch_id);
    }
    expect_silence(&mut peer).await;
    write_frame(
        &mut peer,
        &unsolicited(Body::MediaChunk(
            peppy_connector::bridge_protocol::MediaChunk {
                fetch_id: ids[0],
                offset: 0,
                data_base64: String::new(),
                last: true,
            },
        )),
    )
    .await;
    assert!(matches!(
        read_frame(&mut peer).await.body,
        Body::MediaFetch(_)
    ));
    drop(peer);
    for fetch in fetches {
        let _ = fetch.await;
    }
    stop(shutdown, task).await;
}

#[tokio::test]
async fn unknown_media_frame_does_not_close_session() {
    let rig = Rig::new();
    let bridge = rig.supervisor();
    let (shutdown, task) = start(&bridge);
    let (mut peer, _) = accept_hello(&rig.listener, whatsapp()).await;
    wait_connected(&bridge).await;
    write_frame(
        &mut peer,
        &unsolicited(Body::MediaError(
            peppy_connector::bridge_protocol::MediaError {
                fetch_id: Uuid::new_v4(),
                code: "not_found".into(),
            },
        )),
    )
    .await;
    bridge.set_paused(true).await.unwrap();
    assert!(matches!(read_frame(&mut peer).await.body, Body::Pause(_)));
    stop(shutdown, task).await;
}

#[tokio::test]
async fn media_fetch_idle_timeout_sends_cancel() {
    let rig = Rig::new();
    let bridge = rig.supervisor();
    let (shutdown, task) = start(&bridge);
    let (mut peer, _) = accept_hello(&rig.listener, whatsapp()).await;
    wait_connected(&bridge).await;
    let fetcher = Arc::clone(&bridge);
    let fetch =
        tokio::spawn(async move { fetcher.fetch_media("whatsapp", "acct1", "media", 8).await });
    let Body::MediaFetch(request) = read_frame(&mut peer).await.body else {
        panic!("expected fetch");
    };
    assert!(matches!(
        timeout(Duration::from_secs(35), fetch)
            .await
            .unwrap()
            .unwrap(),
        Err(peppy_connector::bridge::MediaFetchError::Timeout)
    ));
    assert!(
        matches!(read_frame(&mut peer).await.body, Body::MediaCancel(cancel) if cancel.fetch_id == request.fetch_id)
    );
    stop(shutdown, task).await;
}

fn whatsapp() -> Vec<NetworkDescriptor> {
    vec![NetworkDescriptor {
        id: "whatsapp".into(),
        name: "WhatsApp".into(),
        login_flows: Vec::new(),
        send_supported: true,
    }]
}

#[tokio::test]
async fn store_key_is_created_once_and_reused() {
    let rig = Rig::new();
    let bridge = rig.supervisor();
    let (shutdown, task) = start(&bridge);

    let (first, hello1) = accept_hello(&rig.listener, Vec::new()).await;
    let key = fs::read(&rig.store_key).unwrap();
    assert_eq!(key.len(), 32, "store key is 32 bytes");
    assert_eq!(
        fs::metadata(&rig.store_key).unwrap().permissions().mode() & 0o777,
        0o600,
        "store key mode"
    );
    assert_eq!(hello1.store_key, STANDARD.encode(&key));
    drop(first);

    let (_second, hello2) = accept_hello(&rig.listener, Vec::new()).await;
    assert_eq!(
        hello2.store_key, hello1.store_key,
        "the key is reused on reconnect"
    );
    assert_eq!(fs::read(&rig.store_key).unwrap(), key);
    stop(shutdown, task).await;
}

#[tokio::test]
async fn reconnects_after_the_peer_drops_and_caches_the_networks() {
    let rig = Rig::new();
    let bridge = rig.supervisor();
    let (shutdown, task) = start(&bridge);

    let (first, _) = accept_hello(&rig.listener, whatsapp()).await;
    wait_connected(&bridge).await;
    assert_eq!(bridge.networks().await, whatsapp());
    drop(first);

    let (_second, _) = accept_hello(&rig.listener, whatsapp()).await;
    wait_connected(&bridge).await;
    assert_eq!(bridge.networks().await, whatsapp());
    stop(shutdown, task).await;
}

#[tokio::test]
async fn hold_closes_the_session_and_redelivers_after_reconnect() {
    let rig = Rig::new();
    let bridge = rig.supervisor();
    let sink = Arc::new(Sink::scripted([Disposition::Ack, Disposition::Hold]));
    bridge.bind(sink.clone()).await;
    let (shutdown, task) = start(&bridge);

    let (mut first, hello1) = accept_hello(&rig.listener, Vec::new()).await;
    assert_eq!(hello1.acked_through, None);
    let event1 = event_frame(1);
    let event2 = event_frame(2);
    write_frame(&mut first, &event1).await;
    write_frame(&mut first, &event2).await;

    let ack1 = read_frame(&mut first).await;
    assert_eq!(ack1.reply_to, Some(event1.id));
    assert_eq!(ack1.body, Body::Ack(wire::Ack { seq: 1 }));
    // The hold closes the session; the peer never closed it first.
    expect_closed(&mut first).await;
    assert_eq!(*sink.seen.lock().unwrap(), vec![1, 2]);

    let (mut second, hello2) = accept_hello(&rig.listener, Vec::new()).await;
    assert_eq!(hello2.acked_through, Some(1));
    let redelivered2 = event_frame(2);
    write_frame(&mut second, &redelivered2).await;
    write_frame(&mut second, &event_frame(3)).await;
    let ack2 = read_frame(&mut second).await;
    assert_eq!(ack2.reply_to, Some(redelivered2.id));
    assert_eq!(ack2.body, Body::Ack(wire::Ack { seq: 2 }));
    let ack3 = read_frame(&mut second).await;
    assert_eq!(ack3.body, Body::Ack(wire::Ack { seq: 3 }));
    assert_eq!(*sink.seen.lock().unwrap(), vec![1, 2, 2, 3]);
    stop(shutdown, task).await;
}

#[tokio::test]
async fn events_wait_for_a_sink_and_redeliver_once_one_is_bound() {
    let rig = Rig::new();
    let bridge = rig.supervisor();
    let (shutdown, task) = start(&bridge);

    let (mut first, _) = accept_hello(&rig.listener, Vec::new()).await;
    write_frame(&mut first, &event_frame(1)).await;
    expect_closed(&mut first).await;

    let sink = Arc::new(Sink::default());
    bridge.bind(sink.clone()).await;
    let (mut second, hello2) = accept_hello(&rig.listener, Vec::new()).await;
    assert_eq!(hello2.acked_through, None);
    let redelivered = event_frame(1);
    write_frame(&mut second, &redelivered).await;
    let ack = read_frame(&mut second).await;
    assert_eq!(ack.reply_to, Some(redelivered.id));
    assert_eq!(ack.body, Body::Ack(wire::Ack { seq: 1 }));
    assert_eq!(*sink.seen.lock().unwrap(), vec![1]);
    stop(shutdown, task).await;
}

#[tokio::test]
async fn account_states_reach_the_sink() {
    let rig = Rig::new();
    let bridge = rig.supervisor();
    let sink = Arc::new(Sink::default());
    bridge.bind(sink.clone()).await;
    let (shutdown, task) = start(&bridge);

    let (mut stream, _) = accept_hello(&rig.listener, Vec::new()).await;
    let state = AccountState {
        network: "whatsapp".into(),
        account_id: "acct1".into(),
        state: ConnectorAccountState::Connected,
        display_name: Some("Alice".into()),
    };
    write_frame(&mut stream, &unsolicited(Body::AccountState(state.clone()))).await;
    timeout(PEER_WAIT, async {
        while sink.accounts.lock().unwrap().is_empty() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(*sink.accounts.lock().unwrap(), vec![state]);
    stop(shutdown, task).await;
}

#[tokio::test]
async fn login_relay_runs_end_to_end() {
    let rig = Rig::new();
    let bridge = rig.supervisor();
    assert!(matches!(
        bridge.login_start("whatsapp", "qr").await,
        Err(BridgeOpError::Unavailable)
    ));
    let (shutdown, task) = start(&bridge);
    let (mut stream, _) = accept_hello(&rig.listener, whatsapp()).await;
    wait_connected(&bridge).await;

    let login = bridge.login_start("whatsapp", "qr").await.unwrap();
    let Body::LoginStart(LoginStart {
        login_id,
        network,
        flow,
    }) = read_frame(&mut stream).await.body
    else {
        panic!("expected login_start");
    };
    assert_eq!(
        (login_id, network.as_str(), flow.as_str()),
        (login, "whatsapp", "qr")
    );

    let qr = LoginStepFrame {
        login_id: login,
        step_seq: 1,
        step: LoginStep::DisplayQr {
            data: "qr-1".into(),
            expires_at: "2026-12-04T12:00:00Z".into(),
        },
    };
    let done = LoginStepFrame {
        login_id: login,
        step_seq: 2,
        step: LoginStep::Complete {
            account_id: "acct1".into(),
            display_name: "Alice".into(),
        },
    };
    write_frame(&mut stream, &unsolicited(Body::LoginStep(qr))).await;
    write_frame(&mut stream, &unsolicited(Body::LoginStep(done))).await;
    let mut steps = bridge
        .login_steps(login, 0, Duration::from_secs(5))
        .await
        .unwrap();
    if steps.len() == 1 {
        steps.extend(
            bridge
                .login_steps(login, steps[0].step_seq, Duration::from_secs(5))
                .await
                .unwrap(),
        );
    }
    assert_eq!(
        steps.iter().map(|step| step.step_seq).collect::<Vec<_>>(),
        vec![1, 2]
    );

    let second = bridge.login_start("whatsapp", "code").await.unwrap();
    let _ = read_frame(&mut stream).await;
    bridge.login_cancel(second).await.unwrap();
    let Body::LoginCancel(cancel) = read_frame(&mut stream).await.body else {
        panic!("expected login_cancel");
    };
    assert_eq!(cancel.login_id, second);

    let third = bridge.login_start("whatsapp", "input").await.unwrap();
    let _ = read_frame(&mut stream).await;
    let fields = [("code".to_owned(), "123456".to_owned())].into();
    bridge.login_input(third, fields).await.unwrap();
    let Body::LoginInput(input) = read_frame(&mut stream).await.body else {
        panic!("expected login_input");
    };
    assert_eq!(input.login_id, third);
    assert_eq!(input.fields.get("code").map(String::as_str), Some("123456"));

    let caller = Arc::clone(&bridge);
    let logout_call = tokio::spawn(async move { caller.logout("whatsapp", "acct1").await });
    let logout_frame = read_frame(&mut stream).await;
    let Body::Logout(logout) = &logout_frame.body else {
        panic!("expected logout");
    };
    assert_eq!(
        (logout.network.as_str(), logout.account_id.as_str()),
        ("whatsapp", "acct1")
    );
    let confirmed = Frame {
        id: Uuid::new_v4(),
        reply_to: Some(logout_frame.id),
        body: Body::AccountState(AccountState {
            network: "whatsapp".into(),
            account_id: "acct1".into(),
            state: ConnectorAccountState::LoggedOut,
            display_name: None,
        }),
    };
    write_frame(&mut stream, &confirmed).await;
    timeout(PEER_WAIT, logout_call)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    stop(shutdown, task).await;
}

#[tokio::test]
async fn send_waits_for_the_matching_result() {
    let rig = Rig::new();
    let bridge = rig.supervisor();
    let (shutdown, task) = start(&bridge);
    let (mut stream, _) = accept_hello(&rig.listener, whatsapp()).await;
    wait_connected(&bridge).await;
    write_frame(
        &mut stream,
        &unsolicited(Body::MediaError(wire::MediaError {
            fetch_id: Uuid::new_v4(),
            code: "not_found".into(),
        })),
    )
    .await;

    let request_id = Uuid::new_v4();
    let request = wire::Send {
        request_id,
        network: "whatsapp".into(),
        account_id: "acct1".into(),
        conversation_ref: "chat-1".into(),
        text: "hi".into(),
        reply_to_ref: None,
    };
    let caller = Arc::clone(&bridge);
    let pending = tokio::spawn(async move { caller.send(request).await });
    let Body::Send(sent) = read_frame(&mut stream).await.body else {
        panic!("expected send");
    };
    assert_eq!(sent.request_id, request_id);

    let other = SendResult {
        request_id: Uuid::new_v4(),
        outcome: SendOutcome::Failed,
        remote_id: None,
        error_code: Some("other".into()),
    };
    write_frame(&mut stream, &unsolicited(Body::SendResult(other))).await;
    sleep(QUIET).await;
    assert!(
        !pending.is_finished(),
        "an unrelated result resolved the send"
    );

    let result = SendResult {
        request_id,
        outcome: SendOutcome::Sent,
        remote_id: Some("wamid.1".into()),
        error_code: None,
    };
    write_frame(&mut stream, &unsolicited(Body::SendResult(result.clone()))).await;
    let got = timeout(PEER_WAIT, pending).await.unwrap().unwrap().unwrap();
    assert_eq!(got, result);
    stop(shutdown, task).await;
}

#[tokio::test]
async fn set_paused_is_refused_until_written_and_cached_per_connection() {
    let rig = Rig::new();
    let bridge = rig.supervisor();
    // Not connected: refused, and nothing is cached.
    assert!(matches!(
        bridge.set_paused(true).await,
        Err(BridgeOpError::Unavailable)
    ));
    let (shutdown, task) = start(&bridge);

    let (mut first, _) = accept_hello(&rig.listener, Vec::new()).await;
    wait_connected(&bridge).await;
    bridge.set_paused(true).await.unwrap();
    assert!(matches!(read_frame(&mut first).await.body, Body::Pause(_)));
    // Cached on this connection: the repeat writes nothing.
    bridge.set_paused(true).await.unwrap();
    expect_silence(&mut first).await;
    drop(first);

    // A new connection starts uncached, so the same request is written again.
    let (mut second, _) = accept_hello(&rig.listener, Vec::new()).await;
    wait_connected(&bridge).await;
    bridge.set_paused(true).await.unwrap();
    assert!(matches!(read_frame(&mut second).await.body, Body::Pause(_)));
    bridge.set_paused(false).await.unwrap();
    assert!(matches!(
        read_frame(&mut second).await.body,
        Body::Resume(_)
    ));
    stop(shutdown, task).await;
}

#[tokio::test]
async fn forget_store_key_disconnects_and_deletes_the_key() {
    let rig = Rig::new();
    let bridge = rig.supervisor();
    let (shutdown, task) = start(&bridge);

    let (_first, hello1) = accept_hello(&rig.listener, Vec::new()).await;
    wait_connected(&bridge).await;
    bridge.forget_store_key().await.unwrap();
    assert!(!bridge.connected(), "revocation disconnects");
    assert!(!rig.store_key.exists(), "revocation deletes the key");

    let (_second, hello2) = accept_hello(&rig.listener, Vec::new()).await;
    assert_ne!(
        hello2.store_key, hello1.store_key,
        "the next connect creates a new key"
    );
    assert_eq!(
        STANDARD.encode(fs::read(&rig.store_key).unwrap()),
        hello2.store_key
    );
    stop(shutdown, task).await;
}

#[tokio::test]
async fn logout_surfaces_a_bridge_refusal() {
    let rig = Rig::new();
    let bridge = rig.supervisor();
    let (shutdown, task) = start(&bridge);
    let (mut stream, _) = accept_hello(&rig.listener, whatsapp()).await;
    wait_connected(&bridge).await;

    let caller = Arc::clone(&bridge);
    let logout_call = tokio::spawn(async move { caller.logout("whatsapp", "acct1").await });
    let logout_frame = read_frame(&mut stream).await;
    let refused = Frame {
        id: Uuid::new_v4(),
        reply_to: Some(logout_frame.id),
        body: Body::Error(wire::ErrorBody {
            code: "logout_failed".into(),
            message: String::new(),
        }),
    };
    write_frame(&mut stream, &refused).await;
    let result = timeout(PEER_WAIT, logout_call).await.unwrap().unwrap();
    assert!(
        matches!(result, Err(BridgeOpError::Bridge(BridgeError::LogoutRefused(ref code))) if code == "logout_failed"),
        "got {result:?}"
    );
    stop(shutdown, task).await;
}
