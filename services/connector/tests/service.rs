//! The worker service behind the internal HTTP router: enrollment, the one-vault rule, device
//! matching, the login relay through a fake Go peer, and revocation.

use std::{
    fs,
    os::unix::fs::MetadataExt,
    sync::{Arc, Mutex},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use peppy_client_core::{Client, ClientConfig, DatabaseKey};
use peppy_connector::{
    bridge::BridgeSupervisor,
    bridge_protocol::{
        AccountState, Body, Frame, Hello, HelloOk, LoginStart, LoginStepFrame, NetworkDescriptor,
        decode, encode,
    },
    config::WorkerConfig,
    http::{BODY_MAX_BYTES, ControlToken, router},
    registry::ConnectorRegistry,
    service::ConnectorWorker,
    service::fit_login_steps,
    socket::{BridgeEndpoint, SOCKET_NAME},
};
use peppy_crypto::{KeyProfile, create_vault_check_header, derive_root_key};
use peppy_domain::{DeviceId, VaultId};
use peppy_hosted_api::connectors::ConnectorAccountState;
use peppy_hosted_api::connectors::{ConnectorWorkerLoginStepsResponse, LoginStep, LoginStepEntry};
use peppy_hosted_api::{
    computer_enrollment::{
        ApproveComputerEnrollmentRequest, ComputerEnrollmentCreated, ComputerEnrollmentStatus,
        ComputerPairingQr,
    },
    connectors::{
        ConnectorWorkerActivateRequest, ConnectorWorkerActivateResponse,
        ConnectorWorkerCompleteRequest, ConnectorWorkerCompleteResponse,
        ConnectorWorkerPrepareRequest, ConnectorWorkerPrepareResponse,
    },
    enrollment::{AdmissionComplete, EnrollmentRole, EnrollmentState, VaultMaterial},
};
use peppy_hosted_client::newenrollment::{ClientKind, EnrollmentClient};
use reqwest::StatusCode;
use serde::Serialize;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    net::{UnixListener, UnixStream},
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";
const PEER_WAIT: Duration = Duration::from_secs(10);
const OWNER_PASSPHRASE: &str = "correct horse battery staple";

struct Rig {
    _root: TempDir,
    bridge: Arc<BridgeSupervisor>,
    listener: UnixListener,
    base: String,
    client: reqwest::Client,
    shutdown: CancellationToken,
    vault_response: Arc<Mutex<Value>>,
    registry: Arc<ConnectorRegistry>,
}

fn config(root: &TempDir) -> WorkerConfig {
    WorkerConfig {
        api_url: "http://127.0.0.1:1".into(),
        public_api_url: "https://enroll.example".into(),
        state_dir: root.path().join("state"),
        key_file: root.path().join("storage-key"),
        worker_token_file: root.path().join("worker-token"),
        bind_addr: "127.0.0.1:8092".parse().unwrap(),
        socket_dir: root.path().join("bridge"),
        token_dir: root.path().join("runtime"),
        bridge_uid: fs::metadata(root.path()).unwrap().uid(),
    }
}

// Fixture an already-applied registration; owner-authenticated replay is covered by core tests.
fn accepted_registration(rig: &Rig, vault: Uuid, device: Uuid, cursor: i64, revoked: bool) {
    registration_with_networks(rig, vault, device, cursor, revoked, "[\"whatsapp\"]");
}

fn registration_with_networks(
    rig: &Rig,
    vault: Uuid,
    device: Uuid,
    cursor: i64,
    revoked: bool,
    networks: &str,
) {
    let config = config(&rig._root);
    let state = config.state_dir.join("vaults").join(vault.to_string());
    let custody =
        peppy_worker_custody::Custody::open_existing(state.join("custody"), &config.key_file)
            .unwrap();
    let aad = format!("peppy-connector-runtime-v1:{vault}:{device}");
    let record = custody.load("runtime", aad.as_bytes()).unwrap().unwrap();
    let record: Value = serde_json::from_slice(&record).unwrap();
    let key: Vec<u8> = serde_json::from_value(record["database_key"].clone()).unwrap();
    let hex: String = key.iter().map(|byte| format!("{byte:02x}")).collect();
    let db = rusqlite::Connection::open(state.join("vault.sqlite")).unwrap();
    db.execute_batch(&format!("PRAGMA key = \"x'{hex}'\";"))
        .unwrap();
    db.execute(
        "INSERT INTO network_connector_registrations(connector_device_id,cursor,networks_json,revoked,producer_device_id) VALUES(?1,?2,?3,?4,?5)",
        rusqlite::params![device.to_string(), cursor, networks, revoked, Uuid::new_v4().to_string()],
    ).unwrap();
}

/// Starts the HTTP router over a real service, a real bridge supervisor and a real registry.
/// The bridge loop runs only when `start_bridge` is set, so the enrollment tests see no peer.
async fn rig(start_bridge: bool) -> Rig {
    let root = tempfile::tempdir().unwrap();
    let mut config = config(&root);
    let vault_response = Arc::new(Mutex::new(Value::Null));
    let response = vault_response.clone();
    let api = axum::Router::new().route(
        "/v1/vault",
        axum::routing::get(move || {
            let response = response.clone();
            async move { axum::Json(response.lock().unwrap().clone()) }
        }),
    );
    let api_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    config.api_url = format!("http://{}", api_listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(api_listener, api).await.unwrap() });
    fs::create_dir(&config.socket_dir).unwrap();
    fs::create_dir(&config.token_dir).unwrap();
    let listener = UnixListener::bind(config.socket_dir.join(SOCKET_NAME)).unwrap();
    let bridge = BridgeSupervisor::new(
        BridgeEndpoint {
            socket_dir: config.socket_dir.clone(),
            token_dir: config.token_dir.clone(),
            bridge_uid: config.bridge_uid,
        },
        config.state_dir.join("bridge-store.key"),
    );
    let registry = Arc::new(ConnectorRegistry::open(config.clone(), bridge.clone()).unwrap());
    let shutdown = CancellationToken::new();
    if start_bridge {
        tokio::spawn(bridge.clone().run(shutdown.clone()));
    }
    let service = ConnectorWorker::new(config.clone(), bridge.clone(), registry.clone());
    let app = router(service, ControlToken::new(TOKEN.to_owned()));
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", server.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(server, app).await.unwrap();
    });
    Rig {
        _root: root,
        bridge,
        listener,
        base,
        client: reqwest::Client::new(),
        shutdown,
        vault_response,
        registry,
    }
}

