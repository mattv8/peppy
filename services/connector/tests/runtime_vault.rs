//! Vault runtime tests: lifecycle and install, the inbound sink, the mirrored account states,
//! status and revoke, and (against the real server, `TEST_DATABASE_URL`) the sync round trip, the
//! capability gate and the refused-write pause.

use std::{
    fs,
    future::Future,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    sync::Mutex as StdMutex,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::response::IntoResponse;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use peppy_client_core::{
    Client, ClientConfig, DatabaseKey, KeyProfile, VaultCheckHeader,
    networks::payload::{NetworkAttachmentState, network_conversation_id},
};
use peppy_connector::{
    bridge::{BridgeSupervisor, Disposition, InboundSink, MediaFetchError},
    bridge_protocol::{
        AccountState, Body, Event, EventKind, Frame, HelloOk, Logout, NetworkDescriptor, decode,
        encode,
    },
    config::WorkerConfig,
    enrollment::EnrollmentManager,
    media::{CrashPoint, MediaSource},
    runtime::{RuntimeError, VaultRuntime, connector_state_key},
    socket::{BridgeEndpoint, SOCKET_NAME},
};
use peppy_domain::{DeviceId, VaultId};
use peppy_hosted_api::account_access::{
    AccountAccessLevel, AccountAccessResponse, AccountAccessState,
};
use peppy_hosted_api::{
    computer_enrollment::{
        ApproveComputerEnrollmentRequest, ComputerEnrollmentCreated, ComputerEnrollmentStatus,
        ComputerPairingQr,
    },
    connectors::{
        ConnectorAccountState, ConnectorStatusState, ConnectorWorkerActivateRequest,
        ConnectorWorkerCompleteRequest, ConnectorWorkerPrepareRequest,
        ConnectorWorkerPrepareResponse,
    },
    enrollment::{AdmissionComplete, EnrollmentRole, EnrollmentState, VaultMaterial},
};
use peppy_hosted_client::newenrollment::{ClientKind, EnrollmentClient};
use peppy_server::{
    ServerBuilder,
    api::{
        AccessPolicy, AccessPrincipal, DeviceAccountAccessError, Operation, PolicyFuture,
        create_owner,
    },
    config::Config,
};
use peppy_worker_custody::Custody;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, postgres::PgPoolOptions};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UnixListener, UnixStream},
    task::JoinHandle,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeroize::Zeroizing;

const PHRASE: &str = "correct horse battery staple";
const NETWORK: &str = "whatsapp";
const ACCOUNT: &str = "acct1";
const DATABASE_KEY: [u8; 32] = [7; 32];
const PEER_WAIT: Duration = Duration::from_secs(10);
/// Server-backed convergence waits span several sync intervals.
const CONVERGE: Duration = Duration::from_secs(60);
const STATE_FILE: &str = "connector-state.sqlite";

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Opens the connector state with its SQLCipher key derived from `database_key`.
fn keyed_state_with(config: &WorkerConfig, database_key: &[u8]) -> Connection {
    let connection = Connection::open(state_db(config)).unwrap();
    let key = connector_state_key(database_key);
    connection
        .execute_batch(&format!("PRAGMA key = \"x'{}'\";", hex(&key[..])))
        .unwrap();
    connection
}

fn keyed_state(config: &WorkerConfig) -> Connection {
    keyed_state_with(config, &DATABASE_KEY)
}

// ---- configuration and fixtures ----------------------------------------------------------------

