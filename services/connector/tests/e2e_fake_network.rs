//! Executor and fake-network end to end. The executor tests drive `executor::send_pass` against a
//! fake Go peer on a real socket, with the real server on `TEST_DATABASE_URL`. The e2e test runs
//! the built Go bridge (`PEPPY_CONNECTOR_BRIDGE_BIN`) under the worker runtime and logs the fake
//! network in; it skips with a message when the variable is unset.

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    str::FromStr,
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};

use peppy_client_core::{
    AttachmentId, Client, ClientConfig, DatabaseKey, Error as PeppyError, KeyProfile,
    VaultCheckHeader,
    networks::payload::{
        NetworkAccountStatus, NetworkAttachmentState, NetworkConversation, NetworkConversationKind,
        NetworkDirection, NetworkMessage, NetworkPlaceholder, NetworkSendOutcome,
        network_conversation_id, network_message_id,
    },
};
use peppy_connector::{
    bridge::{BridgeSupervisor, InboundSink},
    bridge_protocol::{
        Body, Frame, HelloOk, NetworkDescriptor, Send, SendOutcome, SendResult, decode, encode,
    },
    config::WorkerConfig,
    executor::{self, HeldResult, ResultStore},
    runtime::VaultRuntime,
    socket::{BridgeEndpoint, SOCKET_NAME},
};
use peppy_domain::{DeviceId, VaultId};
use peppy_hosted_api::{
    account_access::{AccountAccessLevel, AccountAccessResponse, AccountAccessState},
    connectors::{ConnectorAccountState, ConnectorStatusState},
};
use peppy_server::{
    ServerBuilder,
    api::{
        AccessPolicy, AccessPrincipal, DeviceAccountAccessError, Operation, PolicyFuture,
        create_owner,
    },
    config::Config,
};
use peppy_worker_custody::Custody;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, postgres::PgPoolOptions};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, UnixListener, UnixStream},
    task::JoinHandle,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const PHRASE: &str = "correct horse battery staple";
const NETWORK: &str = "whatsapp";
const FAKE_NETWORK: &str = "fake";
const ACCOUNT: &str = "acct1";
const DATABASE_KEY: [u8; 32] = [7; 32];
const PEER_WAIT: Duration = Duration::from_secs(10);
const CONVERGE: Duration = Duration::from_secs(60);
/// The 1x1 PNG the fake network's `FetchMedia` streams, as the Go fake defines it.
const FAKE_PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

// ---- harness -----------------------------------------------------------------------------------

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn config(root: &Path, api_url: &str) -> WorkerConfig {
    WorkerConfig {
        api_url: api_url.into(),
        public_api_url: "https://enroll.example".into(),
        state_dir: root.join("state"),
        key_file: root.join("storage-key"),
        worker_token_file: root.join("control-token"),
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        socket_dir: root.join("bridge"),
        token_dir: root.join("runtime"),
        bridge_uid: fs::metadata(root).unwrap().uid(),
    }
}

struct Vault {
    id: VaultId,
    profile: KeyProfile,
    header: VaultCheckHeader,
}

fn new_vault() -> Vault {
    let id = VaultId(Uuid::new_v4());
    let profile = KeyProfile::new(id.0, 1).unwrap();
    let root = peppy_crypto::derive_root_key(PHRASE, &profile).unwrap();
    let header = peppy_crypto::create_vault_check_header(&root, profile.clone()).unwrap();
    Vault {
        id,
        profile,
        header,
    }
}