impl Rig {
    async fn set_gate(&self, vault: Uuid, device: Uuid, open: bool) {
        self.registry
            .get(vault, device)
            .await
            .unwrap()
            .set_gate_open_for_test(open);
    }
    async fn post<T: Serialize>(&self, path: &str, body: &T) -> (StatusCode, Value) {
        let response = self
            .client
            .post(format!("{}/internal/connector/{path}", self.base))
            .bearer_auth(TOKEN)
            .json(body)
            .send()
            .await
            .unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        let value = if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap()
        };
        (status, value)
    }

    /// Runs prepare, owner approval, activate and complete over HTTP; returns the device id.
    async fn enroll(&self, vault: Uuid, owner: Uuid) -> Uuid {
        let (status, value) = self
            .post(
                "prepare",
                &ConnectorWorkerPrepareRequest {
                    vault_id: vault,
                    owner_device_id: owner,
                },
            )
            .await;
        assert_eq!(status, StatusCode::OK, "prepare: {value}");
        let prepared: ConnectorWorkerPrepareResponse = serde_json::from_value(value).unwrap();
        let (approved, material) = approved_status(&prepared.pairing, vault, owner);
        let device = approved
            .transcript
            .as_ref()
            .unwrap()
            .recipient
            .device
            .device_id;
        let profile: KeyProfile = serde_json::from_value(material.profile.clone()).unwrap();
        *self.vault_response.lock().unwrap() = json!({
            "vault_id": vault, "device_id": device, "owner_only_events": true,
            "key_epoch": profile.key_epoch, "profile_fingerprint": profile.fingerprint().unwrap()
        });
        let (status, value) = self
            .post(
                "activate",
                &ConnectorWorkerActivateRequest {
                    vault_id: vault,
                    operation_id: prepared.operation_id,
                    status: approved,
                },
            )
            .await;
        assert_eq!(status, StatusCode::OK, "activate: {value}");
        let _: ConnectorWorkerActivateResponse = serde_json::from_value(value).unwrap();
        let (status, value) = self
            .post(
                "complete",
                &ConnectorWorkerCompleteRequest {
                    vault_id: vault,
                    operation_id: prepared.operation_id,
                    admission: AdmissionComplete {
                        vault_id: vault,
                        device_id: device,
                        role: EnrollmentRole::Device,
                        material,
                    },
                },
            )
            .await;
        assert_eq!(status, StatusCode::OK, "complete: {value}");
        let completed: ConnectorWorkerCompleteResponse = serde_json::from_value(value).unwrap();
        assert_eq!(completed.device_id, device);
        device
    }
}