fn config(root: &Path, api_url: &str) -> WorkerConfig {
    WorkerConfig {
        api_url: api_url.into(),
        // Enrollment transcripts are bound to this origin (see the approved-status fixture).
        public_api_url: "https://enroll.example".into(),
        state_dir: root.join("state"),
        key_file: root.join("storage-key"),
        worker_token_file: root.join("control-token"),
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        socket_dir: root.join("bridge"),
        token_dir: root.join("runtime"),
        bridge_uid: 501,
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

/// Opens and unlocks a device's client in `dir`, the way the desktop does for a new device.
/// Creates a directory the connector accepts for its state: owner-only.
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
/// layout and AAD mirror `runtime.rs`; the test seals directly because a sealed record is what the
/// registry reads, and the install path has its own test.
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

fn open_runtime(vault: &Vault, config: &WorkerConfig, device: DeviceId) -> VaultRuntime {
    VaultRuntime::open_existing(config, config.state_dir.clone(), vault.id, device).unwrap()
}

fn state_db(config: &WorkerConfig) -> PathBuf {
    config.state_dir.join(STATE_FILE)
}

fn pending_media(config: &WorkerConfig) -> Vec<(String, i64, String)> {
    let connection = keyed_state(config);
    let mut statement = connection
        .prepare("SELECT message_id, slot, media_ref FROM pending_media ORDER BY message_id, slot")
        .unwrap();
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// The client's cleanup intents for one attachment: the vault database is keyed with the raw key.
fn cleanup_intents_for_test(config: &WorkerConfig, attachment_id: &str) -> i64 {
    let connection = Connection::open(state_dir_vault(config)).unwrap();
    connection
        .execute_batch(&format!("PRAGMA key = \"x'{}'\";", hex(&DATABASE_KEY)))
        .unwrap();
    connection
        .query_row(
            "SELECT COUNT(*) FROM attachment_cleanup_intents WHERE attachment_id = ?1",
            [attachment_id],
            |row| row.get(0),
        )
        .unwrap()
}

fn state_dir_vault(config: &WorkerConfig) -> PathBuf {
    config.state_dir.join("vault.sqlite")
}

fn message_event(seq: u64, message_ref: &str, text: &str, attachments: Value) -> Event {
    Event {
        seq,
        network: NETWORK.into(),
        account_id: ACCOUNT.into(),
        kind: EventKind::Message,
        payload: json!({
            "messageRef": message_ref,
            "conversationRef": "c-1",
            "direction": "incoming",
            "senderRef": "u-1",
            "text": text,
            "sentAtMs": now_ms(),
            "attachments": attachments,
            "placeholder": "none",
            "imported": false,
        }),
    }
}

fn conversation_event(seq: u64) -> Event {
    Event {
        seq,
        network: NETWORK.into(),
        account_id: ACCOUNT.into(),
        kind: EventKind::Conversation,
        payload: json!({
            "conversationRef": "c-1",
            "type": "direct",
            "title": "Alice",
            "participants": [],
            "updatedAtMs": 1_700_000_000_000_i64,
        }),
    }
}

fn account_state(state: ConnectorAccountState) -> AccountState {
    AccountState {
        network: NETWORK.into(),
        account_id: ACCOUNT.into(),
        state,
        display_name: Some("Alice".into()),
    }
}

// ---- lifecycle ---------------------------------------------------------------------------------

#[test]
fn open_existing_without_a_sealed_record_needs_a_new_enrollment() {
    let dir = TempDir::new().unwrap();
    let config = config(dir.path(), "http://127.0.0.1:9");
    private_dir(&config.state_dir);
    Custody::bootstrap(config.state_dir.join("custody"), &config.key_file).unwrap();

    let result = VaultRuntime::open_existing(
        &config,
        config.state_dir.clone(),
        VaultId(Uuid::from_u128(1)),
        DeviceId(Uuid::from_u128(2)),
    );

    assert!(matches!(result, Err(RuntimeError::NotFound)));
}

#[test]
fn cleanup_state_dir_removes_vault_and_connector_state_but_keeps_other_files() {
    let dir = TempDir::new().unwrap();
    let state = dir.path();
    for name in [
        "vault.sqlite",
        "vault.sqlite-wal",
        "vault.sqlite-shm",
        STATE_FILE,
        "connector-state.sqlite-wal",
        "connector-state.sqlite-shm",
    ] {
        fs::write(state.join(name), b"x").unwrap();
    }
    fs::create_dir_all(state.join("vault.sqlite.media")).unwrap();
    fs::create_dir_all(state.join("custody")).unwrap();
    fs::create_dir_all(state.join("SIMULATED-downloads")).unwrap();
    fs::write(state.join("bridge-store.key"), b"kept for forget_store_key").unwrap();

    VaultRuntime::cleanup_state_dir(state).unwrap();

    for name in [
        "vault.sqlite",
        "vault.sqlite-wal",
        "vault.sqlite-shm",
        STATE_FILE,
        "connector-state.sqlite-wal",
        "connector-state.sqlite-shm",
        "custody",
        "vault.sqlite.media",
        "SIMULATED-downloads",
    ] {
        assert!(!state.join(name).exists(), "{name} should be removed");
    }
    assert!(state.join("bridge-store.key").exists());
}

#[test]
fn cleanup_state_dir_is_idempotent_on_an_empty_directory() {
    let dir = TempDir::new().unwrap();
    VaultRuntime::cleanup_state_dir(dir.path()).unwrap();
    VaultRuntime::cleanup_state_dir(dir.path()).unwrap();
}

/// `from_install` seals the completed enrollment, commits its handoff, and opens the vault. A
/// reopen afterwards must succeed without the installed material.
#[test]
fn an_installed_enrollment_is_sealed_committed_and_reopens() {
    let root = TempDir::new().unwrap();
    let config = config(root.path(), "http://127.0.0.1:9");
    private_dir(&config.state_dir);
    Custody::bootstrap(config.state_dir.join("custody"), &config.key_file).unwrap();
    let mut manager = EnrollmentManager::new(config.clone());
    let request = approved_admission(&mut manager);
    manager.complete(request.clone()).unwrap();
    let installed = manager.installed(request.operation_id).unwrap();
    let (vault, device) = (installed.vault_id, installed.device_id);
    let state = config.state_dir.join("vaults").join(vault.0.to_string());
    private_dir(&state);

    let runtime = VaultRuntime::from_install(&config, state.clone(), installed).unwrap();
    assert_eq!(runtime.vault_id(), vault);
    assert_eq!(runtime.device_id(), device);
    drop(runtime);

    let reopened = VaultRuntime::open_existing(&config, state, vault, device).unwrap();
    assert_eq!(reopened.device_id(), device);
}

/// A replayed completion matches the enrollment already in place: it returns the same result and
/// creates no second installed enrollment (Medium 6).
#[test]
fn a_replayed_completion_returns_the_same_installed_enrollment() {
    let root = TempDir::new().unwrap();
    let config = config(root.path(), "http://127.0.0.1:9");
    let mut manager = EnrollmentManager::new(config);
    let request = approved_admission(&mut manager);
    manager.complete(request.clone()).unwrap();
    let first = manager.installed(request.operation_id).unwrap().device_id;

    manager.complete(request.clone()).unwrap();

    assert_eq!(
        manager.installed(request.operation_id).unwrap().device_id,
        first
    );
}

// ---- inbound sink and mirror (bridge peer, real server for the registration) -------------------

/// A connector running against the real server with its bridge peer connected. Registration is
/// synced before `start_connector` returns, because the produce path refuses until it is.
struct Running {
    runtime: Arc<VaultRuntime>,
    bridge: Arc<BridgeSupervisor>,
    rig: Rig,
    stream: UnixStream,
    shutdown: CancellationToken,
    tasks: Vec<JoinHandle<()>>,
}

impl Running {
    async fn stop(self) {
        self.shutdown.cancel();
        for task in self.tasks {
            timeout(PEER_WAIT * 3, task).await.unwrap().unwrap();
        }
    }
}

async fn start_connector_unchecked(
    server: &Server,
    vault: &Vault,
    config: &WorkerConfig,
    reader: (&Client, &str),
    connector: DeviceId,
    connector_token: &str,
) -> Running {
    reader
        .0
        .register_network_connector(connector, vec![NETWORK.into()], false)
        .unwrap();
    round(reader.0, server, reader.1).await;
    seal_connector(vault, config, connector, connector_token);
    let runtime = Arc::new(open_runtime(vault, config, connector));
    let rig = Rig::new();
    let bridge = rig.supervisor();
    bridge
        .bind(Arc::clone(&runtime) as Arc<dyn InboundSink>)
        .await;
    let shutdown = CancellationToken::new();
    let bridge_task = tokio::spawn(Arc::clone(&bridge).run(shutdown.clone()));
    let run_task = tokio::spawn(Arc::clone(&runtime).run(Arc::clone(&bridge), shutdown.clone()));
    let stream = accept_hello(&rig.listener).await;
    Running {
        runtime,
        bridge,
        rig,
        stream,
        shutdown,
        tasks: vec![bridge_task, run_task],
    }
}

/// Starts the connector and waits until its gate is open: the first sync pass has brought the
/// registration and every device's capability down, and the sink accepts events.
async fn start_connector(
    server: &Server,
    vault: &Vault,
    config: &WorkerConfig,
    reader: (&Client, &str),
    connector: DeviceId,
    connector_token: &str,
) -> Running {
    let running =
        start_connector_unchecked(server, vault, config, reader, connector, connector_token).await;
    // The first sync pass brings the registration down; until then the sink holds every event.
    timeout(CONVERGE, async {
        while running.runtime.event(&conversation_event(1)) != Disposition::Ack {
            sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .expect("the connector never received its registration");
    running
}

#[tokio::test]
async fn imported_media_is_not_queued() {
    let server = start_server(AccessMode::Full).await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let root = TempDir::new().unwrap();
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    let running = start_connector(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;
    let mut event = message_event(
        2,
        "imported",
        "hello",
        json!([{
            "slot": 0, "mediaRef": "media-1", "mediaType": "image/png", "name": "a.png", "byteSize": 10
        }]),
    );
    event.payload["imported"] = json!(true);
    event.payload["sentAtMs"] = json!(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64
    );
    assert_eq!(running.runtime.event(&event), Disposition::Ack);
    assert!(pending_media(&config).is_empty());
    running.stop().await;
}

/// Starts a connector whose gate is open, for the media eligibility tests below.
async fn started_for_media(root: &TempDir) -> (Running, WorkerConfig) {
    let server = start_server(AccessMode::Full).await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    let running = start_connector(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;
    (running, config)
}

fn one_attachment(media_ref: &str, byte_size: u64) -> Value {
    json!([{
        "slot": 0, "mediaRef": media_ref, "mediaType": "image/png", "name": "a.png", "byteSize": byte_size
    }])
}

#[tokio::test]
async fn media_older_than_seven_days_is_not_queued() {
    let root = TempDir::new().unwrap();
    let (running, config) = started_for_media(&root).await;
    let mut event = message_event(2, "old", "hello", one_attachment("media-old", 10));
    let eight_days_ms = 8 * 24 * 60 * 60 * 1000;
    event.payload["sentAtMs"] = json!(now_ms() - eight_days_ms);
    assert_eq!(running.runtime.event(&event), Disposition::Ack);
    assert!(pending_media(&config).is_empty());
    running.stop().await;
}

#[tokio::test]
async fn media_over_thirty_two_mib_is_not_queued() {
    let root = TempDir::new().unwrap();
    let (running, config) = started_for_media(&root).await;
    let over_cap = 32 * 1024 * 1024 + 1;
    let event = message_event(2, "big", "hello", one_attachment("media-big", over_cap));
    assert_eq!(running.runtime.event(&event), Disposition::Ack);
    assert!(pending_media(&config).is_empty());
    running.stop().await;
}

#[tokio::test]
async fn a_queued_media_row_records_its_fields_in_the_fetch_state() {
    let root = TempDir::new().unwrap();
    let (running, config) = started_for_media(&root).await;
    let event = message_event(2, "fields", "hello", one_attachment("media-f", 10));
    assert_eq!(running.runtime.event(&event), Disposition::Ack);
    let row = media_row(&config);
    assert_eq!(row.network, NETWORK);
    assert_eq!(row.account_id, ACCOUNT);
    assert_eq!(row.media_type, "image/png");
    assert_eq!(row.name, "a.png");
    assert_eq!(row.byte_size, 10);
    assert_eq!(row.state, "fetch");
    assert_eq!(row.attempts, 0);
    assert!(row.received_at_ms > 0);
    running.stop().await;
}

#[tokio::test]
async fn a_redelivered_event_does_not_reset_a_media_row_in_progress() {
    let root = TempDir::new().unwrap();
    let (running, config) = started_for_media(&root).await;
    let event = message_event(2, "again", "hello", one_attachment("media-r", 10));
    assert_eq!(running.runtime.event(&event), Disposition::Ack);
    keyed_state(&config)
        .execute("UPDATE pending_media SET attempts = 3", [])
        .unwrap();
    let redelivered = message_event(3, "again", "hello", one_attachment("media-r", 10));
    assert_eq!(running.runtime.event(&redelivered), Disposition::Ack);
    assert_eq!(media_row(&config).attempts, 3);
    running.stop().await;
}

struct MediaRow {
    network: String,
    account_id: String,
    media_type: String,
    name: String,
    byte_size: i64,
    state: String,
    attempts: i64,
    received_at_ms: i64,
}

fn media_row(config: &WorkerConfig) -> MediaRow {
    keyed_state(config)
        .query_row(
            "SELECT network, account_id, media_type, name, byte_size, state, attempts, received_at_ms FROM pending_media",
            [],
            |row| {
                Ok(MediaRow {
                    network: row.get(0)?,
                    account_id: row.get(1)?,
                    media_type: row.get(2)?,
                    name: row.get(3)?,
                    byte_size: row.get(4)?,
                    state: row.get(5)?,
                    attempts: row.get(6)?,
                    received_at_ms: row.get(7)?,
                })
            },
        )
        .unwrap()
}

/// A bridge media fetch replaced by a fixed reply, counting its calls.
struct FakeSource {
    calls: AtomicUsize,
    reply: Box<dyn Fn() -> Result<Vec<u8>, MediaFetchError> + Send + Sync>,
}

impl FakeSource {
    fn replying(
        reply: impl Fn() -> Result<Vec<u8>, MediaFetchError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            reply: Box::new(reply),
        }
    }

    fn bytes() -> Self {
        Self::replying(|| Ok(MEDIA_BYTES.to_vec()))
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl MediaSource for FakeSource {
    fn fetch_media<'a>(
        &'a self,
        _network: &'a str,
        _account_id: &'a str,
        _media_ref: &'a str,
        _max_bytes: u64,
    ) -> impl Future<Output = Result<Zeroizing<Vec<u8>>, MediaFetchError>> + Send + 'a {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let reply = (self.reply)().map(Zeroizing::new);
        async move { reply }
    }
}

const MEDIA_BYTES: &[u8] = b"fake-png-bytes";

/// A connector runtime whose gate is open. No run loop: each `sync_once` is one round on demand,
/// so the media pass is the only thing that moves the queued rows.
struct MediaRig {
    runtime: Arc<VaultRuntime>,
    _rig: Rig,
}

async fn media_rig(
    server: &Server,
    vault: &Vault,
    config: &WorkerConfig,
    reader: (&Client, &str),
    connector: DeviceId,
    connector_token: &str,
) -> MediaRig {
    reader
        .0
        .register_network_connector(connector, vec![NETWORK.into()], false)
        .unwrap();
    round(reader.0, server, reader.1).await;
    seal_connector(vault, config, connector, connector_token);
    reopen_media_rig(vault, config, connector).await
}

/// Opens the sealed connector again, as after a restart, and waits until its gate is open.
async fn reopen_media_rig(vault: &Vault, config: &WorkerConfig, connector: DeviceId) -> MediaRig {
    let runtime = Arc::new(open_runtime(vault, config, connector));
    let rig = Rig::new();
    let bridge = rig.supervisor();
    timeout(CONVERGE, async {
        loop {
            runtime.sync_once(&bridge).await;
            if runtime.event(&conversation_event(1)) == Disposition::Ack {
                break;
            }
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("the connector never opened its gate");
    MediaRig { runtime, _rig: rig }
}

/// One queued attachment on message `m-media`, slot 0.
fn queue_one_attachment(rig: &MediaRig) {
    assert_eq!(
        rig.runtime.event(&message_event(
            2,
            "m-media",
            "photo",
            one_attachment("media-1", 10)
        )),
        Disposition::Ack
    );
}

/// The connector's own published state of slot 0 of `m-media`.
fn local_slot_zero(rig: &MediaRig) -> (NetworkAttachmentState, Option<String>) {
    rig.runtime
        .first_attachment_state_for_test(network_conversation_id(NETWORK, ACCOUNT, "c-1"))
        .expect("the message is stored")
}

#[derive(Debug)]
struct Queued {
    state: String,
    attachment_id: Option<String>,
    attempts: i64,
    next_attempt_ms: i64,
    publish_state: Option<String>,
    cleanup_pending: bool,
}

fn queued(config: &WorkerConfig) -> Option<Queued> {
    keyed_state(config)
        .query_row(
            "SELECT state, attachment_id, attempts, next_attempt_ms, publish_state, cleanup_pending FROM pending_media",
            [],
            |row| {
                Ok(Queued {
                    state: row.get(0)?,
                    attachment_id: row.get(1)?,
                    attempts: row.get(2)?,
                    next_attempt_ms: row.get(3)?,
                    publish_state: row.get(4)?,
                    cleanup_pending: row.get(5)?,
                })
            },
        )
        .optional()
        .unwrap()
}

/// Opens the sealed connector against an unreachable API, with its gate forced open. The pass can
/// fetch, prepare and link, but every upload attempt fails at the transport: rows stop in `upload`.
fn offline_runtime(vault: &Vault, config: &WorkerConfig, connector: DeviceId) -> Arc<VaultRuntime> {
    let offline = WorkerConfig {
        api_url: "http://127.0.0.1:9".into(),
        ..config.clone()
    };
    let runtime = Arc::new(open_runtime(vault, &offline, connector));
    runtime.set_gate_open_for_test(true);
    runtime
}

/// Makes every queued row due now, so a test can run the next attempt without waiting.
fn make_due(config: &WorkerConfig) {
    keyed_state(config)
        .execute("UPDATE pending_media SET next_attempt_ms = 0", [])
        .unwrap();
}

fn insert_inert_media(config: &WorkerConfig, state: &str, count: usize) {
    let connection = keyed_state(config);
    for index in 0..count {
        connection
            .execute(
                "INSERT INTO pending_media(message_id,slot,media_ref,network,account_id,media_type,name,byte_size,state,attachment_id,attempts,received_at_ms)
             VALUES(?1,0,?2,'other','old-account','image/png','old.png',10,?3,?4,3,1)",
                rusqlite::params![
                    Uuid::new_v4().to_string(),
                    format!("inert-{state}-{index}"),
                    state,
                    (state == "upload").then(|| Uuid::new_v4().to_string())
                ],
            )
            .unwrap();
    }
}

fn assert_inert_media_retained(config: &WorkerConfig, state: &str, count: i64) {
    let connection = keyed_state(config);
    let retained: i64 = connection
        .query_row(
            "SELECT count(*) FROM pending_media WHERE state=?1 AND media_ref LIKE 'inert-%' AND attempts=3 AND byte_size=10 AND name='old.png'",
            [state],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(retained, count);
}

#[tokio::test]
async fn inert_fetch_batch_does_not_starve_later_media() {
    let root = TempDir::new().unwrap();
    let fixture = media_fixture(&root, start_media_server().await).await;
    let rig = open_media(&fixture).await;
    queue_one_attachment(&rig);
    insert_inert_media(&fixture.config, "fetch", 5);
    let source = FakeSource::bytes();
    let offline = offline_runtime(&fixture.vault, &fixture.config, fixture.connector);
    offline
        .run_media_pass_for_test(&source, &CancellationToken::new())
        .await;
    assert_eq!(source.calls(), 0);
    offline
        .run_media_pass_for_test(&source, &CancellationToken::new())
        .await;
    assert_eq!(source.calls(), 1);
    assert_inert_media_retained(&fixture.config, "fetch", 5);
}

#[tokio::test]
async fn inert_upload_batch_does_not_starve_later_media() {
    let root = TempDir::new().unwrap();
    let fixture = media_fixture(&root, start_media_server().await).await;
    let rig = open_media(&fixture).await;
    queue_one_attachment(&rig);
    let offline = offline_runtime(&fixture.vault, &fixture.config, fixture.connector);
    offline
        .run_media_pass_for_test(&FakeSource::bytes(), &CancellationToken::new())
        .await;
    insert_inert_media(&fixture.config, "upload", 17);
    let source = FakeSource::bytes();
    rig.runtime
        .run_media_pass_for_test(&source, &CancellationToken::new())
        .await;
    assert_eq!(local_slot_zero(&rig).0, NetworkAttachmentState::Pending);
    rig.runtime
        .run_media_pass_for_test(&source, &CancellationToken::new())
        .await;
    assert_eq!(local_slot_zero(&rig).0, NetworkAttachmentState::Available);
    assert_eq!(source.calls(), 0);
    assert_inert_media_retained(&fixture.config, "upload", 17);
}

#[tokio::test]
async fn narrowing_registration_keeps_queued_media_without_fetching() {
    let server = start_media_server().await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let root = TempDir::new().unwrap();
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    let rig = media_rig(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;
    queue_one_attachment(&rig);
    reader
        .register_network_connector(connector, vec!["signal".into()], false)
        .unwrap();
    round(&reader, &server, &owner_token).await;
    rig.runtime.sync_once(&rig._rig.supervisor()).await;
    rig.runtime.set_gate_open_for_test(true);
    let source = FakeSource::bytes();
    rig.runtime
        .run_media_pass_for_test(&source, &CancellationToken::new())
        .await;
    assert_eq!(source.calls(), 0);
    assert_eq!(queued(&config).unwrap().state, "fetch");
}

#[tokio::test]
async fn narrowing_registration_keeps_prepared_media_without_uploading() {
    let root = TempDir::new().unwrap();
    let fixture = media_fixture(&root, start_media_server().await).await;
    let rig = open_media(&fixture).await;
    queue_one_attachment(&rig);
    let offline = offline_runtime(&fixture.vault, &fixture.config, fixture.connector);
    offline
        .run_media_pass_for_test(&FakeSource::bytes(), &CancellationToken::new())
        .await;
    let before = queued(&fixture.config).unwrap();
    assert_eq!(before.state, "upload");
    let attachment = before.attachment_id.unwrap();
    assert!(rig.runtime.attachment_exists_for_test(&attachment));

    fixture
        .reader
        .register_network_connector(fixture.connector, vec!["signal".into()], false)
        .unwrap();
    round(&fixture.reader, &fixture.server, &fixture.owner_token).await;
    rig.runtime.sync_once(&rig._rig.supervisor()).await;
    rig.runtime.set_gate_open_for_test(true);
    let source = FakeSource::bytes();
    rig.runtime
        .run_media_pass_for_test(&source, &CancellationToken::new())
        .await;
    let after = queued(&fixture.config).unwrap();
    assert_eq!(source.calls(), 0);
    assert_eq!(after.state, "upload");
    assert_eq!(after.attachment_id.as_deref(), Some(attachment.as_str()));
    assert!(rig.runtime.attachment_exists_for_test(&attachment));
}

#[tokio::test]
async fn narrowing_registration_preserves_prepared_terminal_cleanup() {
    let root = TempDir::new().unwrap();
    let fixture = media_fixture(&root, start_media_server().await).await;
    let rig = open_media(&fixture).await;
    queue_one_attachment(&rig);
    let offline = offline_runtime(&fixture.vault, &fixture.config, fixture.connector);
    offline
        .run_media_pass_for_test(&FakeSource::bytes(), &CancellationToken::new())
        .await;
    let attachment = queued(&fixture.config).unwrap().attachment_id.unwrap();
    keyed_state(&fixture.config)
        .execute(
            "UPDATE pending_media SET state='publish', publish_state='quota_full', cleanup_pending=1, next_attempt_ms=0",
            [],
        )
        .unwrap();
    let connection = Connection::open(state_dir_vault(&fixture.config)).unwrap();
    connection
        .execute_batch(&format!("PRAGMA key = \"x'{}'\";", hex(&DATABASE_KEY)))
        .unwrap();
    let original: String = connection
        .query_row(
            "SELECT attachments_json FROM network_messages WHERE message_id=?1",
            [media_message_id().to_string()],
            |row| row.get(0),
        )
        .unwrap();
    connection
        .execute(
            "UPDATE network_messages SET attachments_json='invalid' WHERE message_id=?1",
            [media_message_id().to_string()],
        )
        .unwrap();
    rig.runtime
        .run_media_pass_for_test(&FakeSource::bytes(), &CancellationToken::new())
        .await;
    let delayed = queued(&fixture.config).unwrap();
    assert!(delayed.cleanup_pending);
    assert!(delayed.next_attempt_ms <= now_ms() + 120_000);
    assert!(rig.runtime.has_network_link_for_test(media_message_id(), 0));
    assert!(rig.runtime.attachment_exists_for_test(&attachment));
    connection
        .execute(
            "UPDATE network_messages SET attachments_json=?2 WHERE message_id=?1",
            rusqlite::params![media_message_id().to_string(), original],
        )
        .unwrap();
    make_due(&fixture.config);
    fixture
        .reader
        .register_network_connector(fixture.connector, vec!["signal".into()], false)
        .unwrap();
    round(&fixture.reader, &fixture.server, &fixture.owner_token).await;
    rig.runtime.sync_once(&rig._rig.supervisor()).await;
    rig.runtime.set_gate_open_for_test(true);
    let source = FakeSource::bytes();
    rig.runtime
        .run_media_pass_for_test(&source, &CancellationToken::new())
        .await;
    let after = queued(&fixture.config).expect("terminal cleanup remains in custody");
    assert_eq!(after.attachment_id.as_deref(), Some(attachment.as_str()));
    assert!(after.cleanup_pending);
    assert!(rig.runtime.has_network_link_for_test(media_message_id(), 0));
    assert!(rig.runtime.attachment_exists_for_test(&attachment));
    assert_eq!(source.calls(), 0);
}

#[tokio::test]
async fn transient_media_authority_read_failure_retries_without_spending_an_attempt() {
    let root = TempDir::new().unwrap();
    let fixture = media_fixture(&root, start_media_server().await).await;
    let rig = open_media(&fixture).await;
    queue_one_attachment(&rig);
    let connection = Connection::open(state_dir_vault(&fixture.config)).unwrap();
    connection
        .execute_batch(&format!("PRAGMA key = \"x'{}'\";", hex(&DATABASE_KEY)))
        .unwrap();
    let original: String = connection
        .query_row(
            "SELECT attachments_json FROM network_messages WHERE message_id=?1",
            [media_message_id().to_string()],
            |row| row.get(0),
        )
        .unwrap();
    connection
        .execute(
            "UPDATE network_messages SET attachments_json='invalid' WHERE message_id=?1",
            [media_message_id().to_string()],
        )
        .unwrap();
    let source = FakeSource::bytes();
    rig.runtime
        .run_media_pass_for_test(&source, &CancellationToken::new())
        .await;
    let delayed = queued(&fixture.config).unwrap();
    assert_eq!(delayed.attempts, 0);
    assert!(delayed.next_attempt_ms <= now_ms() + 120_000);
    assert_eq!(source.calls(), 0);
    connection
        .execute(
            "UPDATE network_messages SET attachments_json=?2 WHERE message_id=?1",
            rusqlite::params![media_message_id().to_string(), original],
        )
        .unwrap();
    make_due(&fixture.config);
    rig.runtime
        .run_media_pass_for_test(&source, &CancellationToken::new())
        .await;
    assert_eq!(source.calls(), 1);
}

#[tokio::test]
async fn narrowed_media_custody_does_not_consume_new_admission_capacity() {
    let root = TempDir::new().unwrap();
    let fixture = media_fixture(&root, start_media_server().await).await;
    let rig = open_media(&fixture).await;
    rig.runtime.set_pending_media_limit(1);
    queue_one_attachment(&rig);

    fixture
        .reader
        .register_network_connector(fixture.connector, vec!["signal".into()], false)
        .unwrap();
    round(&fixture.reader, &fixture.server, &fixture.owner_token).await;
    rig.runtime.sync_once(&rig._rig.supervisor()).await;
    assert_eq!(rig.runtime.acked_through(), Some(2));

    let mut event = message_event(3, "fresh", "photo", one_attachment("fresh-ref", 10));
    event.network = "signal".into();
    assert_eq!(rig.runtime.event(&event), Disposition::Hold);
    assert_eq!(rig.runtime.acked_through(), Some(2));

    let source = FakeSource::bytes();
    rig.runtime
        .run_media_pass_for_test(&source, &CancellationToken::new())
        .await;
    assert_eq!(source.calls(), 0);
    assert_eq!(rig.runtime.event(&event), Disposition::Ack);
    assert_eq!(pending_media(&fixture.config)[0].2, "fresh-ref");
    let old_ref: String = keyed_state(&fixture.config)
        .query_row("SELECT media_ref FROM legacy_pending_media", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(old_ref, "media-1");
}

#[tokio::test]
async fn eligible_media_becomes_available_for_the_desktop() {
    let server = start_media_server().await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let root = TempDir::new().unwrap();
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    let rig = media_rig(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;
    queue_one_attachment(&rig);
    let source = FakeSource::bytes();

    rig.runtime
        .run_media_pass_for_test(&source, &CancellationToken::new())
        .await;

    assert_eq!(source.calls(), 1);
    assert!(queued(&config).is_none(), "a published row is removed");
    let (state, attachment_id) = local_slot_zero(&rig);
    assert_eq!(state, NetworkAttachmentState::Available);
    let attachment_id = attachment_id.expect("the uploaded attachment is linked");

    // Ordinary sync rounds: the connector's own sync runs the retention passes, the reader syncs
    // the published update, and the server keeps the attachment's use registered throughout.
    let bridge = rig._rig.supervisor();
    for _ in 0..3 {
        rig.runtime.sync_once(&bridge).await;
        round(&reader, &server, &owner_token).await;
    }
    let mut tx = server.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('peppy.vault_id', $1, true)")
        .bind(vault.id.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let released: Vec<bool> = sqlx::query_scalar(
        "SELECT released_at IS NOT NULL FROM attachment_retention_uses WHERE vault_id=$1 AND attachment_id=$2 AND kind='message_history'",
    )
    .bind(vault.id.0)
    .bind(Uuid::parse_str(&attachment_id).unwrap())
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    assert_eq!(
        released,
        vec![false],
        "the server keeps the live use registered"
    );
    drop(tx);

    let page = reader
        .network_messages_page(network_conversation_id(NETWORK, ACCOUNT, "c-1"), None, 10)
        .unwrap();
    let attachment = &page[0].attachments[0];
    assert_eq!(attachment.state, NetworkAttachmentState::Available);
    let reader_attachment = attachment.attachment_id.as_ref().unwrap().parse().unwrap();
    let transport = peppy_gateway_simulator::private_http_transport(&server.url).unwrap();
    peppy_gateway_simulator::download_media_with_transport(
        &reader,
        &transport,
        &owner_token,
        root.path(),
    )
    .await
    .unwrap();
    let plaintext = reader.open_native_plaintext(reader_attachment).unwrap();
    assert_eq!(fs::read(plaintext.path()).unwrap(), MEDIA_BYTES);
}

#[tokio::test]
async fn a_bridge_refusal_publishes_failed_and_removes_the_row() {
    let server = start_media_server().await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let root = TempDir::new().unwrap();
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    let rig = media_rig(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;
    queue_one_attachment(&rig);
    let source = FakeSource::replying(|| Err(MediaFetchError::Bridge("not_found".into())));

    rig.runtime
        .run_media_pass_for_test(&source, &CancellationToken::new())
        .await;

    assert!(queued(&config).is_none());
    let (state, _) = local_slot_zero(&rig);
    assert_eq!(state, NetworkAttachmentState::Failed);
}

#[tokio::test]
async fn an_unavailable_bridge_keeps_the_row_with_a_backoff() {
    let root = TempDir::new().unwrap();
    let server = start_media_server().await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    let rig = media_rig(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;
    queue_one_attachment(&rig);
    let source = FakeSource::replying(|| Err(MediaFetchError::Unavailable));

    rig.runtime
        .run_media_pass_for_test(&source, &CancellationToken::new())
        .await;

    let row = queued(&config).expect("the row is kept for a later attempt");
    assert_eq!(row.state, "fetch");
    assert_eq!(row.attempts, 1);
    assert!(
        row.next_attempt_ms > now_ms(),
        "the retry waits for the backoff"
    );
}

#[tokio::test]
async fn five_unavailable_attempts_publish_failed() {
    let root = TempDir::new().unwrap();
    let server = start_media_server().await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    let rig = media_rig(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;
    queue_one_attachment(&rig);
    let source = FakeSource::replying(|| Err(MediaFetchError::Unavailable));

    for attempt in 1..=4 {
        make_due(&config);
        rig.runtime
            .run_media_pass_for_test(&source, &CancellationToken::new())
            .await;
        assert_eq!(queued(&config).unwrap().attempts, attempt);
    }
    make_due(&config);
    rig.runtime
        .run_media_pass_for_test(&source, &CancellationToken::new())
        .await;

    assert_eq!(source.calls(), 5);
    assert!(queued(&config).is_none(), "the fifth failure is terminal");
    let (state, _) = local_slot_zero(&rig);
    assert_eq!(state, NetworkAttachmentState::Failed);
}

#[tokio::test]
async fn a_redelivered_event_does_not_reset_an_upload_row() {
    let root = TempDir::new().unwrap();
    let server = start_media_server().await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    let rig = media_rig(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;
    queue_one_attachment(&rig);
    // The transport is down, so the fetched object is prepared and linked but never uploaded.
    let offline = offline_runtime(&vault, &config, connector);
    offline
        .run_media_pass_for_test(&FakeSource::bytes(), &CancellationToken::new())
        .await;
    let before = queued(&config).expect("the row waits for its upload");
    assert_eq!(before.state, "upload");

    let mut redelivered = message_event(3, "m-media", "photo", one_attachment("media-1", 10));
    redelivered.payload["text"] = json!("photo again");
    assert_eq!(offline.event(&redelivered), Disposition::Ack);

    let after = queued(&config).unwrap();
    assert_eq!(after.state, "upload");
    assert_eq!(after.attachment_id, before.attachment_id);
}

#[tokio::test]
async fn a_restart_uploads_the_row_without_fetching_it_again() {
    let root = TempDir::new().unwrap();
    let server = start_media_server().await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    let first = media_rig(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;
    queue_one_attachment(&first);
    let offline = offline_runtime(&vault, &config, connector);
    offline
        .run_media_pass_for_test(&FakeSource::bytes(), &CancellationToken::new())
        .await;
    assert_eq!(queued(&config).unwrap().state, "upload");
    drop(offline);
    drop(first);

    let restarted = reopen_media_rig(&vault, &config, connector).await;
    let source = FakeSource::bytes();
    restarted
        .runtime
        .run_media_pass_for_test(&source, &CancellationToken::new())
        .await;

    assert_eq!(source.calls(), 0, "the stored row is not fetched again");
    assert!(queued(&config).is_none());
    let (state, _) = local_slot_zero(&restarted);
    assert_eq!(state, NetworkAttachmentState::Available);
}

#[tokio::test]
async fn a_closed_gate_means_no_fetch() {
    let root = TempDir::new().unwrap();
    let server = start_media_server().await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    let rig = media_rig(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;
    queue_one_attachment(&rig);
    rig.runtime.set_gate_open_for_test(false);
    let source = FakeSource::bytes();

    rig.runtime
        .run_media_pass_for_test(&source, &CancellationToken::new())
        .await;

    assert_eq!(source.calls(), 0);
    assert_eq!(queued(&config).unwrap().state, "fetch");
}

/// A fetch that never completes. Dropping it sets `dropped`, which is how the bridge sees a cancel.
struct StallSource {
    started: Arc<std::sync::atomic::AtomicBool>,
    dropped: Arc<std::sync::atomic::AtomicBool>,
    calls: AtomicUsize,
}

struct DropFlag(Arc<std::sync::atomic::AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl MediaSource for StallSource {
    fn fetch_media<'a>(
        &'a self,
        _network: &'a str,
        _account_id: &'a str,
        _media_ref: &'a str,
        _max_bytes: u64,
    ) -> impl Future<Output = Result<Zeroizing<Vec<u8>>, MediaFetchError>> + Send + 'a {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.started.store(true, Ordering::SeqCst);
        let guard = DropFlag(Arc::clone(&self.dropped));
        async move {
            let _guard = guard;
            std::future::pending::<Result<Zeroizing<Vec<u8>>, MediaFetchError>>().await
        }
    }
}

#[tokio::test]
async fn a_quota_refusal_publishes_quota_full_and_removes_the_row() {
    let root = TempDir::new().unwrap();
    let server = start_media_server_with_quota(1).await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    let rig = media_rig(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;
    queue_one_attachment(&rig);
    let source = FakeSource::bytes();

    rig.runtime
        .run_media_pass_for_test(&source, &CancellationToken::new())
        .await;

    assert!(queued(&config).is_none(), "the refused row is removed");
    assert_eq!(
        local_slot_zero(&rig).0,
        NetworkAttachmentState::QuotaFull,
        "the vault quota refusal is published"
    );
}

#[tokio::test]
async fn a_stalled_fetch_stops_promptly_when_the_pass_is_cancelled() {
    let root = TempDir::new().unwrap();
    let server = start_media_server().await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    let rig = media_rig(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;
    queue_one_attachment(&rig);
    let source = StallSource {
        started: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        dropped: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        calls: AtomicUsize::new(0),
    };
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    let started = Arc::clone(&source.started);
    let canceller = tokio::spawn(async move {
        while !started.load(Ordering::SeqCst) {
            sleep(Duration::from_millis(10)).await;
        }
        trigger.cancel();
    });

    timeout(
        Duration::from_secs(5),
        rig.runtime.run_media_pass_for_test(&source, &cancel),
    )
    .await
    .expect("the pass stopped promptly after cancellation");
    canceller.await.unwrap();

    assert_eq!(
        source.calls.load(Ordering::SeqCst),
        1,
        "no fetch after the cancel"
    );
    assert!(
        source.dropped.load(Ordering::SeqCst),
        "the stalled bridge fetch was dropped"
    );
    let row = queued(&config).expect("the row is resumable");
    assert_eq!(row.state, "fetch");
    assert_eq!(row.attempts, 0);
}

#[tokio::test]
async fn a_transient_publish_failure_is_delivered_after_a_reopen() {
    let root = TempDir::new().unwrap();
    let server = start_media_server().await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    let rig = media_rig(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;
    queue_one_attachment(&rig);
    rig.runtime.set_publish_faults_for_test(1);
    let refused = FakeSource::replying(|| Err(MediaFetchError::Bridge("not_found".into())));
    rig.runtime
        .run_media_pass_for_test(&refused, &CancellationToken::new())
        .await;

    let waiting = queued(&config).expect("the terminal state waits for a publish");
    assert_eq!(waiting.state, "publish");
    assert_eq!(local_slot_zero(&rig).0, NetworkAttachmentState::Pending);

    drop(rig);
    make_due(&config);
    let reopened = reopen_media_rig(&vault, &config, connector).await;
    let untouched = FakeSource::bytes();
    reopened
        .runtime
        .run_media_pass_for_test(&untouched, &CancellationToken::new())
        .await;

    assert_eq!(
        untouched.calls(),
        0,
        "the publish is retried without a fetch"
    );
    assert!(queued(&config).is_none());
    assert_eq!(local_slot_zero(&reopened).0, NetworkAttachmentState::Failed);
}

#[tokio::test]
async fn the_due_rows_read_uses_the_queue_index() {
    let root = TempDir::new().unwrap();
    let server = start_media_server().await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    let rig = media_rig(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;

    let plan = rig.runtime.due_rows_plan_for_test();
    assert!(
        plan.iter()
            .any(|step| step.contains("USING INDEX pending_media_due")),
        "{plan:?}"
    );
    assert!(
        !plan
            .iter()
            .any(|step| step.starts_with("SCAN pending_media")),
        "{plan:?}"
    );
}

/// A registered, sealed connector on a storage-backed server, with the fixtures the crash tests use.
struct MediaFixture {
    server: Server,
    vault: Vault,
    reader: Client,
    owner_token: String,
    connector: DeviceId,
    connector_token: String,
    config: WorkerConfig,
}

async fn media_fixture(root: &TempDir, server: Server) -> MediaFixture {
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    MediaFixture {
        server,
        vault,
        reader,
        owner_token,
        connector,
        connector_token,
        config,
    }
}

/// Registers and seals the fixture's connector and opens it with its gate open.
async fn open_media(fixture: &MediaFixture) -> MediaRig {
    media_rig(
        &fixture.server,
        &fixture.vault,
        &fixture.config,
        (&fixture.reader, &fixture.owner_token),
        fixture.connector,
        &fixture.connector_token,
    )
    .await
}

fn media_message_id() -> peppy_domain::MessageId {
    peppy_client_core::networks::payload::network_message_id(NETWORK, ACCOUNT, "c-1", "m-media")
}

#[tokio::test]
async fn a_crash_after_the_link_resumes_without_a_second_fetch() {
    let root = TempDir::new().unwrap();
    let fixture = media_fixture(&root, start_media_server().await).await;
    let rig = open_media(&fixture).await;
    queue_one_attachment(&rig);
    rig.runtime
        .set_crash_point_for_test(Some(CrashPoint::AfterLink));
    let first = FakeSource::bytes();
    rig.runtime
        .run_media_pass_for_test(&first, &CancellationToken::new())
        .await;
    assert_eq!(first.calls(), 1);
    assert_eq!(
        queued(&fixture.config).unwrap().state,
        "fetch",
        "the crash left the link but not the row's progress"
    );
    drop(rig);

    let reopened = reopen_media_rig(&fixture.vault, &fixture.config, fixture.connector).await;
    let second = FakeSource::bytes();
    reopened
        .runtime
        .run_media_pass_for_test(&second, &CancellationToken::new())
        .await;

    assert_eq!(
        second.calls(),
        0,
        "the existing link is uploaded, not fetched again"
    );
    assert!(queued(&fixture.config).is_none());
    let (state, attachment_id) = local_slot_zero(&reopened);
    assert_eq!(state, NetworkAttachmentState::Available);
    let bytes = reopened
        .runtime
        .attachment_bytes_for_test(&attachment_id.unwrap())
        .unwrap();
    assert_eq!(bytes, MEDIA_BYTES);
}

#[tokio::test]
async fn a_crash_after_the_capture_publishes_once_and_resumes_without_a_fetch() {
    let root = TempDir::new().unwrap();
    let fixture = media_fixture(&root, start_media_server().await).await;
    let rig = open_media(&fixture).await;
    queue_one_attachment(&rig);
    rig.runtime
        .set_crash_point_for_test(Some(CrashPoint::AfterCapture));
    let first = FakeSource::bytes();
    rig.runtime
        .run_media_pass_for_test(&first, &CancellationToken::new())
        .await;
    assert_eq!(first.calls(), 1);
    assert_eq!(local_slot_zero(&rig).0, NetworkAttachmentState::Available);
    assert!(
        queued(&fixture.config).is_some(),
        "the row outlived the crash"
    );
    drop(rig);

    let reopened = reopen_media_rig(&fixture.vault, &fixture.config, fixture.connector).await;
    let second = FakeSource::bytes();
    reopened
        .runtime
        .run_media_pass_for_test(&second, &CancellationToken::new())
        .await;

    assert_eq!(second.calls(), 0);
    assert!(queued(&fixture.config).is_none());
    let (state, attachment_id) = local_slot_zero(&reopened);
    assert_eq!(state, NetworkAttachmentState::Available);
    let bytes = reopened
        .runtime
        .attachment_bytes_for_test(&attachment_id.unwrap())
        .unwrap();
    assert_eq!(bytes, MEDIA_BYTES);
}

#[tokio::test]
async fn a_redelivered_finished_slot_is_not_queued_again() {
    let root = TempDir::new().unwrap();
    let fixture = media_fixture(&root, start_media_server().await).await;
    let rig = open_media(&fixture).await;
    queue_one_attachment(&rig);
    let first = FakeSource::bytes();
    rig.runtime
        .run_media_pass_for_test(&first, &CancellationToken::new())
        .await;
    assert_eq!(local_slot_zero(&rig).0, NetworkAttachmentState::Available);

    let redelivered = message_event(3, "m-media", "photo", one_attachment("media-1", 10));
    assert_eq!(rig.runtime.event(&redelivered), Disposition::Ack);
    assert!(
        queued(&fixture.config).is_none(),
        "a finished slot is not requeued"
    );

    let again = FakeSource::bytes();
    rig.runtime
        .run_media_pass_for_test(&again, &CancellationToken::new())
        .await;
    assert_eq!(again.calls(), 0);
}

#[tokio::test]
async fn a_refused_terminal_upload_releases_its_link_and_prepared_object() {
    let root = TempDir::new().unwrap();
    let fixture = media_fixture(&root, start_media_server_with_quota(1).await).await;
    // Registers and seals the connector; the live runtime is not needed past this point.
    drop(open_media(&fixture).await);
    // Transport down: the object is prepared and linked, and every upload waits.
    let offline = offline_runtime(&fixture.vault, &fixture.config, fixture.connector);
    assert_eq!(
        offline.event(&message_event(
            2,
            "m-media",
            "photo",
            one_attachment("media-1", 10)
        )),
        Disposition::Ack
    );
    offline
        .run_media_pass_for_test(&FakeSource::bytes(), &CancellationToken::new())
        .await;
    let prepared = queued(&fixture.config)
        .unwrap()
        .attachment_id
        .expect("the row is linked to a prepared object");
    assert!(offline.attachment_exists_for_test(&prepared));
    drop(offline);

    // The live server refuses the upload for the vault quota.
    let rig = reopen_media_rig(&fixture.vault, &fixture.config, fixture.connector).await;
    rig.runtime
        .run_media_pass_for_test(&FakeSource::bytes(), &CancellationToken::new())
        .await;

    assert!(queued(&fixture.config).is_none());
    assert_eq!(local_slot_zero(&rig).0, NetworkAttachmentState::QuotaFull);
    assert!(
        !rig.runtime.has_network_link_for_test(media_message_id(), 0),
        "the slot link is released"
    );
    assert!(
        !rig.runtime.attachment_exists_for_test(&prepared),
        "the unuploaded prepared object is discarded"
    );
}

/// Ends in a terminal error in the same poll that cancels the pass: the pass must not publish.
struct CancelThenRefuse {
    cancel: CancellationToken,
    calls: AtomicUsize,
}

impl MediaSource for CancelThenRefuse {
    fn fetch_media<'a>(
        &'a self,
        _network: &'a str,
        _account_id: &'a str,
        _media_ref: &'a str,
        _max_bytes: u64,
    ) -> impl Future<Output = Result<Zeroizing<Vec<u8>>, MediaFetchError>> + Send + 'a {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let cancel = self.cancel.clone();
        async move {
            cancel.cancel();
            Err(MediaFetchError::Bridge("not_found".into()))
        }
    }
}

#[tokio::test]
async fn a_cancel_in_the_same_poll_as_a_terminal_fetch_error_publishes_nothing() {
    let root = TempDir::new().unwrap();
    let fixture = media_fixture(&root, start_media_server().await).await;
    let rig = open_media(&fixture).await;
    queue_one_attachment(&rig);
    let cancel = CancellationToken::new();
    let source = CancelThenRefuse {
        cancel: cancel.clone(),
        calls: AtomicUsize::new(0),
    };

    rig.runtime.run_media_pass_for_test(&source, &cancel).await;

    assert_eq!(source.calls.load(Ordering::SeqCst), 1);
    let row = queued(&fixture.config).expect("the terminal decision waits for a live pass");
    assert_eq!(row.state, "fetch");
    assert_eq!(row.attempts, 0);
    assert_eq!(local_slot_zero(&rig).0, NetworkAttachmentState::Pending);
}

#[tokio::test]
async fn stopping_the_run_sends_media_cancel_for_a_stalled_bridge_fetch() {
    let root = TempDir::new().unwrap();
    let fixture = media_fixture(&root, start_media_server().await).await;
    // Registers and seals the connector; the run loop below opens its own gate.
    drop(open_media(&fixture).await);
    let runtime = Arc::new(open_runtime(
        &fixture.vault,
        &fixture.config,
        fixture.connector,
    ));
    let rig = Rig::new();
    let bridge = rig.supervisor();
    bridge
        .bind(Arc::clone(&runtime) as Arc<dyn InboundSink>)
        .await;
    let bridge_stop = CancellationToken::new();
    let bridge_task = tokio::spawn(Arc::clone(&bridge).run(bridge_stop.clone()));
    let run_stop = CancellationToken::new();
    let run_task = tokio::spawn(Arc::clone(&runtime).run(Arc::clone(&bridge), run_stop.clone()));
    let mut stream = accept_hello(&rig.listener).await;

    timeout(CONVERGE, async {
        while runtime.event(&conversation_event(1)) != Disposition::Ack {
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("the run loop never opened the gate");
    assert_eq!(
        runtime.event(&message_event(
            2,
            "m-media",
            "photo",
            one_attachment("media-1", 10)
        )),
        Disposition::Ack
    );
    // The next pass asks the peer for the bytes, and the peer never answers.
    expect_frame(&mut stream, CONVERGE, |body| {
        matches!(body, Body::MediaFetch(_))
    })
    .await;

    run_stop.cancel();
    timeout(PEER_WAIT * 3, run_task).await.unwrap().unwrap();
    expect_frame(&mut stream, PEER_WAIT, |body| {
        matches!(body, Body::MediaCancel(_))
    })
    .await;
    let row = queued(&fixture.config).expect("the row is resumable");
    assert_eq!(row.state, "fetch");
    assert_eq!(row.attempts, 0);

    bridge_stop.cancel();
    timeout(PEER_WAIT * 3, bridge_task).await.unwrap().unwrap();
}

#[tokio::test]
async fn genuine_media_overflow_keeps_the_session_during_another_fetch() {
    let root = TempDir::new().unwrap();
    let fixture = media_fixture(&root, start_media_server().await).await;
    let media = open_media(&fixture).await;
    media.runtime.set_pending_media_limit(1);
    queue_one_attachment(&media);
    let bridge = media._rig.supervisor();
    bridge
        .bind(Arc::clone(&media.runtime) as Arc<dyn InboundSink>)
        .await;
    let bridge_stop = CancellationToken::new();
    let bridge_task = tokio::spawn(Arc::clone(&bridge).run(bridge_stop.clone()));
    let mut stream = accept_hello(&media._rig.listener).await;
    timeout(PEER_WAIT, async {
        while !bridge.connected() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the supervisor installed the authenticated peer");
    let fetch_stop = CancellationToken::new();
    let fetch_task = tokio::spawn({
        let runtime = Arc::clone(&media.runtime);
        let bridge = Arc::clone(&bridge);
        let stop = fetch_stop.clone();
        async move {
            runtime
                .run_media_pass_for_test(bridge.as_ref(), &stop)
                .await
        }
    });
    expect_frame(&mut stream, PEER_WAIT, |body| {
        matches!(body, Body::MediaFetch(_))
    })
    .await;
    write_frame(
        &mut stream,
        &unsolicited(Body::Event(message_event(
            3,
            "overflow",
            "photo",
            one_attachment("overflow-ref", 10),
        ))),
    )
    .await;
    assert!(matches!(read_frame(&mut stream).await.body, Body::Ack(_)));
    assert_eq!(media.runtime.acked_through(), Some(3));
    assert!(!fetch_task.is_finished(), "the in-flight fetch survived");
    fetch_stop.cancel();
    timeout(PEER_WAIT, fetch_task).await.unwrap().unwrap();
    bridge_stop.cancel();
    timeout(PEER_WAIT, bridge_task).await.unwrap().unwrap();
}

#[tokio::test]
async fn a_finalized_object_survives_an_expired_reservation_without_a_put() {
    let root = TempDir::new().unwrap();
    let fixture = media_fixture(&root, start_media_server().await).await;
    let rig = open_media(&fixture).await;
    queue_one_attachment(&rig);
    // The object is stored and finalized on the server, but the connector never marks it.
    rig.runtime
        .set_crash_point_for_test(Some(CrashPoint::AfterFinalize));
    let first = FakeSource::bytes();
    rig.runtime
        .run_media_pass_for_test(&first, &CancellationToken::new())
        .await;
    assert_eq!(first.calls(), 1);
    let attachment_id = queued(&fixture.config)
        .unwrap()
        .attachment_id
        .expect("the row is linked to its prepared object");
    drop(rig);

    // The reservation is now past its expiry; the server keeps it finalized.
    let expired = sqlx::query(
        "UPDATE upload_reservations SET expires_at = now() - interval '2 hours' WHERE attachment_id = $1",
    )
    .bind(Uuid::parse_str(&attachment_id).unwrap())
    .execute(&fixture.server.pool)
    .await
    .unwrap();
    assert_eq!(expired.rows_affected(), 1);

    let reopened = reopen_media_rig(&fixture.vault, &fixture.config, fixture.connector).await;
    let second = FakeSource::bytes();
    reopened
        .runtime
        .run_media_pass_for_test(&second, &CancellationToken::new())
        .await;

    assert_eq!(second.calls(), 0);
    assert!(queued(&fixture.config).is_none());
    let (state, id) = local_slot_zero(&reopened);
    assert_eq!(state, NetworkAttachmentState::Available);
    let bytes = reopened
        .runtime
        .attachment_bytes_for_test(&id.unwrap())
        .unwrap();
    assert_eq!(bytes, MEDIA_BYTES);
}

/// A connector whose linked, unuploaded object meets a vault quota that refuses it: the live upload
/// is the terminal refusal `QuotaFull`. Returns the fixture and the prepared attachment id.
async fn quota_refusal_ready(root: &TempDir) -> (MediaFixture, String) {
    let fixture = media_fixture(root, start_media_server_with_quota(1).await).await;
    // Registers and seals the connector; the offline runtime below does the rest.
    drop(open_media(&fixture).await);
    let offline = offline_runtime(&fixture.vault, &fixture.config, fixture.connector);
    assert_eq!(
        offline.event(&message_event(
            2,
            "m-media",
            "photo",
            one_attachment("media-1", 10)
        )),
        Disposition::Ack
    );
    offline
        .run_media_pass_for_test(&FakeSource::bytes(), &CancellationToken::new())
        .await;
    let prepared = queued(&fixture.config)
        .unwrap()
        .attachment_id
        .expect("the row is linked to a prepared object");
    (fixture, prepared)
}

#[tokio::test]
async fn a_stop_after_the_unlink_resumes_the_terminal_publication_once() {
    let root = TempDir::new().unwrap();
    let (fixture, prepared) = quota_refusal_ready(&root).await;
    let rig = reopen_media_rig(&fixture.vault, &fixture.config, fixture.connector).await;
    rig.runtime
        .set_crash_point_for_test(Some(CrashPoint::AfterRelease));
    rig.runtime
        .run_media_pass_for_test(&FakeSource::bytes(), &CancellationToken::new())
        .await;

    let durable = queued(&fixture.config).expect("the terminal decision is durable");
    assert_eq!(durable.state, "publish");
    assert_eq!(durable.publish_state.as_deref(), Some("quota_full"));
    assert!(
        !durable.cleanup_pending,
        "the cleanup completed before the stop"
    );
    assert!(!rig.runtime.has_network_link_for_test(media_message_id(), 0));
    assert!(!rig.runtime.attachment_exists_for_test(&prepared));
    assert_eq!(local_slot_zero(&rig).0, NetworkAttachmentState::Pending);
    assert_eq!(rig.runtime.captures_for_test(), 0);
    drop(rig);

    let reopened = reopen_media_rig(&fixture.vault, &fixture.config, fixture.connector).await;
    let source = FakeSource::bytes();
    reopened
        .runtime
        .run_media_pass_for_test(&source, &CancellationToken::new())
        .await;

    assert_eq!(source.calls(), 0, "no refetch");
    assert!(queued(&fixture.config).is_none());
    assert_eq!(
        local_slot_zero(&reopened).0,
        NetworkAttachmentState::QuotaFull
    );
    assert_eq!(
        reopened.runtime.captures_for_test(),
        1,
        "one terminal publication"
    );
    assert!(
        !reopened
            .runtime
            .has_network_link_for_test(media_message_id(), 0)
    );
}

#[tokio::test]
async fn a_cleanup_error_after_the_unlink_is_retried_to_one_terminal_publication() {
    let root = TempDir::new().unwrap();
    let (fixture, prepared) = quota_refusal_ready(&root).await;
    let rig = reopen_media_rig(&fixture.vault, &fixture.config, fixture.connector).await;
    rig.runtime.set_release_fault_for_test(1);
    rig.runtime
        .run_media_pass_for_test(&FakeSource::bytes(), &CancellationToken::new())
        .await;

    let durable = queued(&fixture.config).expect("the decision is kept while cleanup fails");
    assert_eq!(durable.state, "publish");
    assert_eq!(durable.publish_state.as_deref(), Some("quota_full"));
    assert!(durable.cleanup_pending, "the cleanup is still owed");
    assert!(
        !rig.runtime.has_network_link_for_test(media_message_id(), 0),
        "the unlink happened"
    );
    assert!(!rig.runtime.attachment_exists_for_test(&prepared));
    assert_eq!(local_slot_zero(&rig).0, NetworkAttachmentState::Pending);
    assert_eq!(rig.runtime.captures_for_test(), 0);
    drop(rig);

    make_due(&fixture.config);
    let reopened = reopen_media_rig(&fixture.vault, &fixture.config, fixture.connector).await;
    let source = FakeSource::bytes();
    reopened
        .runtime
        .run_media_pass_for_test(&source, &CancellationToken::new())
        .await;

    assert_eq!(source.calls(), 0);
    assert!(queued(&fixture.config).is_none());
    assert_eq!(
        local_slot_zero(&reopened).0,
        NetworkAttachmentState::QuotaFull
    );
    assert_eq!(reopened.runtime.captures_for_test(), 1);
    assert!(
        !reopened
            .runtime
            .has_network_link_for_test(media_message_id(), 0)
    );
}

#[tokio::test]
async fn a_terminal_capture_with_a_lost_row_delete_is_not_published_twice() {
    let root = TempDir::new().unwrap();
    let (fixture, _prepared) = quota_refusal_ready(&root).await;
    let rig = reopen_media_rig(&fixture.vault, &fixture.config, fixture.connector).await;
    rig.runtime
        .set_crash_point_for_test(Some(CrashPoint::AfterTerminalCapture));
    rig.runtime
        .run_media_pass_for_test(&FakeSource::bytes(), &CancellationToken::new())
        .await;

    let durable = queued(&fixture.config).expect("the row delete was lost");
    assert_eq!(durable.state, "publish");
    assert_eq!(
        local_slot_zero(&rig).0,
        NetworkAttachmentState::QuotaFull,
        "the capture committed"
    );
    assert_eq!(rig.runtime.captures_for_test(), 1);
    drop(rig);

    let reopened = reopen_media_rig(&fixture.vault, &fixture.config, fixture.connector).await;
    let source = FakeSource::bytes();
    reopened
        .runtime
        .run_media_pass_for_test(&source, &CancellationToken::new())
        .await;

    assert_eq!(source.calls(), 0);
    assert!(
        queued(&fixture.config).is_none(),
        "the lost delete is completed"
    );
    assert_eq!(
        local_slot_zero(&reopened).0,
        NetworkAttachmentState::QuotaFull
    );
    assert_eq!(
        reopened.runtime.captures_for_test(),
        0,
        "the committed terminal state is recognised; nothing is published again"
    );
    assert!(
        !reopened
            .runtime
            .has_network_link_for_test(media_message_id(), 0)
    );
}

#[tokio::test]
async fn a_rejected_decision_write_leaves_the_link_and_ciphertext_and_captures_nothing() {
    let root = TempDir::new().unwrap();
    let (fixture, prepared) = quota_refusal_ready(&root).await;
    // Reject only the write that records the terminal decision.
    keyed_state(&fixture.config)
        .execute_batch(
            "CREATE TRIGGER reject_publish BEFORE UPDATE OF state ON pending_media
             WHEN NEW.state = 'publish' BEGIN SELECT RAISE(ABORT, 'injected'); END;",
        )
        .unwrap();
    let rig = reopen_media_rig(&fixture.vault, &fixture.config, fixture.connector).await;
    rig.runtime
        .run_media_pass_for_test(&FakeSource::bytes(), &CancellationToken::new())
        .await;

    assert_eq!(
        queued(&fixture.config).unwrap().state,
        "upload",
        "the row is as it was"
    );
    assert!(
        rig.runtime.has_network_link_for_test(media_message_id(), 0),
        "the link stays"
    );
    assert_eq!(
        rig.runtime.attachment_bytes_for_test(&prepared).unwrap(),
        MEDIA_BYTES,
        "the ciphertext stays intact"
    );
    assert_eq!(rig.runtime.captures_for_test(), 0);
    assert_eq!(local_slot_zero(&rig).0, NetworkAttachmentState::Pending);
    drop(rig);

    keyed_state(&fixture.config)
        .execute_batch("DROP TRIGGER reject_publish;")
        .unwrap();
    let reopened = reopen_media_rig(&fixture.vault, &fixture.config, fixture.connector).await;
    let source = FakeSource::bytes();
    reopened
        .runtime
        .run_media_pass_for_test(&source, &CancellationToken::new())
        .await;

    assert_eq!(source.calls(), 0, "no second fetch");
    assert!(queued(&fixture.config).is_none());
    assert_eq!(
        local_slot_zero(&reopened).0,
        NetworkAttachmentState::QuotaFull
    );
    assert_eq!(
        reopened.runtime.captures_for_test(),
        1,
        "exactly one QuotaFull"
    );
    assert!(
        !reopened
            .runtime
            .has_network_link_for_test(media_message_id(), 0)
    );
    assert!(!reopened.runtime.attachment_exists_for_test(&prepared));
}

#[tokio::test]
async fn a_failed_discard_keeps_the_owed_object_and_publishes_nothing_terminal() {
    let root = TempDir::new().unwrap();
    let (fixture, prepared) = quota_refusal_ready(&root).await;
    // A deterministic removal failure: a directory sits where the ciphertext file is, so the file
    // removal fails on its file type, not on a permission check.
    let cipher_file = fixture
        .config
        .state_dir
        .join("vault.sqlite.media")
        .join("cipher")
        .join(format!("{prepared}.ppss"));
    let rig = reopen_media_rig(&fixture.vault, &fixture.config, fixture.connector).await;
    fs::remove_file(&cipher_file).unwrap();
    fs::create_dir(&cipher_file).unwrap();
    rig.runtime
        .run_media_pass_for_test(&FakeSource::bytes(), &CancellationToken::new())
        .await;

    let owed = queued(&fixture.config).expect("the cleanup is still owed");
    assert_eq!(owed.state, "publish");
    assert!(owed.cleanup_pending);
    assert_eq!(owed.attachment_id.as_deref(), Some(prepared.as_str()));
    assert!(
        !rig.runtime.has_network_link_for_test(media_message_id(), 0),
        "the unlink happened"
    );
    assert_eq!(rig.runtime.captures_for_test(), 0);
    assert_eq!(local_slot_zero(&rig).0, NetworkAttachmentState::Pending);
}

#[tokio::test]
async fn a_failed_discard_is_retried_until_the_prepared_object_is_gone() {
    let root = TempDir::new().unwrap();
    let (fixture, prepared) = quota_refusal_ready(&root).await;
    // A deterministic removal failure: a directory sits where the ciphertext file is, so the file
    // removal fails on its file type, not on a permission check.
    let cipher_file = fixture
        .config
        .state_dir
        .join("vault.sqlite.media")
        .join("cipher")
        .join(format!("{prepared}.ppss"));
    let cipher_bytes = fs::read(&cipher_file).unwrap();
    let rig = reopen_media_rig(&fixture.vault, &fixture.config, fixture.connector).await;
    fs::remove_file(&cipher_file).unwrap();
    fs::create_dir(&cipher_file).unwrap();
    rig.runtime
        .run_media_pass_for_test(&FakeSource::bytes(), &CancellationToken::new())
        .await;

    let owed = queued(&fixture.config).expect("the cleanup is still owed");
    assert_eq!(owed.state, "publish");
    assert!(owed.cleanup_pending);
    assert_eq!(owed.attachment_id.as_deref(), Some(prepared.as_str()));
    assert!(
        !rig.runtime.has_network_link_for_test(media_message_id(), 0),
        "the unlink happened"
    );
    assert_eq!(rig.runtime.captures_for_test(), 0);
    drop(rig);

    fs::remove_dir(&cipher_file).unwrap();
    fs::write(&cipher_file, &cipher_bytes).unwrap();
    make_due(&fixture.config);
    let reopened = reopen_media_rig(&fixture.vault, &fixture.config, fixture.connector).await;
    reopened
        .runtime
        .run_media_pass_for_test(&FakeSource::bytes(), &CancellationToken::new())
        .await;

    assert!(queued(&fixture.config).is_none());
    assert!(!cipher_file.exists(), "the ciphertext file is gone");
    assert_eq!(
        cleanup_intents_for_test(&fixture.config, &prepared),
        0,
        "the cleanup intent is gone"
    );
    assert!(
        !reopened.runtime.attachment_exists_for_test(&prepared),
        "the object is gone"
    );
    assert_eq!(reopened.runtime.captures_for_test(), 1);
    assert_eq!(
        local_slot_zero(&reopened).0,
        NetworkAttachmentState::QuotaFull
    );
}

#[tokio::test]
async fn an_uploaded_object_at_the_attempt_ceiling_survives_failed_link_reads() {
    let root = TempDir::new().unwrap();
    let fixture = media_fixture(&root, start_media_server().await).await;
    let rig = open_media(&fixture).await;
    queue_one_attachment(&rig);
    // The upload completes and the descriptor is stored, but the publish fails.
    rig.runtime.set_publish_faults_for_test(1);
    rig.runtime
        .run_media_pass_for_test(&FakeSource::bytes(), &CancellationToken::new())
        .await;
    let stored = queued(&fixture.config).expect("the publish waits");
    assert_eq!(stored.state, "publish");
    let attachment_id = stored
        .attachment_id
        .expect("the uploaded object is recorded");
    // A restart finds the row back in `upload`, one attempt from its ceiling. Both link-state reads
    // fail, and the attempt must not turn into a discard.
    keyed_state(&fixture.config)
        .execute(
            "UPDATE pending_media SET state = 'upload', attempts = 4, publish_state = NULL, next_attempt_ms = 0",
            [],
        )
        .unwrap();
    rig.runtime.set_link_state_faults_for_test(2);
    for _ in 0..2 {
        make_due(&fixture.config);
        rig.runtime
            .run_media_pass_for_test(&FakeSource::bytes(), &CancellationToken::new())
            .await;
        let row = queued(&fixture.config).expect("fail closed: the row stays");
        assert_eq!(row.state, "upload");
        assert_eq!(row.attempts, 4);
        assert!(
            rig.runtime.attachment_exists_for_test(&attachment_id),
            "the upload survives"
        );
        assert!(
            rig.runtime.has_network_link_for_test(media_message_id(), 0),
            "the link survives"
        );
    }

    make_due(&fixture.config);
    let source = FakeSource::bytes();
    rig.runtime
        .run_media_pass_for_test(&source, &CancellationToken::new())
        .await;

    assert_eq!(source.calls(), 0, "no refetch");
    assert!(queued(&fixture.config).is_none());
    assert_eq!(
        local_slot_zero(&rig),
        (
            NetworkAttachmentState::Available,
            Some(attachment_id.clone())
        ),
        "the descriptor is published"
    );
    assert_eq!(
        rig.runtime
            .attachment_bytes_for_test(&attachment_id)
            .unwrap(),
        MEDIA_BYTES
    );
    assert_eq!(
        rig.runtime.available_captures_for_test(),
        1,
        "exactly one Available"
    );
}

#[tokio::test]
async fn a_failed_read_at_a_terminal_decision_keeps_the_row_then_publishes_failed_once() {
    let root = TempDir::new().unwrap();
    let fixture = media_fixture(&root, start_media_server().await).await;
    let rig = open_media(&fixture).await;
    queue_one_attachment(&rig);
    keyed_state(&fixture.config)
        .execute("UPDATE pending_media SET attempts = 4", [])
        .unwrap();
    rig.runtime.set_link_state_faults_for_test(1);
    let refused = FakeSource::replying(|| Err(MediaFetchError::Bridge("not_found".into())));
    rig.runtime
        .run_media_pass_for_test(&refused, &CancellationToken::new())
        .await;

    let kept = queued(&fixture.config).expect("fail closed: no terminal decision on a failed read");
    assert_eq!(kept.state, "fetch");
    assert_eq!(kept.attempts, 4);
    assert_eq!(local_slot_zero(&rig).0, NetworkAttachmentState::Pending);

    make_due(&fixture.config);
    rig.runtime
        .run_media_pass_for_test(&refused, &CancellationToken::new())
        .await;
    assert!(queued(&fixture.config).is_none());
    assert_eq!(local_slot_zero(&rig).0, NetworkAttachmentState::Failed);
    assert_eq!(rig.runtime.captures_for_test(), 1);
}

#[tokio::test]
async fn an_owed_discard_of_an_object_uploaded_since_the_decision_publishes_available() {
    let root = TempDir::new().unwrap();
    let fixture = media_fixture(&root, start_media_server().await).await;
    let rig = open_media(&fixture).await;
    queue_one_attachment(&rig);
    // The upload completes and stores its descriptor, but the publish fails.
    rig.runtime.set_publish_faults_for_test(1);
    rig.runtime
        .run_media_pass_for_test(&FakeSource::bytes(), &CancellationToken::new())
        .await;
    let attachment_id = queued(&fixture.config)
        .unwrap()
        .attachment_id
        .expect("the uploaded object is recorded");
    // A terminal decision recorded while the object was unuploaded is now stale: it owes a discard
    // of an uploaded object. The cleanup must keep the object and publish its descriptor.
    keyed_state(&fixture.config)
        .execute(
            "UPDATE pending_media SET publish_state = 'quota_full', cleanup_pending = 1",
            [],
        )
        .unwrap();
    make_due(&fixture.config);
    let source = FakeSource::bytes();
    rig.runtime
        .run_media_pass_for_test(&source, &CancellationToken::new())
        .await;

    assert_eq!(source.calls(), 0);
    assert!(queued(&fixture.config).is_none());
    assert_eq!(
        local_slot_zero(&rig),
        (
            NetworkAttachmentState::Available,
            Some(attachment_id.clone())
        ),
        "the uploaded descriptor is published, not replaced by QuotaFull"
    );
    assert_eq!(rig.runtime.captures_for_test(), 0, "no terminal capture");
    assert_eq!(rig.runtime.available_captures_for_test(), 1);
    assert_eq!(
        rig.runtime
            .attachment_bytes_for_test(&attachment_id)
            .unwrap(),
        MEDIA_BYTES,
        "the ciphertext survives"
    );
}

#[tokio::test]
async fn an_applied_event_is_acked_and_its_cursor_and_media_survive_a_reopen() {
    let server = start_server(AccessMode::Full).await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let root = TempDir::new().unwrap();
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);

    let running = start_connector(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;
    let attachment = json!([{
        "slot": 0, "mediaRef": "media-1", "mediaType": "image/png", "name": "a.png", "byteSize": 10
    }]);
    assert_eq!(
        running
            .runtime
            .event(&message_event(2, "m-1", "hello", attachment)),
        Disposition::Ack
    );
    assert_eq!(running.runtime.acked_through(), Some(2));
    running.stop().await;

    let reopened = open_runtime(&vault, &config, connector);
    assert_eq!(reopened.acked_through(), Some(2));
    let media = pending_media(&config);
    assert_eq!(media.len(), 1, "one attachment, one media ref");
    assert_eq!(media[0].1, 0);
    assert_eq!(media[0].2, "media-1");
}

#[tokio::test]
async fn a_failed_local_write_holds_the_event_and_leaves_the_cursor_alone() {
    let server = start_server(AccessMode::Full).await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let root = TempDir::new().unwrap();
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);

    let running = start_connector(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;
    let cursor = running.runtime.acked_through();
    keyed_state(&config)
        .execute_batch("DROP TABLE pending_media")
        .unwrap();

    let attachment = json!([{
        "slot": 0, "mediaRef": "media-2", "mediaType": "image/png", "name": "b.png", "byteSize": 10
    }]);
    let disposition = running
        .runtime
        .event(&message_event(3, "m-3", "held", attachment));

    assert_eq!(disposition, Disposition::Hold);
    assert_eq!(
        running.runtime.acked_through(),
        cursor,
        "a held event is not acknowledged"
    );
    running.stop().await;
}

#[tokio::test]
async fn a_rejected_payload_is_acknowledged_without_a_media_ref() {
    let server = start_server(AccessMode::Full).await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let root = TempDir::new().unwrap();
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    let running = start_connector(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;

    let mut poison = message_event(2, "m-2", "x", json!([]));
    poison.payload["unexpectedField"] = json!(true);

    assert_eq!(running.runtime.event(&poison), Disposition::Ack);
    assert_eq!(running.runtime.acked_through(), Some(2));
    assert!(pending_media(&config).is_empty());
    running.stop().await;
}

#[tokio::test]
async fn bridge_account_states_are_mirrored_and_survive_a_reopen() {
    let server = start_server(AccessMode::Full).await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let root = TempDir::new().unwrap();
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    let mut running = start_connector(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;

    write_frame(
        &mut running.stream,
        &unsolicited(Body::AccountState(account_state(
            ConnectorAccountState::Connected,
        ))),
    )
    .await;
    timeout(CONVERGE, async {
        while running.runtime.accounts().await.is_empty() {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the account state was never mirrored");
    let accounts = running.runtime.accounts().await;
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].account_id, ACCOUNT);
    assert_eq!(accounts[0].display_name, "Alice");
    assert_eq!(accounts[0].state, ConnectorAccountState::Connected);
    running.stop().await;

    let reopened = open_runtime(&vault, &config, connector);
    assert_eq!(reopened.accounts().await, accounts);
}

#[test]
fn the_connector_state_file_is_encrypted_at_rest() {
    let dir = TempDir::new().unwrap();
    let config = config(dir.path(), "http://127.0.0.1:9");
    let vault = new_vault();
    let device = DeviceId(Uuid::new_v4());
    seal_connector(&vault, &config, device, "token");
    drop(open_runtime(&vault, &config, device));

    let bytes = fs::read(state_db(&config)).unwrap();

    assert!(
        !bytes.starts_with(b"SQLite format 3\0"),
        "the header is encrypted"
    );
    assert!(
        !bytes
            .windows(b"accounts".len())
            .any(|window| window == b"accounts"),
        "the schema is not readable in the file"
    );
}

#[test]
fn a_wrong_state_key_cannot_read_the_connector_state() {
    let dir = TempDir::new().unwrap();
    let config = config(dir.path(), "http://127.0.0.1:9");
    let vault = new_vault();
    let device = DeviceId(Uuid::new_v4());
    seal_connector(&vault, &config, device, "token");
    drop(open_runtime(&vault, &config, device));
    let count = "SELECT COUNT(*) FROM sqlite_master";

    let wrong = keyed_state_with(&config, &[8; 32]);
    assert!(
        wrong
            .query_row(count, [], |row| row.get::<_, i64>(0))
            .is_err()
    );
    let unkeyed = Connection::open(state_db(&config)).unwrap();
    assert!(
        unkeyed
            .query_row(count, [], |row| row.get::<_, i64>(0))
            .is_err()
    );
    let right = keyed_state(&config);
    assert!(
        right
            .query_row(count, [], |row| row.get::<_, i64>(0))
            .is_ok()
    );
}

#[test]
fn a_symlinked_connector_state_is_refused() {
    let dir = TempDir::new().unwrap();
    let config = config(dir.path(), "http://127.0.0.1:9");
    let vault = new_vault();
    let device = DeviceId(Uuid::new_v4());
    seal_connector(&vault, &config, device, "token");
    drop(open_runtime(&vault, &config, device));
    let real = config.state_dir.join("real-state.sqlite");
    fs::rename(state_db(&config), &real).unwrap();
    symlink(&real, state_db(&config)).unwrap();

    let result = VaultRuntime::open_existing(&config, config.state_dir.clone(), vault.id, device);

    assert!(result.is_err(), "a symlinked state file is refused");
}

#[test]
fn a_hard_linked_connector_state_is_refused() {
    let dir = TempDir::new().unwrap();
    let config = config(dir.path(), "http://127.0.0.1:9");
    let vault = new_vault();
    let device = DeviceId(Uuid::new_v4());
    seal_connector(&vault, &config, device, "token");
    drop(open_runtime(&vault, &config, device));
    fs::hard_link(
        state_db(&config),
        config.state_dir.join("second-name.sqlite"),
    )
    .unwrap();

    let result = VaultRuntime::open_existing(&config, config.state_dir.clone(), vault.id, device);

    assert!(result.is_err(), "a hard-linked state file is refused");
}

#[tokio::test]
async fn pending_media_past_the_cap_is_settled_before_ack() {
    let server = start_server(AccessMode::Full).await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let root = TempDir::new().unwrap();
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    let running = start_connector(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;
    running.runtime.set_pending_media_limit(2);

    let attachments = json!([
        { "slot": 0, "mediaRef": "media-0", "mediaType": "image/png", "name": "0.png", "byteSize": 10 },
        { "slot": 1, "mediaRef": "media-1", "mediaType": "image/png", "name": "1.png", "byteSize": 10 },
        { "slot": 2, "mediaRef": "media-2", "mediaType": "image/png", "name": "2.png", "byteSize": 10 }
    ]);
    let event = message_event(2, "m-4", "many", attachments);
    keyed_state(&config)
        .execute_batch(
            "CREATE TRIGGER fail_media_stamp BEFORE INSERT ON media_overflow_events
             BEGIN SELECT RAISE(ABORT, 'stamp failure'); END;",
        )
        .unwrap();
    assert_eq!(running.runtime.event(&event), Disposition::Hold);
    assert_eq!(
        running
            .runtime
            .first_attachment_state_for_test(network_conversation_id(NETWORK, ACCOUNT, "c-1")),
        None
    );
    keyed_state(&config)
        .execute_batch("DROP TRIGGER fail_media_stamp")
        .unwrap();
    running.runtime.set_publish_faults_for_test(1);
    assert_eq!(running.runtime.event(&event), Disposition::Hold);
    assert_eq!(running.runtime.acked_through(), Some(1));
    assert_eq!(pending_media(&config).len(), 2);
    keyed_state(&config)
        .execute_batch(
            "CREATE TRIGGER fail_overflow_cursor BEFORE INSERT ON cursor
             BEGIN SELECT RAISE(ABORT, 'cursor failure'); END;",
        )
        .unwrap();
    assert_eq!(running.runtime.event(&event), Disposition::Hold);
    assert_eq!(running.runtime.acked_through(), Some(1));
    keyed_state(&config)
        .execute_batch("DROP TRIGGER fail_overflow_cursor")
        .unwrap();
    assert_eq!(running.runtime.event(&event), Disposition::Ack);

    assert_eq!(
        pending_media(&config).len(),
        2,
        "refs past the cap are not stored"
    );
    assert_eq!(running.runtime.acked_through(), Some(2));
    round(&reader, &server, &owner_token).await;
    running.runtime.sync_once(&running.bridge).await;
    round(&reader, &server, &owner_token).await;
    let messages = reader
        .network_messages_page(network_conversation_id(NETWORK, ACCOUNT, "c-1"), None, 10)
        .unwrap();
    assert_eq!(
        messages[0].attachments[0].state,
        NetworkAttachmentState::Pending
    );
    assert_eq!(
        messages[0].attachments[1].state,
        NetworkAttachmentState::Pending
    );
    assert_eq!(
        messages[0].attachments[2].state,
        NetworkAttachmentState::Failed
    );
    assert_eq!(running.runtime.event(&event), Disposition::Ack);
    assert_eq!(pending_media(&config).len(), 2);
    let duplicate = message_event(
        3,
        "m-4",
        "many",
        json!([
            { "slot": 0, "mediaRef": "changed-ref", "mediaType": "image/png", "name": "0.png", "byteSize": 10 },
            { "slot": 3, "mediaRef": "new-ref", "mediaType": "image/png", "name": "3.png", "byteSize": 10 }
        ]),
    );
    assert_eq!(running.runtime.event(&duplicate), Disposition::Ack);
    assert_eq!(running.runtime.acked_through(), Some(3));
    assert_eq!(pending_media(&config).len(), 2);
    assert!(
        pending_media(&config)
            .iter()
            .any(|row| row.1 == 0 && row.2 == "media-0")
    );
    let mut aged = message_event(4, "aged-retry", "photo", one_attachment("aged", 10));
    let now = now_ms();
    aged.payload["sentAtMs"] = json!(now - 7 * 24 * 60 * 60 * 1000 - 1_000);
    keyed_state(&config)
        .execute(
            "INSERT INTO media_overflow_events (seq, evaluated_at_ms) VALUES (4, ?1)",
            [now - 2_000],
        )
        .unwrap();
    assert_eq!(running.runtime.event(&aged), Disposition::Ack);
    running.runtime.sync_once(&running.bridge).await;
    round(&reader, &server, &owner_token).await;
    let messages = reader
        .network_messages_page(network_conversation_id(NETWORK, ACCOUNT, "c-1"), None, 10)
        .unwrap();
    assert_eq!(
        messages
            .iter()
            .find(|message| message.remote_id == "aged-retry")
            .unwrap()
            .attachments[0]
            .state,
        NetworkAttachmentState::Failed
    );
    running.stop().await;
}

/// The `published` flag of the mirrored account state, or `None` when no row exists.
fn published_flag(config: &WorkerConfig) -> Option<bool> {
    let connection = keyed_state(config);
    connection
        .query_row(
            "SELECT published FROM accounts WHERE account_id = ?1",
            [ACCOUNT],
            |row| row.get::<_, i64>(0),
        )
        .ok()
        .map(|flag| flag == 1)
}

#[tokio::test]
async fn a_state_reported_before_registration_is_published_once_the_registration_syncs() {
    let server = start_server(AccessMode::Full).await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let root = TempDir::new().unwrap();
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    // No registration yet: the connector's account state cannot be published.
    seal_connector(&vault, &config, connector, &connector_token);
    let runtime = Arc::new(open_runtime(&vault, &config, connector));
    let rig = Rig::new();
    let bridge = rig.supervisor();
    bridge
        .bind(Arc::clone(&runtime) as Arc<dyn InboundSink>)
        .await;
    let shutdown = CancellationToken::new();
    let bridge_task = tokio::spawn(Arc::clone(&bridge).run(shutdown.clone()));
    let run_task = tokio::spawn(Arc::clone(&runtime).run(Arc::clone(&bridge), shutdown.clone()));
    let mut stream = accept_hello(&rig.listener).await;

    write_frame(
        &mut stream,
        &unsolicited(Body::AccountState(account_state(
            ConnectorAccountState::Connected,
        ))),
    )
    .await;
    timeout(CONVERGE, async {
        while runtime.accounts().await.is_empty() {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the account state was never mirrored");
    assert_eq!(
        published_flag(&config),
        Some(false),
        "held until the registration syncs"
    );
    timeout(CONVERGE, async {
        while runtime.status(&bridge).await.state != ConnectorStatusState::Paused {
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("an unregistered connector must remain paused");

    reader
        .register_network_connector(connector, vec![NETWORK.into()], false)
        .unwrap();
    round(&reader, &server, &owner_token).await;
    timeout(CONVERGE, async {
        while published_flag(&config) != Some(true) {
            sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .expect("the account state was never published after the registration");
    timeout(CONVERGE, async {
        while runtime.status(&bridge).await.state != ConnectorStatusState::Ready {
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the accepted registration must open the gate");

    reader
        .register_network_connector(connector, vec![NETWORK.into()], true)
        .unwrap();
    round(&reader, &server, &owner_token).await;
    timeout(CONVERGE, async {
        while runtime.status(&bridge).await.state != ConnectorStatusState::Paused {
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("a revoked registration must close the gate");

    shutdown.cancel();
    timeout(PEER_WAIT * 3, run_task).await.unwrap().unwrap();
    timeout(PEER_WAIT, bridge_task).await.unwrap().unwrap();
}

#[tokio::test]
async fn pending_network_send_jobs_runs_once_at_startup_not_per_pass() {
    let server = start_server(AccessMode::Full).await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let root = TempDir::new().unwrap();
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    let running = start_connector(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;

    timeout(CONVERGE, async {
        while running.runtime.run_counters().passes < 3 {
            sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .expect("the sync passes never ran");
    let counters = running.runtime.run_counters();
    assert_eq!(
        counters.settlements, 1,
        "startup settlement runs exactly once"
    );
    running.stop().await;
}

/// Waits until `status` reports `want`, polling the runtime's gate.
async fn wait_for_state(running: &Running, want: ConnectorStatusState) {
    timeout(CONVERGE, async {
        while running.runtime.status(&running.bridge).await.state != want {
            sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the connector never reported {want:?}"));
}

#[tokio::test]
async fn owner_event_advertisement_controls_gate_for_cached_registration() {
    let server = start_server(AccessMode::Full).await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let root = TempDir::new().unwrap();
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;

    // Forward real authenticated sync traffic, modifying only the vault advertisement.
    let mode = Arc::new(AtomicUsize::new(4));
    let upstream = server.url.clone();
    let proxy_mode = mode.clone();
    let proxy = axum::Router::new().fallback(axum::routing::any(
        move |request: axum::extract::Request| {
            let upstream = upstream.clone();
            let mode = proxy_mode.clone();
            async move {
                let (parts, body) = request.into_parts();
                let path = parts.uri.to_string();
                let bytes = axum::body::to_bytes(body, 8 * 1024 * 1024).await.unwrap();
                let response = reqwest::Client::new()
                    .request(parts.method, format!("{upstream}{path}"))
                    .headers(parts.headers)
                    .body(bytes)
                    .send()
                    .await
                    .unwrap();
                let status = response.status();
                let bytes = response.bytes().await.unwrap();
                if path == "/v1/vault" && status.is_success() {
                    let mut value: Value = serde_json::from_slice(&bytes).unwrap();
                    match mode.load(Ordering::SeqCst) {
                        0 => {
                            value.as_object_mut().unwrap().remove("owner_only_events");
                        }
                        1 => value["owner_only_events"] = json!(false),
                        2 => value["vault_id"] = json!(Uuid::new_v4()),
                        3 => value["device_id"] = json!(Uuid::new_v4()),
                        _ => {}
                    }
                    return (status, axum::Json(value)).into_response();
                }
                (status, bytes).into_response()
            }
        },
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_url = format!("http://{}", listener.local_addr().unwrap());
    let proxy_task = tokio::spawn(async move { axum::serve(listener, proxy).await.unwrap() });
    let config = config(root.path(), &proxy_url);
    let running = start_connector(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;
    wait_for_state(&running, ConnectorStatusState::Ready).await;
    for value in 0..4 {
        mode.store(value, Ordering::SeqCst);
        wait_for_state(&running, ConnectorStatusState::Paused).await;
        assert_eq!(
            running.runtime.event(&conversation_event(2)),
            Disposition::Hold
        );
        mode.store(4, Ordering::SeqCst);
        wait_for_state(&running, ConnectorStatusState::Ready).await;
    }
    running.stop().await;
    proxy_task.abort();
}

#[tokio::test]
async fn a_missing_capability_holds_events_and_account_states_until_it_publishes() {
    let server = start_server(AccessMode::Full).await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let root = TempDir::new().unwrap();
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let lagging = DeviceId(Uuid::new_v4());
    let lagging_token = enroll_device(&server, &vault, lagging).await;
    let config = config(root.path(), &server.url);
    seal_connector(&vault, &config, connector, &connector_token);
    // A synthetic sequence-zero sentinel models an earlier v1 row without colliding with the
    // fresh lagging client's first real capability envelope, which starts at sequence one.
    let db = Connection::open(state_dir_vault(&config)).unwrap();
    db.execute_batch(&format!("PRAGMA key = \"x'{}'\";", hex(&DATABASE_KEY)))
        .unwrap();
    db.execute(
        "INSERT INTO network_capabilities(device_id,version,key_epoch,producer_sequence) VALUES(?1,1,1,0)",
        [lagging.to_string()],
    )
    .unwrap();
    drop(db);
    let runtime = Arc::new(open_runtime(&vault, &config, connector));
    let rig = Rig::new();
    let bridge = rig.supervisor();
    bridge
        .bind(Arc::clone(&runtime) as Arc<dyn InboundSink>)
        .await;
    reader
        .register_network_connector(connector, vec![NETWORK.into()], false)
        .unwrap();
    round(&reader, &server, &owner_token).await;
    let shutdown = CancellationToken::new();
    let bridge_task = tokio::spawn(Arc::clone(&bridge).run(shutdown.clone()));
    let run_task = tokio::spawn(Arc::clone(&runtime).run(Arc::clone(&bridge), shutdown.clone()));
    let stream = accept_hello(&rig.listener).await;
    let mut running = Running {
        runtime,
        bridge,
        rig,
        stream,
        shutdown,
        tasks: vec![bridge_task, run_task],
    };

    timeout(CONVERGE, async {
        while !running
            .runtime
            .status(&running.bridge)
            .await
            .waiting_devices
            .iter()
            .any(|device| device.id == lagging.0)
        {
            sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .expect("the device without capability never reported as waiting");

    assert_eq!(
        running.runtime.event(&conversation_event(1)),
        Disposition::Hold,
        "a closed gate holds the event without applying it"
    );
    write_frame(
        &mut running.stream,
        &unsolicited(Body::AccountState(account_state(
            ConnectorAccountState::Connected,
        ))),
    )
    .await;
    timeout(CONVERGE, async {
        while running.runtime.accounts().await.is_empty() {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the account state was never mirrored");
    assert_eq!(
        published_flag(&config),
        Some(false),
        "a closed gate publishes nothing"
    );

    let late = open_client(root.path(), "lagging", &vault, lagging);
    round(&late, &server, &lagging_token).await;
    wait_for_state(&running, ConnectorStatusState::Ready).await;
    let db = Connection::open(state_dir_vault(&config)).unwrap();
    db.execute_batch(&format!("PRAGMA key = \"x'{}'\";", hex(&DATABASE_KEY)))
        .unwrap();
    let capability: (u32, i64) = db
        .query_row(
            "SELECT version, producer_sequence FROM network_capabilities WHERE device_id = ?1",
            [lagging.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        capability,
        (2, 1),
        "the real v2 envelope advances the v1 sentinel"
    );
    assert_eq!(
        running.runtime.event(&conversation_event(1)),
        Disposition::Ack,
        "the held event applies once the gate opens and it is redelivered"
    );
    timeout(CONVERGE, async {
        while published_flag(&config) != Some(true) {
            sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .expect("the account state was never published after the gate opened");
    running.stop().await;
}

#[tokio::test]
async fn a_failed_roster_read_holds_events_and_account_states_until_it_recovers() {
    let server = start_server(AccessMode::Full).await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let root = TempDir::new().unwrap();
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    let mut running = start_connector(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;
    wait_for_state(&running, ConnectorStatusState::Ready).await;

    // A revoked credential fails the roster read (and every other authenticated read).
    sqlx::query("UPDATE device_credentials SET revoked_at = now() WHERE device_id = $1")
        .bind(connector.0)
        .execute(&server.pool)
        .await
        .unwrap();
    wait_for_state(&running, ConnectorStatusState::Unavailable).await;
    assert_eq!(
        running.runtime.event(&conversation_event(1)),
        Disposition::Hold,
        "an unknown roster holds the event"
    );
    write_frame(
        &mut running.stream,
        &unsolicited(Body::AccountState(account_state(
            ConnectorAccountState::Connected,
        ))),
    )
    .await;
    timeout(CONVERGE, async {
        while running.runtime.accounts().await.is_empty() {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the account state was never mirrored");
    assert_eq!(
        published_flag(&config),
        Some(false),
        "an unknown roster publishes nothing"
    );

    sqlx::query("UPDATE device_credentials SET revoked_at = NULL WHERE device_id = $1")
        .bind(connector.0)
        .execute(&server.pool)
        .await
        .unwrap();
    wait_for_state(&running, ConnectorStatusState::Ready).await;
    assert_eq!(
        running.runtime.event(&conversation_event(1)),
        Disposition::Ack
    );
    timeout(CONVERGE, async {
        while published_flag(&config) != Some(true) {
            sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .expect("the account state was never published after recovery");
    running.stop().await;
}

// ---- write authorization, pause, revocation (CONN-FIX-4) ---------------------------------------

fn second_account_state(state: ConnectorAccountState) -> AccountState {
    AccountState {
        network: NETWORK.into(),
        account_id: "acct2".into(),
        state,
        display_name: Some("Bob".into()),
    }
}

#[tokio::test]
async fn a_read_only_account_keeps_the_gate_closed() {
    let server = start_server(AccessMode::ReadOnly).await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let root = TempDir::new().unwrap();
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    let mut running = start_connector_unchecked(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;

    expect_frame(&mut running.stream, CONVERGE, |body| {
        matches!(body, Body::Pause(_))
    })
    .await;
    timeout(CONVERGE, async {
        while running.runtime.status(&running.bridge).await.state != ConnectorStatusState::Paused {
            sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .expect("a read-only account never reported paused");
    assert_eq!(
        running.runtime.event(&conversation_event(1)),
        Disposition::Hold,
        "read-only writes keep the gate closed"
    );
    write_frame(
        &mut running.stream,
        &unsolicited(Body::AccountState(account_state(
            ConnectorAccountState::Connected,
        ))),
    )
    .await;
    timeout(CONVERGE, async {
        while running.runtime.accounts().await.is_empty() {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the account state was never mirrored");
    assert_eq!(
        published_flag(&config),
        Some(false),
        "read-only publishes nothing"
    );
    running.stop().await;
}

#[tokio::test]
async fn a_failed_access_read_keeps_the_gate_closed() {
    let server = start_server(AccessMode::Failed).await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let root = TempDir::new().unwrap();
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    let mut running = start_connector_unchecked(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;

    expect_frame(&mut running.stream, CONVERGE, |body| {
        matches!(body, Body::Pause(_))
    })
    .await;
    // Give several passes a chance to (wrongly) open the gate before asserting it stayed closed.
    sleep(Duration::from_secs(12)).await;
    assert_eq!(
        running.runtime.status(&running.bridge).await.state,
        ConnectorStatusState::Paused,
        "an unreadable access state never opens the gate"
    );
    assert_eq!(
        running.runtime.event(&conversation_event(1)),
        Disposition::Hold
    );
    running.stop().await;
}

#[tokio::test]
async fn full_access_opens_the_gate() {
    let server = start_server(AccessMode::Full).await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let root = TempDir::new().unwrap();
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    let running = start_connector(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;

    assert_eq!(
        running.runtime.status(&running.bridge).await.state,
        ConnectorStatusState::Ready,
        "an affirmative full-write answer and a complete roster open the gate"
    );
    running.stop().await;
}

#[tokio::test]
async fn a_reconnect_while_the_gate_is_closed_leaves_the_bridge_paused() {
    let server = start_server(AccessMode::ReadOnly).await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let root = TempDir::new().unwrap();
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    let mut running = start_connector_unchecked(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;
    expect_frame(&mut running.stream, CONVERGE, |body| {
        matches!(body, Body::Pause(_))
    })
    .await;

    // Drop the peer; the supervisor reconnects and must re-apply the pause on the new connection.
    let (replacement, _) = UnixStream::pair().unwrap();
    drop(std::mem::replace(&mut running.stream, replacement));
    let mut stream = accept_hello(&running.rig.listener).await;

    expect_frame(&mut stream, CONVERGE, |body| matches!(body, Body::Pause(_))).await;
    running.stop().await;
}

#[tokio::test]
async fn a_lost_confirmation_is_retried_and_a_confirmed_account_is_not_logged_out_again() {
    let server = start_server(AccessMode::Full).await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let root = TempDir::new().unwrap();
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    let mut running = start_connector(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;
    for state in [
        account_state(ConnectorAccountState::Connected),
        second_account_state(ConnectorAccountState::Connected),
    ] {
        write_frame(&mut running.stream, &unsolicited(Body::AccountState(state))).await;
    }
    timeout(CONVERGE, async {
        while running.runtime.accounts().await.len() < 2 {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("both account states were never mirrored");

    let runtime = Arc::clone(&running.runtime);
    let bridge = Arc::clone(&running.bridge);
    let first = tokio::spawn(async move { runtime.revoke(&bridge).await });
    // The first account confirms; the second never does, so the first revoke must fail.
    let logout_first = expect_logout(&mut running.stream, ACCOUNT).await;
    confirm_logout(&mut running.stream, &logout_first, ACCOUNT).await;
    expect_logout(&mut running.stream, "acct2").await;
    assert!(timeout(CONVERGE, first).await.unwrap().unwrap().is_err());
    assert!(
        running.rig.store_key.exists(),
        "the key is kept after a failed revoke"
    );

    let runtime = Arc::clone(&running.runtime);
    let bridge = Arc::clone(&running.bridge);
    let second = tokio::spawn(async move { runtime.revoke(&bridge).await });
    // The retry logs out only the account whose confirmation was lost.
    let retry = expect_logout(&mut running.stream, "acct2").await;
    confirm_logout(&mut running.stream, &retry, "acct2").await;
    timeout(CONVERGE, second).await.unwrap().unwrap().unwrap();
    assert!(
        !running.rig.store_key.exists(),
        "the key is forgotten once every account confirms"
    );
    running.stop().await;
}

/// Reads until the next `Logout` frame, asserting it is for `account`.
async fn expect_logout(stream: &mut UnixStream, account: &str) -> Frame {
    let frame = expect_frame(stream, CONVERGE, |body| matches!(body, Body::Logout(_))).await;
    let Body::Logout(logout) = &frame.body else {
        unreachable!()
    };
    assert_eq!(
        logout.account_id, account,
        "the retry must not log out a confirmed account"
    );
    frame
}

async fn confirm_logout(stream: &mut UnixStream, logout: &Frame, account: &str) {
    write_frame(
        stream,
        &Frame {
            id: Uuid::new_v4(),
            reply_to: Some(logout.id),
            body: Body::AccountState(AccountState {
                network: NETWORK.into(),
                account_id: account.into(),
                state: ConnectorAccountState::LoggedOut,
                display_name: None,
            }),
        },
    )
    .await;
}

#[tokio::test]
async fn overflowed_account_inventory_blocks_revoke_after_reopen() {
    let dir = TempDir::new().unwrap();
    let rig = Rig::new();
    let config = config(dir.path(), "http://127.0.0.1:9");
    let vault = new_vault();
    let device = DeviceId(Uuid::new_v4());
    seal_connector(&vault, &config, device, "token");
    let runtime = open_runtime(&vault, &config, device);
    fs::write(&rig.store_key, [0_u8; 32]).unwrap();
    for index in 0..257 {
        let mut account = account_state(ConnectorAccountState::Connected);
        account.account_id = format!("acct-{index}");
        runtime.account(&account);
    }
    let connection = keyed_state(&config);
    assert_eq!(
        connection
            .query_row("SELECT COUNT(*) FROM accounts", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        256
    );
    connection.execute("DELETE FROM accounts", []).unwrap();
    drop(connection);
    drop(runtime);
    let reopened = open_runtime(&vault, &config, device);
    assert!(reopened.revoke(&rig.supervisor()).await.is_err());
    assert!(rig.store_key.exists());
    assert!(state_db(&config).exists());
}

#[tokio::test]
async fn legacy_full_inventory_blocks_revoke_even_when_confirmed() {
    let dir = TempDir::new().unwrap();
    let rig = Rig::new();
    let config = config(dir.path(), "http://127.0.0.1:9");
    let vault = new_vault();
    let device = DeviceId(Uuid::new_v4());
    seal_connector(&vault, &config, device, "token");
    let runtime = open_runtime(&vault, &config, device);
    fs::write(&rig.store_key, [0_u8; 32]).unwrap();
    for index in 0..256 {
        let mut account = account_state(ConnectorAccountState::Connected);
        account.account_id = format!("acct-{index}");
        runtime.account(&account);
    }
    keyed_state(&config)
        .execute("UPDATE accounts SET confirmed = 1", [])
        .unwrap();
    assert!(runtime.revoke(&rig.supervisor()).await.is_err());
    assert!(rig.store_key.exists());
    assert!(state_db(&config).exists());
}

#[tokio::test]
async fn failed_account_mirror_write_blocks_revoke_after_reopen() {
    let dir = TempDir::new().unwrap();
    let rig = Rig::new();
    let config = config(dir.path(), "http://127.0.0.1:9");
    let vault = new_vault();
    let device = DeviceId(Uuid::new_v4());
    seal_connector(&vault, &config, device, "token");
    let runtime = open_runtime(&vault, &config, device);
    fs::write(&rig.store_key, [0_u8; 32]).unwrap();
    keyed_state(&config)
        .execute_batch(
            "CREATE TRIGGER reject_account BEFORE INSERT ON accounts
         BEGIN SELECT RAISE(ABORT, 'account write failed'); END;",
        )
        .unwrap();
    runtime.account(&account_state(ConnectorAccountState::Connected));
    keyed_state(&config)
        .execute_batch("DROP TRIGGER reject_account")
        .unwrap();
    drop(runtime);
    let reopened = open_runtime(&vault, &config, device);
    assert!(reopened.revoke(&rig.supervisor()).await.is_err());
    assert!(rig.store_key.exists());
    assert!(state_db(&config).exists());
}

#[tokio::test]
async fn malformed_confirmed_inventory_blocks_revoke() {
    let dir = TempDir::new().unwrap();
    let rig = Rig::new();
    let config = config(dir.path(), "http://127.0.0.1:9");
    let vault = new_vault();
    let device = DeviceId(Uuid::new_v4());
    seal_connector(&vault, &config, device, "token");
    let runtime = open_runtime(&vault, &config, device);
    fs::write(&rig.store_key, [0_u8; 32]).unwrap();
    keyed_state(&config).execute(
        "INSERT INTO accounts (network, account_id, body, published, confirmed) VALUES ('x', 'y', '{}', 1, 1)",
        [],
    ).unwrap();
    assert!(runtime.revoke(&rig.supervisor()).await.is_err());
    assert!(rig.store_key.exists());
    assert!(state_db(&config).exists());
}

#[tokio::test]
async fn a_mirror_read_error_fails_the_revoke_and_keeps_the_key() {
    let dir = TempDir::new().unwrap();
    let rig = Rig::new();
    let config = config(dir.path(), "http://127.0.0.1:9");
    let vault = new_vault();
    let device = DeviceId(Uuid::new_v4());
    seal_connector(&vault, &config, device, "token");
    let runtime = open_runtime(&vault, &config, device);
    fs::write(&rig.store_key, [0_u8; 32]).unwrap();
    keyed_state(&config)
        .execute_batch("DROP TABLE accounts")
        .unwrap();

    let result = runtime.revoke(&rig.supervisor()).await;

    assert!(
        result.is_err(),
        "an unreadable mirror fails closed, not as an empty list"
    );
    assert!(
        rig.store_key.exists(),
        "the key survives a failed inventory"
    );
    assert!(state_db(&config).exists());
}

#[tokio::test]
async fn a_logout_past_the_budget_fails_the_revoke_and_keeps_the_key() {
    let dir = TempDir::new().unwrap();
    let rig = Rig::new();
    let config = config(dir.path(), "http://127.0.0.1:9");
    let vault = new_vault();
    let device = DeviceId(Uuid::new_v4());
    seal_connector(&vault, &config, device, "token");
    let runtime = Arc::new(open_runtime(&vault, &config, device));
    runtime.account(&account_state(ConnectorAccountState::Connected));
    runtime.set_revoke_budget(Duration::from_secs(1));
    let bridge = rig.supervisor();
    let shutdown = CancellationToken::new();
    let task: JoinHandle<()> = tokio::spawn(Arc::clone(&bridge).run(shutdown.clone()));
    let mut stream = accept_hello(&rig.listener).await;
    timeout(PEER_WAIT, async {
        while !bridge.connected() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the bridge never connected");
    let revoke = tokio::spawn({
        let runtime = Arc::clone(&runtime);
        let bridge = Arc::clone(&bridge);
        async move { runtime.revoke(&bridge).await }
    });
    expect_frame(&mut stream, PEER_WAIT, |body| {
        matches!(body, Body::Logout(_))
    })
    .await;
    // The peer never confirms; the logout is still outstanding when the budget runs out.

    let outcome = timeout(PEER_WAIT, revoke).await.unwrap().unwrap();

    assert!(outcome.is_err(), "over the budget the revoke fails");
    assert!(rig.store_key.exists(), "the key is kept for a retry");
    assert!(state_db(&config).exists());
    shutdown.cancel();
    timeout(PEER_WAIT * 3, task).await.unwrap().unwrap();
}

#[test]
fn a_group_readable_state_directory_is_tightened_before_the_state_opens() {
    let dir = TempDir::new().unwrap();
    let config = config(dir.path(), "http://127.0.0.1:9");
    let vault = new_vault();
    let device = DeviceId(Uuid::new_v4());
    seal_connector(&vault, &config, device, "token");
    drop(open_runtime(&vault, &config, device));
    fs::set_permissions(&config.state_dir, fs::Permissions::from_mode(0o755)).unwrap();

    assert!(
        VaultRuntime::open_existing(&config, config.state_dir.clone(), vault.id, device).is_ok()
    );

    let mode = fs::metadata(&config.state_dir)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o700, "the owned state directory is owner-only again");
}

// ---- status and revoke -----------------------------------------------------------------------

#[tokio::test]
async fn disconnected_bridge_with_key_and_empty_mirror_cannot_revoke() {
    let dir = TempDir::new().unwrap();
    let rig = Rig::new();
    let config = config(dir.path(), "http://127.0.0.1:9");
    let vault = new_vault();
    let device = DeviceId(Uuid::new_v4());
    seal_connector(&vault, &config, device, "token");
    let runtime = open_runtime(&vault, &config, device);
    fs::write(&rig.store_key, [7_u8; 32]).unwrap();

    assert!(runtime.revoke(&rig.supervisor()).await.is_err());
    assert!(rig.store_key.exists());
    assert!(state_db(&config).exists());
}

#[tokio::test]
async fn missing_bridge_key_with_mirrored_account_cannot_revoke_offline() {
    let dir = TempDir::new().unwrap();
    let rig = Rig::new();
    let config = config(dir.path(), "http://127.0.0.1:9");
    let vault = new_vault();
    let device = DeviceId(Uuid::new_v4());
    seal_connector(&vault, &config, device, "token");
    let runtime = open_runtime(&vault, &config, device);
    runtime.account(&account_state(ConnectorAccountState::Connected));
    keyed_state(&config)
        .execute("UPDATE accounts SET confirmed = 1", [])
        .unwrap();
    assert!(runtime.revoke(&rig.supervisor()).await.is_err());
    assert!(state_db(&config).exists());
}

#[tokio::test]
async fn revoke_refuses_a_tracked_open_login() {
    let dir = TempDir::new().unwrap();
    let rig = Rig::new();
    let config = config(dir.path(), "http://127.0.0.1:9");
    let vault = new_vault();
    let device = DeviceId(Uuid::new_v4());
    seal_connector(&vault, &config, device, "token");
    let runtime = open_runtime(&vault, &config, device);
    let bridge = rig.supervisor();
    let shutdown = CancellationToken::new();
    let task = tokio::spawn(Arc::clone(&bridge).run(shutdown.clone()));
    let _peer = accept_hello(&rig.listener).await;
    timeout(PEER_WAIT, async {
        while !bridge.connected() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    bridge.login_start(NETWORK, "qr").await.unwrap();
    assert!(runtime.revoke(&bridge).await.is_err());
    assert!(rig.store_key.exists());
    assert!(state_db(&config).exists());
    shutdown.cancel();
    timeout(PEER_WAIT * 3, task).await.unwrap().unwrap();
}

#[tokio::test]
async fn dropping_bridge_during_revoke_retains_key_and_unfinished_state() {
    let dir = TempDir::new().unwrap();
    let rig = Rig::new();
    let config = config(dir.path(), "http://127.0.0.1:9");
    let vault = new_vault();
    let device = DeviceId(Uuid::new_v4());
    seal_connector(&vault, &config, device, "token");
    let runtime = Arc::new(open_runtime(&vault, &config, device));
    runtime.account(&account_state(ConnectorAccountState::Connected));
    runtime.account(&second_account_state(ConnectorAccountState::Connected));
    let bridge = rig.supervisor();
    let shutdown = CancellationToken::new();
    let task = tokio::spawn(Arc::clone(&bridge).run(shutdown.clone()));
    let mut stream = accept_hello(&rig.listener).await;
    timeout(PEER_WAIT, async {
        while !bridge.connected() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let revoke = tokio::spawn({
        let runtime = Arc::clone(&runtime);
        let bridge = Arc::clone(&bridge);
        async move { runtime.revoke(&bridge).await }
    });
    let first = expect_frame(&mut stream, PEER_WAIT, |body| {
        matches!(body, Body::Logout(_))
    })
    .await;
    confirm_logout(&mut stream, &first, ACCOUNT).await;
    expect_frame(&mut stream, PEER_WAIT, |body| {
        matches!(body, Body::Logout(_))
    })
    .await;
    drop(stream);
    assert!(timeout(PEER_WAIT, revoke).await.unwrap().unwrap().is_err());
    assert!(rig.store_key.exists());
    assert!(state_db(&config).exists());
    let confirmed: i64 = keyed_state(&config)
        .query_row(
            "SELECT COUNT(*) FROM accounts WHERE confirmed=1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        confirmed, 1,
        "the first correlated confirmation remains committed"
    );
    shutdown.cancel();
    timeout(PEER_WAIT * 3, task).await.unwrap().unwrap();
}

#[tokio::test]
async fn an_unconfirmed_logout_keeps_the_key_and_fails_the_revoke() {
    let dir = TempDir::new().unwrap();
    let rig = Rig::new();
    let config = config(dir.path(), "http://127.0.0.1:9");
    let vault = new_vault();
    let device = DeviceId(Uuid::new_v4());
    seal_connector(&vault, &config, device, "token");
    let runtime = Arc::new(open_runtime(&vault, &config, device));
    runtime.account(&account_state(ConnectorAccountState::Connected));
    let bridge = rig.supervisor();
    let shutdown = CancellationToken::new();
    let task: JoinHandle<()> = tokio::spawn(Arc::clone(&bridge).run(shutdown.clone()));
    let mut stream = accept_hello(&rig.listener).await;
    timeout(PEER_WAIT, async {
        while !bridge.connected() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the bridge never connected");

    let revoke = tokio::spawn({
        let runtime = Arc::clone(&runtime);
        let bridge = Arc::clone(&bridge);
        async move { runtime.revoke(&bridge).await }
    });
    expect_frame(&mut stream, PEER_WAIT, |body| {
        matches!(body, Body::Logout(_))
    })
    .await;
    // The peer never confirms the logout.
    let outcome = timeout(CONVERGE, revoke).await.unwrap().unwrap();

    assert!(outcome.is_err(), "an unconfirmed logout fails the revoke");
    assert!(rig.store_key.exists(), "the store key is kept for a retry");
    assert!(
        state_db(&config).exists(),
        "local state is kept for a retry"
    );
    shutdown.cancel();
    timeout(PEER_WAIT * 3, task).await.unwrap().unwrap();
}

#[tokio::test]
async fn status_reports_ready_once_the_roster_has_been_read() {
    let server = start_server(AccessMode::Full).await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let root = TempDir::new().unwrap();
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    let running = start_connector(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;

    // The first gate pass may not have read the roster yet; either way, the bridge's networks
    // are reported and an unread roster is never reported as ready.
    let status = running.runtime.status(&running.bridge).await;
    assert_eq!(status.networks.len(), 1, "networks come from the bridge");
    assert_eq!(status.networks[0].id, NETWORK);
    assert_eq!(status.state, ConnectorStatusState::Ready);
    running.stop().await;
}

#[tokio::test]
async fn revoke_logs_out_every_account_then_forgets_the_key_and_removes_local_state() {
    let server = start_server(AccessMode::Full).await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let root = TempDir::new().unwrap();
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    let mut running = start_connector(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;
    write_frame(
        &mut running.stream,
        &unsolicited(Body::AccountState(account_state(
            ConnectorAccountState::Connected,
        ))),
    )
    .await;
    timeout(CONVERGE, async {
        while running.runtime.accounts().await.is_empty() {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the account state was never mirrored");
    assert!(
        running.rig.store_key.exists(),
        "the store key exists before revoke"
    );

    let runtime = Arc::clone(&running.runtime);
    let bridge = Arc::clone(&running.bridge);
    let revoke = tokio::spawn(async move { runtime.revoke(&bridge).await });

    let logout = expect_frame(&mut running.stream, PEER_WAIT, |body| {
        matches!(body, Body::Logout(_))
    })
    .await;
    assert_eq!(
        logout.body,
        Body::Logout(Logout {
            network: NETWORK.into(),
            account_id: ACCOUNT.into(),
        })
    );
    // The bridge confirms the logout: a logged_out account state replying to the logout frame.
    write_frame(
        &mut running.stream,
        &Frame {
            id: Uuid::new_v4(),
            reply_to: Some(logout.id),
            body: Body::AccountState(AccountState {
                network: NETWORK.into(),
                account_id: ACCOUNT.into(),
                state: ConnectorAccountState::LoggedOut,
                display_name: None,
            }),
        },
    )
    .await;
    timeout(CONVERGE, revoke).await.unwrap().unwrap().unwrap();
    assert!(
        !running.rig.store_key.exists(),
        "the store key is forgotten"
    );
    assert!(!config.state_dir.join("vault.sqlite").exists());
    assert!(!state_db(&config).exists());
    assert!(!config.state_dir.join("custody").exists());
    running.stop().await;
}

// ---- bridge peer ------------------------------------------------------------------------------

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
        BridgeSupervisor::new(
            BridgeEndpoint {
                socket_dir: self.socket_dir.clone(),
                token_dir: self.token_dir.clone(),
                bridge_uid: self.uid,
            },
            self.store_key.clone(),
        )
    }
}

fn whatsapp() -> Vec<NetworkDescriptor> {
    vec![NetworkDescriptor {
        id: NETWORK.into(),
        name: "WhatsApp".into(),
        login_flows: Vec::new(),
        send_supported: true,
    }]
}

async fn accept_hello(listener: &UnixListener) -> UnixStream {
    let (mut stream, _) = timeout(PEER_WAIT, listener.accept())
        .await
        .unwrap()
        .unwrap();
    let frame = read_frame(&mut stream).await;
    assert!(matches!(frame.body, Body::Hello(_)), "first frame is hello");
    let ok = Frame {
        id: Uuid::new_v4(),
        reply_to: Some(frame.id),
        body: Body::HelloOk(HelloOk {
            bridge_version: "test".into(),
            networks: whatsapp(),
        }),
    };
    write_frame(&mut stream, &ok).await;
    stream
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

fn unsolicited(body: Body) -> Frame {
    Frame {
        id: Uuid::new_v4(),
        reply_to: None,
        body,
    }
}

/// Reads frames until one matches `want`, then returns it. Fails after `wait`.
async fn expect_frame(
    stream: &mut UnixStream,
    wait: Duration,
    want: impl Fn(&Body) -> bool,
) -> Frame {
    timeout(wait, async {
        loop {
            let frame = read_frame(stream).await;
            if want(&frame.body) {
                return frame;
            }
        }
    })
    .await
    .expect("the expected frame never arrived")
}

// ---- server-backed: round trip, gate, refused writes -----------------------------------------

struct Server {
    pool: PgPool,
    url: String,
    _task: JoinHandle<()>,
}

/// What `GET /v1/account/access` answers during a test.
#[derive(Clone, Copy)]
enum AccessMode {
    Full,
    ReadOnly,
    Failed,
}

/// The community policy with a switchable account-access answer.
struct SwitchableAccess(Arc<StdMutex<AccessMode>>);

impl AccessPolicy for SwitchableAccess {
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
        let mode = *self.0.lock().unwrap();
        Box::pin(async move {
            let access = match mode {
                AccessMode::Full => AccountAccessLevel::ReadWrite,
                AccessMode::ReadOnly => AccountAccessLevel::ReadOnly,
                AccessMode::Failed => return Err(DeviceAccountAccessError::Unavailable),
            };
            Ok(AccountAccessResponse {
                access,
                state: AccountAccessState::Ok,
                reason: None,
                deadline: None,
                manage_url: None,
            })
        })
    }
}

async fn start_server(mode: AccessMode) -> Server {
    start_server_with(mode, false, 512 * 1024 * 1024).await
}

/// A server with attachment storage (S3 from the test environment), for upload tests.
async fn start_media_server() -> Server {
    start_server_with(AccessMode::Full, true, 512 * 1024 * 1024).await
}

/// A storage-backed server whose vault attachment quota is `quota_bytes`.
async fn start_media_server_with_quota(quota_bytes: i64) -> Server {
    start_server_with(AccessMode::Full, true, quota_bytes).await
}

async fn start_server_with(mode: AccessMode, storage: bool, quota_bytes: i64) -> Server {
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
        release_identity: "connector-runtime-test".into(),
        s3: if storage {
            Config::from_env().expect("S3 test configuration").s3
        } else {
            None
        },
        public_api_url: None,
        vault_attachment_quota_bytes: quota_bytes,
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
        .access_policy(Arc::new(SwitchableAccess(Arc::new(StdMutex::new(mode)))))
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

/// Creates the vault owner (the reader device) and returns its id and bearer token.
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

/// One sync and upload pass for a client that is not the connector.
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

#[tokio::test]
async fn a_message_applied_by_the_connector_reaches_a_second_device_after_sync() {
    let server = start_server(AccessMode::Full).await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let root = TempDir::new().unwrap();
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    let mut running = start_connector(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;

    let frame = Frame {
        id: Uuid::new_v4(),
        reply_to: None,
        body: Body::Event(message_event(2, "m-9", "hello from the bridge", json!([]))),
    };
    write_frame(&mut running.stream, &frame).await;
    expect_frame(&mut running.stream, PEER_WAIT, |body| {
        matches!(body, Body::Ack(_))
    })
    .await;
    assert_eq!(running.runtime.acked_through(), Some(2));

    timeout(CONVERGE, async {
        loop {
            round(&reader, &server, &owner_token).await;
            let delivered =
                reader
                    .network_conversations()
                    .unwrap()
                    .first()
                    .is_some_and(|conversation| {
                        reader
                            .network_messages_page(conversation.conversation_id, None, 10)
                            .unwrap()
                            .iter()
                            .any(|message| message.body == "hello from the bridge")
                    });
            if delivered {
                return;
            }
            sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .expect("the second device never received the message");
    running.stop().await;
}

#[tokio::test]
async fn gate_pauses_while_a_device_lacks_capability_and_resumes_when_it_publishes() {
    let server = start_server(AccessMode::Full).await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let root = TempDir::new().unwrap();
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let lagging = DeviceId(Uuid::new_v4());
    let lagging_token = enroll_device(&server, &vault, lagging).await;
    let config = config(root.path(), &server.url);
    let mut running = start_connector_unchecked(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;

    expect_frame(&mut running.stream, CONVERGE, |body| {
        matches!(body, Body::Pause(_))
    })
    .await;
    timeout(CONVERGE, async {
        loop {
            let waiting: Vec<Uuid> = running
                .runtime
                .status(&running.bridge)
                .await
                .waiting_devices
                .iter()
                .map(|device| device.id)
                .collect();
            if waiting.contains(&lagging.0) && !waiting.contains(&owner.0) {
                return;
            }
            sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .expect("the device without capability never became the only waiting device");

    let late = open_client(root.path(), "lagging", &vault, lagging);
    round(&late, &server, &lagging_token).await;
    expect_frame(&mut running.stream, CONVERGE, |body| {
        matches!(body, Body::Resume(_))
    })
    .await;
    timeout(CONVERGE, async {
        while running.runtime.status(&running.bridge).await.state != ConnectorStatusState::Ready {
            sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .expect("the connector never reported ready");
    running.stop().await;
}

#[tokio::test]
async fn a_refused_write_pauses_the_bridge_and_the_next_accepted_write_resumes_it() {
    let server = start_server(AccessMode::Full).await;
    let vault = new_vault();
    let (owner, owner_token) = create_vault_owner(&server, &vault).await;
    let root = TempDir::new().unwrap();
    let reader = open_client(root.path(), "reader", &vault, owner);
    round(&reader, &server, &owner_token).await;
    let connector = DeviceId(Uuid::new_v4());
    let connector_token = enroll_device(&server, &vault, connector).await;
    let config = config(root.path(), &server.url);
    let mut running = start_connector(
        &server,
        &vault,
        &config,
        (&reader, &owner_token),
        connector,
        &connector_token,
    )
    .await;

    // Refuse the connector's writes on the server: its credential is revoked.
    sqlx::query("UPDATE device_credentials SET revoked_at = now() WHERE device_id = $1")
        .bind(connector.0)
        .execute(&server.pool)
        .await
        .unwrap();
    expect_frame(&mut running.stream, CONVERGE, |body| {
        matches!(body, Body::Pause(_))
    })
    .await;

    sqlx::query("UPDATE device_credentials SET revoked_at = NULL WHERE device_id = $1")
        .bind(connector.0)
        .execute(&server.pool)
        .await
        .unwrap();
    expect_frame(&mut running.stream, CONVERGE, |body| {
        matches!(body, Body::Resume(_))
    })
    .await;
    running.stop().await;
}

/// A failed install leaves the enrollment usable for the registry's retry; a successful install
/// commits it, so a replay of the same install is refused.
#[test]
fn a_failed_install_leaves_the_material_for_a_retry_and_a_replay_is_refused() {
    let root = TempDir::new().unwrap();
    let config = config(root.path(), "http://127.0.0.1:9");
    private_dir(&config.state_dir);
    let mut manager = EnrollmentManager::new(config.clone());
    let request = approved_admission(&mut manager);
    let operation_id = request.operation_id;
    manager.complete(request).unwrap();
    let installed = manager.installed(operation_id).unwrap();
    let (vault, device) = (installed.vault_id, installed.device_id);
    let state = config.state_dir.join("vaults").join(vault.0.to_string());
    private_dir(&state);

    // No key file yet: the custody cannot open, so nothing is consumed.
    assert!(VaultRuntime::from_install(&config, state.clone(), installed).is_err());

    Custody::bootstrap(state.join("custody"), &config.key_file).unwrap();
    let runtime = VaultRuntime::from_install(&config, state.clone(), installed)
        .expect("the retry succeeds with the same material");
    assert_eq!(runtime.device_id(), device);
    drop(runtime);

    assert!(
        VaultRuntime::from_install(&config, state, installed).is_err(),
        "a replayed install is refused"
    );
}

/// Pins the state key. Changing the derivation silently would orphan every existing state file.
#[test]
fn the_connector_state_key_is_pinned_by_a_known_answer() {
    let key = connector_state_key(&[7; 32]);
    assert_eq!(
        hex(&key[..]),
        "05d4b8fc88e3d38c92412bcacf40eb5631ec5e89ed3855b56456d1344d8aa947"
    );
}

// ---- enrollment fixture (as in tests/enrollment.rs) -------------------------------------------

/// Runs the claimant and owner handoff up to the server admission boundary and returns the
/// completion request the host would submit.
fn approved_admission(manager: &mut EnrollmentManager) -> ConnectorWorkerCompleteRequest {
    let vault_id = Uuid::new_v4();
    let owner_device_id = Uuid::new_v4();
    let prepared: ConnectorWorkerPrepareResponse = manager
        .prepare(ConnectorWorkerPrepareRequest {
            vault_id,
            owner_device_id,
        })
        .unwrap();
    let (status, material) = approved_status(&prepared.pairing, vault_id, owner_device_id);
    let device_id = status
        .transcript
        .as_ref()
        .unwrap()
        .recipient
        .device
        .device_id;
    manager
        .activate(ConnectorWorkerActivateRequest {
            vault_id,
            operation_id: prepared.operation_id,
            status,
        })
        .unwrap();
    ConnectorWorkerCompleteRequest {
        vault_id,
        operation_id: prepared.operation_id,
        admission: AdmissionComplete {
            vault_id,
            device_id,
            role: EnrollmentRole::Device,
            material,
        },
    }
}

fn approved_status(
    pairing: &ComputerPairingQr,
    vault_id: Uuid,
    owner_device_id: Uuid,
) -> (ComputerEnrollmentStatus, VaultMaterial) {
    let profile = KeyProfile::new(vault_id, 3).unwrap();
    let root = peppy_crypto::derive_root_key(PHRASE, &profile).unwrap();
    let header = peppy_crypto::create_vault_check_header(&root, profile.clone()).unwrap();
    let mut owner = EnrollmentClient::for_existing_owner(
        "https://enroll.example".into(),
        ClientKind::Desktop,
        "Owner".into(),
        profile.clone(),
        header.clone(),
    )
    .unwrap();
    owner
        .configure_computer_owner_device(owner_device_id)
        .unwrap();
    owner
        .scan_computer_qr(serde_json::to_string(pairing).unwrap())
        .unwrap();
    owner
        .accept_computer_created(
            serde_json::to_string(&ComputerEnrollmentCreated {
                server_nonce: URL_SAFE_NO_PAD.encode([7; 32]),
                expires_in_seconds: 60,
            })
            .unwrap(),
        )
        .unwrap();
    let owner_store = tempfile::tempdir().unwrap();
    let owner_client = Client::open(
        ClientConfig {
            database_path: owner_store.path().join("owner.sqlite"),
            vault_id: VaultId(vault_id),
            device_id: DeviceId(owner_device_id),
        },
        DatabaseKey::new(&[31; 32]).unwrap(),
    )
    .unwrap();
    owner_client.unlock(&profile, &header, PHRASE).unwrap();
    let approval: ApproveComputerEnrollmentRequest = serde_json::from_str(
        &owner
            .approve_computer_enrollment_with_client(true, &owner_client)
            .unwrap(),
    )
    .unwrap();
    let status = ComputerEnrollmentStatus {
        state: EnrollmentState::Approved,
        expires_in_seconds: 60,
        transcript: Some(approval.transcript),
        encrypted_key_package: Some(approval.encrypted_key_package),
        transfer_nonce: Some(approval.transfer_nonce),
        owner_proof: Some(approval.owner_proof),
    };
    let material = VaultMaterial {
        profile: serde_json::to_value(&profile).unwrap(),
        check_header: URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header).unwrap()),
        fingerprint: profile.fingerprint().unwrap(),
        key_epoch: profile.key_epoch,
        admission_public_key: URL_SAFE_NO_PAD.encode([0; 32]),
    };
    (status, material)
}