fn private_dir(path: &Path) {
    fs::create_dir_all(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

fn open_client(dir: &Path, name: &str, vault: &Vault, device: DeviceId) -> Client {
    let client = Client::open(
        ClientConfig {
            database_path: dir.join(format!("{name}.sqlite")),
            vault_id: vault.id,
            device_id: device,
        },
        DatabaseKey::new(&DATABASE_KEY).unwrap(),
    )
    .unwrap();
    client
        .unlock(&vault.profile, &vault.header, PHRASE)
        .unwrap();
    client
}

/// Seals the connector's restart material the way a completed enrollment leaves it. The record
/// layout mirrors `runtime.rs`; enrollment itself is covered by the enrollment and service tests.
fn seal_connector(vault: &Vault, config: &WorkerConfig, device: DeviceId, token: &str) {
    private_dir(&config.state_dir);
    let client = open_client(&config.state_dir, "vault", vault, device);
    let cache = client.export_native_key_cache(1).unwrap();
    drop(client);
    let custody = Custody::bootstrap(config.state_dir.join("custody"), &config.key_file).unwrap();
    let record = json!({
        "vault_id": vault.id.0,
        "device_id": device.0,
        "database_key": DATABASE_KEY.to_vec(),
        "device_credential": token,
        "key_cache": cache.native_storage_bytes(),
    });
    custody
        .store(
            "runtime",
            format!("peppy-connector-runtime-v1:{}:{}", vault.id.0, device.0).as_bytes(),
            &serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();
}

/// A connection to a client's database file, opened with the test key.
fn raw(path: &Path) -> Connection {
    let connection = Connection::open(path).unwrap();
    connection
        .execute_batch(&format!(
            "PRAGMA key = \"x'{}'\"; PRAGMA cipher_compatibility = 4;",
            hex(&DATABASE_KEY)
        ))
        .unwrap();
    connection
}

/// The reader's view of one send request: state, refusal and remote id.
fn request_row(db: &Path, request: &str) -> (String, Option<String>, Option<String>) {
    raw(db)
        .query_row(
            "SELECT state,refusal,remote_id FROM network_send_requests WHERE request_id=?",
            [request],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap()
}

fn conversation(account: &str, remote: &str) -> NetworkConversation {
    NetworkConversation {
        conversation_id: network_conversation_id(NETWORK, account, remote),
        network: NETWORK.into(),
        account_id: account.into(),
        remote_ref: remote.into(),
        kind: NetworkConversationKind::Direct,
        title: "Alice".into(),
        participants: Vec::new(),
        ephemeral_timer_s: None,
        updated_at_ms: 1_700_000_000_000,
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

// ---- server ------------------------------------------------------------------------------------

struct Server {
    pool: PgPool,
    url: String,
    _task: JoinHandle<()>,
}

/// Grants full account access to every device, as a community server does.
struct FullAccess;

impl AccessPolicy for FullAccess {
    fn authorize(
        &self,
        _principal: AccessPrincipal,
        _operation: Operation,
    ) -> PolicyFuture<'_, bool> {
        Box::pin(async { true })
    }

    fn device_account_access(
        &self,
        _principal: AccessPrincipal,
    ) -> PolicyFuture<'_, Result<AccountAccessResponse, DeviceAccountAccessError>> {
        Box::pin(async {
            Ok(AccountAccessResponse {
                access: AccountAccessLevel::ReadWrite,
                state: AccountAccessState::Ok,
                reason: None,
                deadline: None,
                manage_url: None,
            })
        })
    }
}

async fn start_server() -> Server {
    start_server_with_storage(false).await
}

/// Starts the server with attachment storage from the test environment when `storage` is set,
/// so an uploaded attachment can become available.
async fn start_server_with_storage(storage: bool) -> Server {
    let database_url =
        std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL: source the test infra env");
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&database_url)
        .await
        .unwrap();
    peppy_server::MIGRATOR.run(&pool).await.unwrap();
    let config = Config {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_url,
        release_identity: "connector-e2e-test".into(),
        s3: if storage {
            Config::from_env().expect("S3 test configuration").s3
        } else {
            None
        },
        public_api_url: None,
        vault_attachment_quota_bytes: 512 * 1024 * 1024,
        trusted_proxy_cidrs: vec![],
        replay_retention: Duration::from_secs(30 * 86_400),
        relay_url: None,
        mcp_worker_url: None,
        mcp_worker_token_file: None,
        connector_worker_url: None,
        connector_worker_token_file: None,
        web_client: None,
        web_live_trusted_origin: None,
    };
    let router = ServerBuilder::community(config, pool.clone())
        .access_policy(Arc::new(FullAccess))
        .build()
        .await
        .unwrap()
        .router();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    Server {
        pool,
        url,
        _task: task,
    }
}

async fn create_vault_owner(server: &Server, vault: &Vault) -> (DeviceId, String) {
    let owner = create_owner(
        &server.pool,
        serde_json::to_value(&vault.profile).unwrap(),
        serde_json::to_vec(&vault.header).unwrap(),
        vault.profile.fingerprint().unwrap(),
        1,
    )
    .await
    .unwrap();
    (DeviceId(owner.device_id), owner.device_token)
}

/// Enrolls a non-owner device with a bearer token, as a completed enrollment would.
async fn enroll_device(server: &Server, vault: &Vault, device: DeviceId) -> String {
    let token: String = (0..3)
        .map(|_| Uuid::new_v4().simple().to_string())
        .collect();
    sqlx::query("INSERT INTO devices(vault_id,device_id,role,public_key,profile_fingerprint,key_epoch) VALUES($1,$2,'device','{}'::jsonb,$3,1)")
        .bind(vault.id.0)
        .bind(device.0)
        .bind(vault.profile.fingerprint().unwrap())
        .execute(&server.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO device_credentials(token_digest,vault_id,device_id) VALUES($1,$2,$3)")
        .bind(Sha256::digest(token.as_bytes()).as_slice())
        .bind(vault.id.0)
        .bind(device.0)
        .execute(&server.pool)
        .await
        .unwrap();
    token
}

/// One sync and upload pass for a device with a bearer token.
async fn round(client: &Client, server: &Server, token: &str) {
    let transport = peppy_gateway_simulator::private_http_transport(&server.url).unwrap();
    peppy_gateway_simulator::sync_http_with_transport_report(client, &transport, token)
        .await
        .unwrap();
    peppy_gateway_simulator::upload_pending_worker_batch_with_transport_retention(
        client, &transport, token, false,
    )
    .await
    .unwrap();
}

// ---- fake Go peer ------------------------------------------------------------------------------

/// How the fake peer answers a send.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Peer {
    /// Every send succeeds with remote id `r-<request id>`.
    Reply,
    /// The first send is received and then the connection is dropped without an answer.
    DropOnFirstSend,
    /// Every send is received and none is answered.
    Silent,
}

/// Accepts connections on the socket, answers `hello`, and records every send it receives.
struct FakePeer {
    sends: Arc<StdMutex<Vec<Send>>>,
    _task: JoinHandle<()>,
}

impl FakePeer {
    fn spawn(listener: UnixListener, mode: Peer) -> Self {
        let sends = Arc::new(StdMutex::new(Vec::new()));
        let recorded = Arc::clone(&sends);
        let task = tokio::spawn(async move {
            let mut dropped = false;
            while let Ok((mut stream, _)) = listener.accept().await {
                let Some(hello) = next_frame(&mut stream).await else {
                    continue;
                };
                let networks = vec![NetworkDescriptor {
                    id: NETWORK.into(),
                    name: "WhatsApp".into(),
                    login_flows: Vec::new(),
                    send_supported: true,
                }];
                let ok = reply(
                    hello.id,
                    Body::HelloOk(HelloOk {
                        bridge_version: "test".into(),
                        networks,
                    }),
                );
                if stream.write_all(&encode(&ok).unwrap()).await.is_err() {
                    continue;
                }
                while let Some(frame) = next_frame(&mut stream).await {
                    let Body::Send(send) = frame.body else {
                        continue;
                    };
                    recorded.lock().unwrap().push(send.clone());
                    if mode == Peer::Silent {
                        continue;
                    }
                    if mode == Peer::DropOnFirstSend && !dropped {
                        dropped = true;
                        break;
                    }
                    let result = reply(
                        frame.id,
                        Body::SendResult(SendResult {
                            request_id: send.request_id,
                            outcome: SendOutcome::Sent,
                            remote_id: Some(format!("r-{}", send.request_id)),
                            error_code: None,
                        }),
                    );
                    if stream.write_all(&encode(&result).unwrap()).await.is_err() {
                        break;
                    }
                }
            }
        });
        Self { sends, _task: task }
    }

    fn sends(&self) -> Vec<Send> {
        self.sends.lock().unwrap().clone()
    }
}

async fn next_frame(stream: &mut UnixStream) -> Option<Frame> {
    let mut header = [0_u8; 4];
    stream.read_exact(&mut header).await.ok()?;
    let mut body = vec![0_u8; u32::from_be_bytes(header) as usize];
    stream.read_exact(&mut body).await.ok()?;
    decode(&body).ok()
}

fn reply(to: Uuid, body: Body) -> Frame {
    Frame {
        id: Uuid::new_v4(),
        reply_to: Some(to),
        body,
    }
}

/// A bridge endpoint in `root` and the listener the fake peer serves on it.
fn bridge_at(root: &Path) -> (BridgeEndpoint, PathBuf, UnixListener) {
    let socket_dir = root.join("bridge");
    let token_dir = root.join("runtime");
    fs::create_dir_all(&socket_dir).unwrap();
    fs::create_dir_all(&token_dir).unwrap();
    let listener = UnixListener::bind(socket_dir.join(SOCKET_NAME)).unwrap();
    let endpoint = BridgeEndpoint {
        socket_dir: socket_dir.clone(),
        token_dir,
        bridge_uid: fs::metadata(&socket_dir).unwrap().uid(),
    };
    (endpoint, root.join("bridge-store.key"), listener)
}

async fn wait_connected(bridge: &BridgeSupervisor) {
    timeout(PEER_WAIT, async {
        while !bridge.connected() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the bridge never connected");
}

// ---- executor ----------------------------------------------------------------------------------

/// A device that produces the network records, and a desktop that registers the connector and
/// queues the sends. Both sides are synced through the real server.
struct Setup {
    _dir: TempDir,
    server: Server,
    reader: Client,
    reader_db: PathBuf,
    owner_token: String,
    connector: Client,
    connector_db: PathBuf,
    connector_token: String,
    conversation: NetworkConversation,
}

async fn setup() -> Setup {
    let server = start_server().await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let dir = TempDir::new().unwrap();
    let reader = open_client(dir.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector_id = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector_id).await;
    let connector_dir = dir.path().join("connector");
    private_dir(&connector_dir);
    let connector = open_client(&connector_dir, "connector", &vault, connector_id);
    reader
        .register_network_connector(connector_id, vec![NETWORK.into()], false)
        .unwrap();
    round(&reader, &server, &owner_token).await;
    round(&connector, &server, &connector_token).await;
    assert!(
        connector
            .publish_network_account_state(
                NETWORK,
                ACCOUNT,
                "Me",
                NetworkAccountStatus::Connected,
                now_ms()
            )
            .unwrap()
    );
    let conversation = conversation(ACCOUNT, "chat");
    assert!(
        connector
            .capture_network_conversation(conversation.clone())
            .unwrap()
    );
    round(&connector, &server, &connector_token).await;
    round(&reader, &server, &owner_token).await;
    let reader_db = dir.path().join("reader.sqlite");
    let connector_db = connector_dir.join("connector.sqlite");
    Setup {
        _dir: dir,
        server,
        reader,
        reader_db,
        owner_token,
        connector,
        connector_db,
        connector_token,
        conversation,
    }
}

impl Setup {
    /// Queues one send from the desktop and delivers it to the connector.
    async fn queue_and_deliver(&self, body: &str) -> String {
        let request = self
            .reader
            .queue_network_send(&self.conversation.conversation_id.to_string(), body, None)
            .unwrap();
        round(&self.reader, &self.server, &self.owner_token).await;
        round(&self.connector, &self.server, &self.connector_token).await;
        request
    }

    /// Uploads the connector's results and syncs them to the desktop.
    async fn deliver_results(&self) {
        round(&self.connector, &self.server, &self.connector_token).await;
        round(&self.reader, &self.server, &self.owner_token).await;
    }
}

#[tokio::test]
async fn each_request_is_attempted_once_and_its_result_reaches_the_desktop() {
    let setup = setup().await;
    let store = TestStore::new(&setup.connector);
    let (endpoint, store_key, listener) = bridge_at(setup._dir.path());
    let peer = FakePeer::spawn(listener, Peer::Reply);
    let bridge = BridgeSupervisor::new(endpoint, store_key);
    let shutdown = CancellationToken::new();
    let bridge_task = tokio::spawn(Arc::clone(&bridge).run(shutdown.clone()));
    wait_connected(&bridge).await;

    let first = setup.queue_and_deliver("one").await;
    let second = setup.queue_and_deliver("two").await;
    assert_eq!(executor::send_pass(&store, &bridge, || true).await, 2);
    assert_eq!(
        executor::send_pass(&store, &bridge, || true).await,
        0,
        "a settled request is never sent again"
    );

    let mut sent: Vec<Uuid> = peer.sends().iter().map(|send| send.request_id).collect();
    sent.sort();
    let mut expected = vec![
        first.parse::<Uuid>().unwrap(),
        second.parse::<Uuid>().unwrap(),
    ];
    expected.sort();
    assert_eq!(sent, expected, "one frame per request");
    setup.deliver_results().await;
    for request in [&first, &second] {
        assert_eq!(
            request_row(&setup.reader_db, request),
            ("sent".to_owned(), None, Some(format!("r-{request}")))
        );
    }
    shutdown.cancel();
    timeout(PEER_WAIT, bridge_task).await.unwrap().unwrap();
}

#[tokio::test]
async fn a_disconnect_after_the_frame_records_unknown_and_never_resends() {
    let setup = setup().await;
    let store = TestStore::new(&setup.connector);
    let (endpoint, store_key, listener) = bridge_at(setup._dir.path());
    let peer = FakePeer::spawn(listener, Peer::DropOnFirstSend);
    let bridge = BridgeSupervisor::new(endpoint, store_key);
    let shutdown = CancellationToken::new();
    let bridge_task = tokio::spawn(Arc::clone(&bridge).run(shutdown.clone()));
    wait_connected(&bridge).await;

    let request = setup.queue_and_deliver("lost").await;
    assert_eq!(executor::send_pass(&store, &bridge, || true).await, 1);
    setup.deliver_results().await;
    assert_eq!(request_row(&setup.reader_db, &request).0, "unknown");

    // After the reconnect the request is settled: no pass sends it again.
    sleep(Duration::from_secs(3)).await;
    executor::send_pass(&store, &bridge, || true).await;
    sleep(Duration::from_millis(300)).await;
    let attempts: Vec<Send> = peer
        .sends()
        .into_iter()
        .filter(|send| send.request_id.to_string() == request)
        .collect();
    assert_eq!(attempts.len(), 1, "the request was sent exactly once");
    shutdown.cancel();
    timeout(PEER_WAIT, bridge_task).await.unwrap().unwrap();
}

#[tokio::test]
async fn a_refused_request_is_not_sent_and_the_desktop_sees_the_refusal() {
    let setup = setup().await;
    let store = TestStore::new(&setup.connector);
    let (endpoint, store_key, listener) = bridge_at(setup._dir.path());
    let peer = FakePeer::spawn(listener, Peer::Reply);
    let bridge = BridgeSupervisor::new(endpoint, store_key);
    let shutdown = CancellationToken::new();
    let bridge_task = tokio::spawn(Arc::clone(&bridge).run(shutdown.clone()));
    wait_connected(&bridge).await;

    let request = setup.queue_and_deliver("refused").await;
    // The connector no longer holds the conversation, so `begin` refuses the request.
    raw(&setup.connector_db)
        .execute(
            "DELETE FROM network_conversations WHERE conversation_id=?",
            [setup.conversation.conversation_id.to_string()],
        )
        .unwrap();
    assert_eq!(executor::send_pass(&store, &bridge, || true).await, 0);
    assert!(peer.sends().is_empty(), "a refused request is never sent");
    setup.deliver_results().await;
    assert_eq!(
        request_row(&setup.reader_db, &request),
        (
            "not_sent".to_owned(),
            Some("conversation_unavailable".to_owned()),
            None
        )
    );
    shutdown.cancel();
    timeout(PEER_WAIT, bridge_task).await.unwrap().unwrap();
}

#[tokio::test]
async fn a_closed_gate_sends_nothing_and_the_request_waits_for_an_open_one() {
    let setup = setup().await;
    let store = TestStore::new(&setup.connector);
    let (endpoint, store_key, listener) = bridge_at(setup._dir.path());
    let peer = FakePeer::spawn(listener, Peer::Reply);
    let bridge = BridgeSupervisor::new(endpoint, store_key);
    let shutdown = CancellationToken::new();
    let bridge_task = tokio::spawn(Arc::clone(&bridge).run(shutdown.clone()));
    wait_connected(&bridge).await;

    let request = setup.queue_and_deliver("held").await;
    assert_eq!(executor::send_pass(&store, &bridge, || false).await, 0);
    assert!(peer.sends().is_empty(), "a closed gate sends nothing");
    assert_eq!(
        raw(&setup.connector_db)
            .query_row(
                "SELECT state FROM network_send_requests WHERE request_id=?",
                [&request],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        "sending"
    );
    assert_eq!(executor::send_pass(&store, &bridge, || true).await, 1);
    assert_eq!(peer.sends().len(), 1);
    shutdown.cancel();
    timeout(PEER_WAIT, bridge_task).await.unwrap().unwrap();
}

#[tokio::test]
async fn a_send_that_times_out_records_unknown_and_frees_its_slot() {
    let setup = setup().await;
    let store = TestStore::new(&setup.connector);
    let (endpoint, store_key, listener) = bridge_at(setup._dir.path());
    let peer = FakePeer::spawn(listener, Peer::Silent);
    let bridge = BridgeSupervisor::new(endpoint, store_key);
    let shutdown = CancellationToken::new();
    let bridge_task = tokio::spawn(Arc::clone(&bridge).run(shutdown.clone()));
    wait_connected(&bridge).await;

    let request = setup.queue_and_deliver("slow").await;
    assert_eq!(
        executor::send_pass_within(&store, &bridge, || true, Duration::from_millis(300)).await,
        1
    );
    setup.deliver_results().await;
    assert_eq!(request_row(&setup.reader_db, &request).0, "unknown");

    // The timed-out send freed its slot: a new send for the same request id is sent and waits for
    // its result, instead of being refused as already in flight.
    let again = Send {
        request_id: request.parse().unwrap(),
        network: NETWORK.into(),
        account_id: ACCOUNT.into(),
        conversation_ref: "chat".into(),
        text: "again".into(),
        reply_to_ref: None,
    };
    assert!(
        timeout(Duration::from_millis(300), bridge.send(again))
            .await
            .is_err(),
        "the frame is sent and waits for a result"
    );
    assert_eq!(peer.sends().len(), 2);
    shutdown.cancel();
    timeout(PEER_WAIT, bridge_task).await.unwrap().unwrap();
}

/// An incoming message in `conversation`, as the connector captures one from the bridge.
fn incoming(conversation: &NetworkConversation, remote: &str, body: &str) -> NetworkMessage {
    NetworkMessage {
        message_id: network_message_id(
            &conversation.network,
            &conversation.account_id,
            &conversation.remote_ref,
            remote,
        ),
        conversation_id: conversation.conversation_id,
        conversation_ref: conversation.remote_ref.clone(),
        network: conversation.network.clone(),
        account_id: conversation.account_id.clone(),
        remote_id: remote.into(),
        request_id: None,
        direction: NetworkDirection::Incoming,
        sender_ref: "alice".into(),
        sender_name: None,
        body: body.into(),
        reply_to_remote_id: None,
        sent_at_ms: now_ms(),
        attachments: Vec::new(),
        placeholder: NetworkPlaceholder::None,
        imported: false,
    }
}

#[tokio::test]
async fn a_reply_is_sent_with_the_quoted_remote_id_and_an_unknown_quote_is_never_sent() {
    let setup = setup().await;
    let store = TestStore::new(&setup.connector);
    let message = incoming(&setup.conversation, "m-1", "question");
    let quoted = message.message_id;
    assert!(setup.connector.capture_network_message(message).unwrap());
    let (endpoint, store_key, listener) = bridge_at(setup._dir.path());
    let peer = FakePeer::spawn(listener, Peer::Reply);
    let bridge = BridgeSupervisor::new(endpoint, store_key);
    let shutdown = CancellationToken::new();
    let bridge_task = tokio::spawn(Arc::clone(&bridge).run(shutdown.clone()));
    wait_connected(&bridge).await;

    let reply = setup
        .reader
        .queue_network_send(
            &setup.conversation.conversation_id.to_string(),
            "answer",
            Some(&quoted.to_string()),
        )
        .unwrap();
    round(&setup.reader, &setup.server, &setup.owner_token).await;
    round(&setup.connector, &setup.server, &setup.connector_token).await;
    assert_eq!(executor::send_pass(&store, &bridge, || true).await, 1);
    let sent = peer.sends();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].reply_to_ref.as_deref(), Some("m-1"));

    let unknown = network_message_id(NETWORK, ACCOUNT, "chat", "m-404");
    let bad = setup
        .reader
        .queue_network_send(
            &setup.conversation.conversation_id.to_string(),
            "orphan",
            Some(&unknown.to_string()),
        )
        .unwrap();
    round(&setup.reader, &setup.server, &setup.owner_token).await;
    round(&setup.connector, &setup.server, &setup.connector_token).await;
    assert_eq!(
        executor::send_pass(&store, &bridge, || true).await,
        0,
        "nothing reaches the bridge for an unresolvable quote"
    );
    assert_eq!(peer.sends().len(), 1, "an unresolvable quote is never sent");
    setup.deliver_results().await;
    assert_eq!(request_row(&setup.reader_db, &reply).0, "sent");
    assert_eq!(request_row(&setup.reader_db, &bad).0, "failed");
    shutdown.cancel();
    timeout(PEER_WAIT, bridge_task).await.unwrap().unwrap();
}

/// Records through the real client and can fail a chosen number of records. It holds results in
/// memory, where the runtime holds them in its state database.
struct TestStore<'a> {
    client: &'a Client,
    fail_records: Cell<usize>,
    ledger: RefCell<Vec<HeldResult>>,
}

impl<'a> TestStore<'a> {
    fn new(client: &'a Client) -> Self {
        Self {
            client,
            fail_records: Cell::new(0),
            ledger: RefCell::new(Vec::new()),
        }
    }

    fn fail_next_records(&self, count: usize) {
        self.fail_records.set(count);
    }
}

impl ResultStore for TestStore<'_> {
    fn client(&self) -> &Client {
        self.client
    }

    fn record(
        &self,
        request_id: &str,
        outcome: NetworkSendOutcome,
        remote_id: Option<&str>,
    ) -> Result<(), PeppyError> {
        if self.fail_records.get() > 0 {
            self.fail_records.set(self.fail_records.get() - 1);
            return Err(PeppyError::NotFound);
        }
        self.client
            .record_network_send_result(request_id, outcome, None, remote_id)
    }

    fn hold(&self, held: &HeldResult) -> bool {
        self.ledger.borrow_mut().push(held.clone());
        true
    }

    fn held(&self) -> Vec<HeldResult> {
        self.ledger.borrow().clone()
    }

    fn release(&self, request_id: &str) {
        self.ledger
            .borrow_mut()
            .retain(|held| held.request_id != request_id);
    }
}

#[tokio::test]
async fn a_result_that_cannot_be_recorded_is_held_and_recorded_later_without_a_resend() {
    let setup = setup().await;
    let store = TestStore::new(&setup.connector);
    let (endpoint, store_key, listener) = bridge_at(setup._dir.path());
    let peer = FakePeer::spawn(listener, Peer::Reply);
    let bridge = BridgeSupervisor::new(endpoint, store_key);
    let shutdown = CancellationToken::new();
    let bridge_task = tokio::spawn(Arc::clone(&bridge).run(shutdown.clone()));
    wait_connected(&bridge).await;

    let request = setup.queue_and_deliver("held").await;
    store.fail_next_records(1);
    assert_eq!(executor::send_pass(&store, &bridge, || true).await, 1);
    assert_eq!(peer.sends().len(), 1);
    assert_eq!(
        store.held().len(),
        1,
        "the bridge outcome is held while recording fails"
    );

    // The next pass records the held outcome and sends nothing again.
    assert_eq!(executor::send_pass(&store, &bridge, || true).await, 0);
    assert!(store.held().is_empty(), "a recorded outcome is cleared");
    assert_eq!(peer.sends().len(), 1, "the bridge sees one send");
    setup.deliver_results().await;
    assert_eq!(
        request_row(&setup.reader_db, &request),
        ("sent".to_owned(), None, Some(format!("r-{request}")))
    );
    shutdown.cancel();
    timeout(PEER_WAIT, bridge_task).await.unwrap().unwrap();
}

// ---- fake Go bridge ----------------------------------------------------------------------------

fn fake_png() -> Vec<u8> {
    STANDARD.decode(FAKE_PNG_BASE64).unwrap()
}

/// Injects one inbound message through the bridge's control hook and checks it was accepted.
/// `attachments` is the control hook's optional array; pass `json!([])` for none.
async fn inject(
    path: &Path,
    account: &str,
    conversation: &str,
    message: &str,
    sender: &str,
    text: &str,
    attachments: serde_json::Value,
) {
    let stream = timeout(PEER_WAIT, async {
        loop {
            if let Ok(stream) = UnixStream::connect(path).await {
                return stream;
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the control socket never opened");
    let line = json!({
        "accountId": account,
        "conversationRef": conversation,
        "messageRef": message,
        "senderRef": sender,
        "text": text,
        "attachments": attachments,
    });
    let mut stream = BufReader::new(stream);
    stream
        .get_mut()
        .write_all(format!("{line}\n").as_bytes())
        .await
        .unwrap();
    let mut reply = String::new();
    timeout(PEER_WAIT, stream.read_line(&mut reply))
        .await
        .expect("the control hook never answered")
        .unwrap();
    assert_eq!(reply.trim_end(), "ok", "the injected message is accepted");
}

/// Kills the bridge process when the test ends.
struct Bridge(Child);

impl Drop for Bridge {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn the_built_fake_bridge_logs_in_under_the_worker_runtime() {
    let Some(bin) = std::env::var_os("PEPPY_CONNECTOR_BRIDGE_BIN") else {
        eprintln!(
            "skipped: PEPPY_CONNECTOR_BRIDGE_BIN is unset; build services/connector/bridge and set it"
        );
        return;
    };
    let server = start_server_with_storage(true).await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let root = TempDir::new().unwrap();
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    reader
        .register_network_connector(connector, vec![FAKE_NETWORK.into()], false)
        .unwrap();
    round(&reader, &server, &owner_token).await;

    let config = config(root.path(), &server.url);
    // The bridge refuses a socket directory that is not mode 0750.
    for dir in [&config.socket_dir, &config.token_dir] {
        fs::create_dir_all(dir).unwrap();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o750)).unwrap();
    }
    let control = root.path().join("fake-control.sock");
    let go_state = root.path().join("bridge-state");
    private_dir(&go_state);
    seal_connector(&vault, &config, connector, &connector_token);
    let uid = fs::metadata(root.path()).unwrap().uid();
    let _go = Bridge(
        Command::new(bin)
            .env("PEPPY_CONNECTOR_SOCKET_DIR", &config.socket_dir)
            .env("PEPPY_CONNECTOR_TOKEN_DIR", &config.token_dir)
            .env("PEPPY_CONNECTOR_PEER_UID", uid.to_string())
            .env("PEPPY_CONNECTOR_STATE_DIR", &go_state)
            .env("PEPPY_CONNECTOR_FAKE_CONTROL", &control)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("the bridge binary starts"),
    );
    let runtime = Arc::new(
        VaultRuntime::open_existing(&config, config.state_dir.clone(), vault.id, connector)
            .unwrap(),
    );
    let bridge = BridgeSupervisor::new(
        BridgeEndpoint {
            socket_dir: config.socket_dir.clone(),
            token_dir: config.token_dir.clone(),
            bridge_uid: uid,
        },
        config.state_dir.join("bridge-store.key"),
    );
    bridge
        .bind(Arc::clone(&runtime) as Arc<dyn InboundSink>)
        .await;
    let shutdown = CancellationToken::new();
    let bridge_task = tokio::spawn(Arc::clone(&bridge).run(shutdown.clone()));
    let run_task = tokio::spawn(Arc::clone(&runtime).run(Arc::clone(&bridge), shutdown.clone()));

    timeout(CONVERGE, async {
        while runtime.status(&bridge).await.state != ConnectorStatusState::Ready {
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("the connector never became ready");

    let login = bridge.login_start(FAKE_NETWORK, "qr").await.unwrap();
    let steps = bridge
        .login_steps(login, 0, Duration::from_secs(5))
        .await
        .unwrap();
    assert!(!steps.is_empty(), "the fake network shows a sign-in step");
    // The fake QR flow completes on any input; the protocol requires at least one field.
    bridge
        .login_input(
            login,
            BTreeMap::from([("confirm".to_owned(), "yes".to_owned())]),
        )
        .await
        .unwrap();
    timeout(CONVERGE, async {
        while !runtime
            .accounts()
            .await
            .iter()
            .any(|account| account.state == ConnectorAccountState::Connected)
        {
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("the fake account never connected");

    // The desktop sees the account once the connector publishes it.
    let reader_db = root.path().join("reader.sqlite");
    timeout(CONVERGE, async {
        loop {
            round(&reader, &server, &owner_token).await;
            let seen: Option<String> = raw(&reader_db)
                .query_row(
                    "SELECT state FROM network_accounts WHERE network=? AND state='connected'",
                    params![FAKE_NETWORK],
                    |row| row.get(0),
                )
                .optional()
                .unwrap();
            if seen.is_some() {
                return;
            }
            sleep(Duration::from_millis(300)).await;
        }
    })
    .await
    .expect("the desktop never saw the connected fake account");

    // Inbound: the fake network receives a message through its control hook, and the desktop
    // sees it after sync.
    let account = runtime
        .accounts()
        .await
        .into_iter()
        .find(|account| account.state == ConnectorAccountState::Connected)
        .expect("a connected fake account")
        .account_id;
    inject(
        &control,
        &account,
        "chat-1",
        "m-1",
        "alice",
        "hello",
        json!([]),
    )
    .await;
    let conversation = network_conversation_id(FAKE_NETWORK, &account, "chat-1");
    let incoming = timeout(CONVERGE, async {
        loop {
            round(&reader, &server, &owner_token).await;
            if let Some(message) = reader
                .network_messages_page(conversation, None, 10)
                .unwrap()
                .into_iter()
                .find(|message| message.body == "hello")
            {
                return message;
            }
            sleep(Duration::from_millis(300)).await;
        }
    })
    .await
    .expect("the desktop never saw the injected message");

    // The desktop replies to it. The connector's run loop sends it, and the desktop sees the
    // result with the fake network's remote id.
    let reply = reader
        .queue_network_send(
            &conversation.to_string(),
            "answer",
            Some(&incoming.message_id.to_string()),
        )
        .unwrap();
    timeout(CONVERGE, async {
        loop {
            round(&reader, &server, &owner_token).await;
            if request_row(&reader_db, &reply)
                == ("sent".to_owned(), None, Some(format!("fake-{reply}")))
            {
                return;
            }
            sleep(Duration::from_millis(300)).await;
        }
    })
    .await
    .expect("the desktop never saw the send result");

    // The fake network received the quote: the echoed outgoing message carries the replied-to
    // remote id.
    // The echo reaches the desktop on a later sync than the send result, so poll for it.
    let reply_uuid: Uuid = reply.parse().unwrap();
    let echoed = timeout(CONVERGE, async {
        loop {
            round(&reader, &server, &owner_token).await;
            if let Some(message) = reader
                .network_messages_page(conversation, None, 10)
                .unwrap()
                .into_iter()
                .find(|message| message.request_id == Some(reply_uuid))
            {
                return message;
            }
            sleep(Duration::from_millis(300)).await;
        }
    })
    .await
    .expect("the outgoing echo is stored");
    assert_eq!(echoed.reply_to_remote_id.as_deref(), Some("m-1"));

    // Inbound media: the fake network sends a message with one PNG attachment. The connector
    // fetches it over the bridge, uploads it, and the desktop sees the attachment Available.
    // Its plaintext is the fake PNG.
    let png = fake_png();
    inject(
        &control,
        &account,
        "chat-1",
        "m-2",
        "alice",
        "photo",
        json!([{
            "slot": 0,
            "mediaRef": "fake-media-1",
            "mediaType": "image/png",
            "name": "fake.png",
            "byteSize": png.len(),
        }]),
    )
    .await;
    let attachment_id = timeout(CONVERGE, async {
        loop {
            round(&reader, &server, &owner_token).await;
            let available = reader
                .network_messages_page(conversation, None, 10)
                .unwrap()
                .into_iter()
                .find(|message| message.body == "photo")
                .and_then(|message| {
                    message
                        .attachments
                        .into_iter()
                        .find(|attachment| attachment.state == NetworkAttachmentState::Available)
                })
                .and_then(|attachment| attachment.attachment_id);
            if let Some(id) = available {
                return id;
            }
            sleep(Duration::from_millis(300)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        let seen = reader
            .network_messages_page(conversation, None, 10)
            .unwrap()
            .into_iter()
            .find(|message| message.body == "photo")
            .map(|message| message.attachments);
        panic!("the desktop never saw the attachment available; photo attachments: {seen:?}")
    });
    // The reader fetches the ciphertext the way the runtime tests do; plaintext needs it local.
    let transport = peppy_gateway_simulator::private_http_transport(&server.url).unwrap();
    peppy_gateway_simulator::download_media_with_transport(
        &reader,
        &transport,
        &owner_token,
        root.path(),
    )
    .await
    .unwrap();
    let plaintext = reader
        .open_native_plaintext(AttachmentId::from_str(&attachment_id).unwrap())
        .unwrap();
    assert_eq!(fs::read(plaintext.path()).unwrap(), png);

    shutdown.cancel();
    timeout(PEER_WAIT * 3, run_task).await.unwrap().unwrap();
    timeout(PEER_WAIT * 3, bridge_task).await.unwrap().unwrap();
}