#[tokio::test]
async fn login_refuses_cached_registration_without_matching_owner_event_server() {
    let rig = rig(true).await;
    let _peer = accept_hello(&rig.listener, whatsapp()).await;
    wait_connected(&rig.bridge).await;
    let vault = Uuid::new_v4();
    let device = rig.enroll(vault, Uuid::new_v4()).await;
    accepted_registration(&rig, vault, device, 1, false);
    rig.set_gate(vault, device, true).await;
    let start =
        json!({ "vault_id": vault, "device_id": device, "network": "whatsapp", "flow": "qr" });
    let (status, value) = rig.post("login_start", &start).await;
    assert_eq!(status, StatusCode::OK);
    let login_id = value["login_id"].as_str().unwrap();
    let input =
        json!({ "vault_id": vault, "device_id": device, "login_id": login_id, "fields": {} });
    for response in [
        json!({ "vault_id": vault, "device_id": device }),
        json!({ "vault_id": vault, "device_id": device, "owner_only_events": false }),
        json!({ "vault_id": Uuid::new_v4(), "device_id": device, "owner_only_events": true }),
        json!({ "vault_id": vault, "device_id": Uuid::new_v4(), "owner_only_events": true }),
        json!({ "vault_id": vault, "device_id": device, "owner_only_events": true, "extra": "x".repeat(9 * 1024 * 1024) }),
    ] {
        rig.set_gate(vault, device, true).await;
        *rig.vault_response.lock().unwrap() = response;
        assert_eq!(
            rig.post("login_start", &start).await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        rig.set_gate(vault, device, true).await;
        assert_eq!(
            rig.post("login_input", &input).await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
    }
    *rig.vault_response.lock().unwrap() =
        json!({ "vault_id": vault, "device_id": device, "owner_only_events": true });
    rig.set_gate(vault, device, true).await;
    assert_eq!(rig.post("login_start", &start).await.0, StatusCode::OK);
    rig.shutdown.cancel();
}

#[tokio::test]
async fn login_admission_requires_open_gate_and_the_original_network() {
    let rig = rig(true).await;
    let mut peer = accept_hello(&rig.listener, whatsapp()).await;
    wait_connected(&rig.bridge).await;
    let vault = Uuid::new_v4();
    let device = rig.enroll(vault, Uuid::new_v4()).await;
    accepted_registration(&rig, vault, device, 1, false);
    let start =
        json!({ "vault_id": vault, "device_id": device, "network": "whatsapp", "flow": "qr" });
    assert_eq!(
        rig.post("login_start", &start).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    rig.set_gate(vault, device, true).await;
    let (status, value) = rig.post("login_start", &start).await;
    assert_eq!(status, StatusCode::OK);
    let login_id: Uuid = value["login_id"].as_str().unwrap().parse().unwrap();
    assert_eq!(next_login_start(&mut peer).await.login_id, login_id);
    let input = json!({ "vault_id": vault, "device_id": device, "login_id": login_id, "fields": {"confirm": "yes"} });
    registration_with_networks(&rig, vault, device, 2, false, "[\"signal\"]");
    assert_eq!(
        rig.post("login_input", &input).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    registration_with_networks(&rig, vault, device, 3, false, "[\"whatsapp\"]");
    // Model the evaluated gate closing after a legacy device joins the roster.
    rig.set_gate(vault, device, false).await;
    assert_eq!(
        rig.post("login_start", &start).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        rig.post("login_input", &input).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    let cancel = json!({ "vault_id": vault, "device_id": device, "login_id": login_id });
    assert_eq!(
        rig.post("login_cancel", &cancel).await.0,
        StatusCode::NO_CONTENT
    );
    let steps = json!({ "vault_id": vault, "device_id": device, "login_id": login_id, "after": 0 });
    assert_eq!(rig.post("login_steps", &steps).await.0, StatusCode::OK);
    rig.shutdown.cancel();
}

fn approved_status(
    pairing: &ComputerPairingQr,
    vault_id: Uuid,
    owner_device_id: Uuid,
) -> (ComputerEnrollmentStatus, VaultMaterial) {
    let profile = KeyProfile::new(vault_id, 3).unwrap();
    let root = derive_root_key(OWNER_PASSPHRASE, &profile).unwrap();
    let header = create_vault_check_header(&root, profile.clone()).unwrap();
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
    owner_client
        .unlock(&profile, &header, OWNER_PASSPHRASE)
        .unwrap();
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

// ---- fake Go peer -------------------------------------------------------------------------

async fn accept_hello(listener: &UnixListener, networks: Vec<NetworkDescriptor>) -> UnixStream {
    let (mut stream, _) = timeout(PEER_WAIT, listener.accept())
        .await
        .unwrap()
        .unwrap();
    let frame = read_frame(&mut stream).await;
    let Body::Hello(Hello { .. }) = frame.body.clone() else {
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
    stream
}

async fn read_frame(stream: &mut UnixStream) -> Frame {
    use tokio::io::AsyncReadExt;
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
    use tokio::io::AsyncWriteExt;
    stream.write_all(&encode(frame).unwrap()).await.unwrap();
}

/// Reads the next logout frame and confirms it as the Go peer does: `account_state` with
/// `logged_out`, `replyTo` the logout frame's id.
async fn confirm_next_logout(stream: &mut UnixStream) {
    loop {
        let frame = read_frame(stream).await;
        if let Body::Logout(logout) = &frame.body {
            let confirmed = AccountState {
                network: logout.network.clone(),
                account_id: logout.account_id.clone(),
                state: ConnectorAccountState::LoggedOut,
                display_name: None,
            };
            write_frame(stream, &reply(frame.id, Body::AccountState(confirmed))).await;
            return;
        }
    }
}

/// Reads frames until one matches, skipping the supervisor's own pause/resume traffic.
async fn next_login_start(stream: &mut UnixStream) -> LoginStart {
    loop {
        match read_frame(stream).await.body {
            Body::LoginStart(start) => return start,
            _ => continue,
        }
    }
}

fn reply(to: Uuid, body: Body) -> Frame {
    Frame {
        id: Uuid::new_v4(),
        reply_to: Some(to),
        body,
    }
}

fn whatsapp() -> Vec<NetworkDescriptor> {
    vec![NetworkDescriptor {
        id: "whatsapp".into(),
        name: "WhatsApp".into(),
        login_flows: Vec::new(),
        send_supported: true,
    }]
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

// ---- tests --------------------------------------------------------------------------------

#[tokio::test]
async fn networks_are_served_from_the_bridge_hello() {
    let rig = rig(true).await;
    let _peer = accept_hello(&rig.listener, whatsapp()).await;
    wait_connected(&rig.bridge).await;
    let (status, value) = rig.post("networks", &json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["networks"][0]["id"], "whatsapp");
    assert_eq!(value["networks"][0]["send_supported"], true);
}

#[tokio::test]
async fn prepare_activate_complete_and_cancel_run_through_the_router() {
    let rig = rig(false).await;
    let vault = Uuid::new_v4();
    let owner = Uuid::new_v4();
    let device = rig.enroll(vault, owner).await;

    let (status, value) = rig
        .post("status", &json!({ "vault_id": vault, "device_id": device }))
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");

    let other = Uuid::new_v4();
    let (status, value) = rig
        .post(
            "prepare",
            &ConnectorWorkerPrepareRequest {
                vault_id: other,
                owner_device_id: owner,
            },
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{value}");
    assert_eq!(value["code"], "connector_in_use");
}

#[tokio::test]
async fn cancel_removes_an_unactivated_claim() {
    let rig = rig(false).await;
    let vault = Uuid::new_v4();
    let owner = Uuid::new_v4();
    let (status, value) = rig
        .post(
            "prepare",
            &ConnectorWorkerPrepareRequest {
                vault_id: vault,
                owner_device_id: owner,
            },
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let invitation = value["operation_id"].as_str().unwrap().to_owned();
    let (status, _) = rig
        .post(
            "cancel",
            &json!({ "vault_id": vault, "owner_device_id": owner, "invitation_id": invitation }),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn a_second_vault_is_refused_with_409_connector_in_use() {
    let rig = rig(false).await;
    let vault = Uuid::new_v4();
    let owner = Uuid::new_v4();
    rig.enroll(vault, owner).await;
    let (status, value) = rig
        .post(
            "prepare",
            &ConnectorWorkerPrepareRequest {
                vault_id: Uuid::new_v4(),
                owner_device_id: owner,
            },
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(value["code"], "connector_in_use");
}

#[tokio::test]
async fn status_accounts_and_revoke_need_the_bound_vault_and_device() {
    let rig = rig(false).await;
    let vault = Uuid::new_v4();
    let owner = Uuid::new_v4();
    let device = rig.enroll(vault, owner).await;
    let stranger = Uuid::new_v4();

    let (status, value) = rig
        .post(
            "status",
            &json!({ "vault_id": vault, "device_id": stranger }),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value["code"], "connector_not_found");
    let (status, _) = rig
        .post(
            "accounts",
            &json!({ "vault_id": vault, "device_id": device }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = rig
        .post(
            "accounts",
            &json!({ "vault_id": Uuid::new_v4(), "device_id": device }),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // An unbound pair is cleaned and fenced, and the bound device keeps its binding.
    let (status, _) = rig
        .post(
            "revoke",
            &json!({ "vault_id": vault, "device_id": stranger }),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = rig
        .post("status", &json!({ "vault_id": vault, "device_id": device }))
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = rig
        .post("revoke", &json!({ "vault_id": vault, "device_id": device }))
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Revocation unbinds, so the status route no longer matches and another vault can enroll.
    let (status, _) = rig
        .post("status", &json!({ "vault_id": vault, "device_id": device }))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = rig
        .post(
            "prepare",
            &ConnectorWorkerPrepareRequest {
                vault_id: Uuid::new_v4(),
                owner_device_id: owner,
            },
        )
        .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn failed_revoke_refuses_new_login_work_but_keeps_status() {
    let rig = rig(false).await;
    let vault = Uuid::new_v4();
    let device = rig.enroll(vault, Uuid::new_v4()).await;
    fs::create_dir(config(&rig._root).state_dir.join("bridge-store.key")).unwrap();
    let pair = json!({ "vault_id": vault, "device_id": device });
    assert_eq!(
        rig.post("revoke", &pair).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(rig.post("status", &pair).await.0, StatusCode::OK);
    let start =
        json!({ "vault_id": vault, "device_id": device, "network": "whatsapp", "flow": "qr" });
    assert_eq!(
        rig.post("login_start", &start).await.0,
        StatusCode::NOT_FOUND
    );
    let input =
        json!({ "vault_id": vault, "device_id": device, "login_id": Uuid::new_v4(), "fields": {} });
    assert_eq!(
        rig.post("login_input", &input).await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn login_routes_report_503_while_the_bridge_is_offline() {
    let rig = rig(false).await;
    let vault = Uuid::new_v4();
    let device = rig.enroll(vault, Uuid::new_v4()).await;
    let (status, value) = rig
        .post(
            "login_start",
            &json!({ "vault_id": vault, "device_id": device, "network": "whatsapp", "flow": "qr" }),
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{value}");
    assert_eq!(value["code"], "unavailable");
}

#[tokio::test]
async fn login_start_requires_an_accepted_network_registration() {
    let rig = rig(true).await;
    let _peer = accept_hello(&rig.listener, whatsapp()).await;
    wait_connected(&rig.bridge).await;
    let vault = Uuid::new_v4();
    let device = rig.enroll(vault, Uuid::new_v4()).await;
    rig.set_gate(vault, device, true).await;
    let (status, _) = rig
        .post(
            "login_start",
            &json!({ "vault_id": vault, "device_id": device, "network": "whatsapp", "flow": "qr" }),
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let input =
        json!({ "vault_id": vault, "device_id": device, "login_id": Uuid::new_v4(), "fields": {} });
    assert_eq!(
        rig.post("login_input", &input).await.0,
        StatusCode::NOT_FOUND
    );
    accepted_registration(&rig, vault, device, 1, false);
    let (status, value) = rig.post("login_input", &input).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value["code"], "login_not_found");
    let wrong = json!({ "vault_id": vault, "device_id": device, "network": "other", "flow": "qr" });
    assert_eq!(
        rig.post("login_start", &wrong).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    accepted_registration(&rig, vault, device, 2, true);
    let start =
        json!({ "vault_id": vault, "device_id": device, "network": "whatsapp", "flow": "qr" });
    assert_eq!(
        rig.post("login_start", &start).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        rig.post("login_input", &input).await.0,
        StatusCode::NOT_FOUND
    );
    rig.shutdown.cancel();
}

#[tokio::test]
async fn login_relay_goes_through_the_bridge_for_the_bound_device() {
    let rig = rig(true).await;
    // Accept before the slow enrollment crypto: a hello left unanswered past the 5 s handshake
    // deadline makes the supervisor reconnect underneath the test.
    let mut peer = accept_hello(&rig.listener, whatsapp()).await;
    wait_connected(&rig.bridge).await;
    let vault = Uuid::new_v4();
    let device = rig.enroll(vault, Uuid::new_v4()).await;
    accepted_registration(&rig, vault, device, 1, false);
    rig.set_gate(vault, device, true).await;

    let (status, value) = rig
        .post(
            "login_start",
            &json!({ "vault_id": vault, "device_id": device, "network": "whatsapp", "flow": "qr" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    let login_id: Uuid = value["login_id"].as_str().unwrap().parse().unwrap();
    let start = next_login_start(&mut peer).await;
    assert_eq!(
        (start.network.as_str(), start.login_id),
        ("whatsapp", login_id)
    );

    let step = Frame {
        id: Uuid::new_v4(),
        reply_to: None,
        body: Body::LoginStep(LoginStepFrame {
            login_id,
            step_seq: 1,
            step: peppy_hosted_api::connectors::LoginStep::Wait { message: None },
        }),
    };
    write_frame(&mut peer, &step).await;
    let (status, value) = rig
        .post(
            "login_steps",
            &json!({ "vault_id": vault, "device_id": device, "login_id": login_id, "after": 0 }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["steps"][0]["seq"], 1);

    let (status, value) = rig
        .post(
            "login_input",
            &json!({
                "vault_id": vault, "device_id": device, "login_id": login_id,
                "fields": (0..9).map(|i| (format!("f{i}"), "x".to_owned())).collect::<std::collections::BTreeMap<_, _>>(),
            }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(value["code"], "login_input_invalid");

    let (status, value) = rig
        .post(
            "login_steps",
            &json!({ "vault_id": vault, "device_id": device, "login_id": Uuid::new_v4(), "after": 0 }),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value["code"], "login_not_found");

    let (status, _) = rig
        .post(
            "login_start",
            &json!({ "vault_id": vault, "device_id": device, "network": "whatsapp", "flow": "qr" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, value) = rig
        .post(
            "login_start",
            &json!({ "vault_id": vault, "device_id": device, "network": "whatsapp", "flow": "qr" }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(value["code"], "login_active");

    let (status, _) = rig
        .post(
            "login_cancel",
            &json!({ "vault_id": vault, "device_id": device, "login_id": login_id }),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    // A logout returns only after the bridge confirms `logged_out` for its frame.
    let logout_body = json!({ "vault_id": vault, "device_id": device, "network": "whatsapp", "account_id": "acct1" });
    let (logout, ()) = tokio::join!(
        rig.post("logout", &logout_body),
        confirm_next_logout(&mut peer),
    );
    assert_eq!(logout.0, StatusCode::NO_CONTENT);

    let (status, _) = rig
        .post(
            "login_cancel",
            &json!({ "vault_id": vault, "device_id": Uuid::new_v4(), "login_id": login_id }),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    rig.shutdown.cancel();
}

fn qr_step(seq: u32, payload_bytes: usize) -> LoginStepEntry {
    LoginStepEntry {
        seq,
        step: LoginStep::DisplayQr {
            data: "q".repeat(payload_bytes),
            expires_at: "2026-12-04T12:00:00Z".into(),
        },
    }
}

/// The serialized poll response, as the HTTP layer sends it.
fn body_bytes(steps: &[LoginStepEntry]) -> usize {
    serde_json::to_vec(&ConnectorWorkerLoginStepsResponse {
        steps: steps.to_vec(),
    })
    .unwrap()
    .len()
}

#[test]
fn login_steps_are_cut_to_the_body_limit_and_the_next_poll_resumes_after_the_last_seq() {
    let steps: Vec<LoginStepEntry> = (1..=17).map(|seq| qr_step(seq, 4096)).collect();

    let first = fit_login_steps(steps.clone());
    assert!(!first.is_empty() && first.len() < steps.len());
    assert!(body_bytes(&first) <= BODY_MAX_BYTES);
    assert!(
        body_bytes(&steps[..first.len() + 1]) > BODY_MAX_BYTES,
        "the cut must be the longest prefix that fits"
    );

    let last = first.last().unwrap().seq;
    let rest: Vec<LoginStepEntry> = steps.into_iter().filter(|step| step.seq > last).collect();
    let second = fit_login_steps(rest);

    assert_eq!(
        first.len() + second.len(),
        17,
        "the two polls cover every step"
    );
    assert_eq!(first[0].seq, 1);
    assert_eq!(second[0].seq, last + 1);
    assert!(body_bytes(&second) <= BODY_MAX_BYTES);
}

#[test]
fn a_single_step_larger_than_the_body_limit_is_not_returned() {
    let oversized = vec![qr_step(1, BODY_MAX_BYTES + 1)];

    assert!(fit_login_steps(oversized).is_empty());
}
