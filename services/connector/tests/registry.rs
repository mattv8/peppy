//! The connector's single vault binding: complete under the enrollment lock, the one-vault rule,
//! replay, losing installs, custody retry, restart reopen, revoke, and crash-finished cleanup.

use std::{fs, sync::Arc, time::Duration};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use peppy_client_core::{Client, ClientConfig, DatabaseKey};
use peppy_connector::{
    bridge::BridgeSupervisor,
    config::WorkerConfig,
    enrollment::{EnrollmentError, EnrollmentManager},
    registry::{ConnectorRegistry, StateLock, vault_state_dir},
    runtime::{RuntimeError, VaultRuntime},
    socket::BridgeEndpoint,
};
use peppy_crypto::{KeyProfile, create_vault_check_header, derive_root_key};
use peppy_domain::{DeviceId, VaultId};
use peppy_hosted_api::{
    computer_enrollment::{
        ApproveComputerEnrollmentRequest, ComputerEnrollmentCreated, ComputerEnrollmentStatus,
        ComputerPairingQr,
    },
    connectors::{
        ConnectorWorkerActivateRequest, ConnectorWorkerCompleteRequest,
        ConnectorWorkerPrepareRequest,
    },
    enrollment::{AdmissionComplete, EnrollmentRole, EnrollmentState, VaultMaterial},
};
use peppy_hosted_client::newenrollment::{ClientKind, EnrollmentClient};
use peppy_worker_custody::Custody;
use tokio::sync::Barrier;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

fn config(root: &tempfile::TempDir) -> WorkerConfig {
    WorkerConfig {
        api_url: "http://127.0.0.1:1".into(),
        public_api_url: "https://enroll.example".into(),
        state_dir: root.path().join("state"),
        key_file: root.path().join("storage-key"),
        worker_token_file: root.path().join("worker-token"),
        bind_addr: "127.0.0.1:8092".parse().unwrap(),
        socket_dir: root.path().join("bridge"),
        token_dir: root.path().join("runtime"),
        bridge_uid: 0,
    }
}

fn bridge(config: &WorkerConfig) -> Arc<BridgeSupervisor> {
    BridgeSupervisor::new(
        BridgeEndpoint {
            socket_dir: config.socket_dir.clone(),
            token_dir: config.token_dir.clone(),
            bridge_uid: config.bridge_uid,
        },
        config.state_dir.join("bridge-store.key"),
    )
}

/// Runs prepare, owner approval and activate for `vault_id`; returns the admission to complete.
fn approve(manager: &mut EnrollmentManager, vault_id: Uuid) -> ConnectorWorkerCompleteRequest {
    let owner_device_id = Uuid::new_v4();
    let prepared = manager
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
    let root = derive_root_key("correct horse battery staple", &profile).unwrap();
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
        .unlock(&profile, &header, "correct horse battery staple")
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

#[tokio::test]
async fn open_without_a_binding_has_nothing_bound() {
    let root = tempfile::tempdir().unwrap();
    let config = config(&root);
    let registry = ConnectorRegistry::open(config.clone(), bridge(&config)).unwrap();

    assert!(registry.bound().await.is_none());
}

#[tokio::test]
async fn complete_binds_the_installed_vault_and_get_checks_vault_and_device() {
    let root = tempfile::tempdir().unwrap();
    let config = config(&root);
    let registry = ConnectorRegistry::open(config.clone(), bridge(&config)).unwrap();
    let mut manager = EnrollmentManager::new(config.clone());
    let request = approve(&mut manager, Uuid::new_v4());
    let (vault_id, device_id) = (request.vault_id, request.admission.device_id);

    registry.complete(&mut manager, request).await.unwrap();

    assert!(registry.get(vault_id, device_id).await.is_some());
    assert!(registry.get(Uuid::new_v4(), device_id).await.is_none());
    assert!(registry.get(vault_id, Uuid::new_v4()).await.is_none());
}

#[tokio::test]
async fn a_second_vault_is_refused_while_one_is_bound_and_leaves_no_state() {
    let root = tempfile::tempdir().unwrap();
    let config = config(&root);
    let registry = ConnectorRegistry::open(config.clone(), bridge(&config)).unwrap();
    let mut manager = EnrollmentManager::new(config.clone());
    let first = approve(&mut manager, Uuid::new_v4());
    registry.complete(&mut manager, first).await.unwrap();

    let second = approve(&mut manager, Uuid::new_v4());
    let second_vault = second.vault_id;
    let refused = registry.complete(&mut manager, second).await;

    assert!(matches!(
        refused,
        Err(EnrollmentError::Runtime(RuntimeError::InUse))
    ));
    assert!(!vault_state_dir(&config.state_dir, second_vault).exists());
}

#[tokio::test]
async fn a_failed_binding_write_keeps_the_install_for_a_retry_without_a_second_identity() {
    let root = tempfile::tempdir().unwrap();
    let config = config(&root);
    let registry = ConnectorRegistry::open(config.clone(), bridge(&config)).unwrap();
    let mut manager = EnrollmentManager::new(config.clone());
    let request = approve(&mut manager, Uuid::new_v4());
    let (operation_id, device_id) = (request.operation_id, request.admission.device_id);
    // Make the registry's own binding write fail: its custody root stops being a directory.
    let custody_root = config.state_dir.join("registry-custody");
    let parked = config.state_dir.join("registry-custody.parked");
    fs::rename(&custody_root, &parked).unwrap();
    fs::write(&custody_root, b"not a directory").unwrap();

    assert!(
        registry
            .complete(&mut manager, request.clone())
            .await
            .is_err()
    );

    assert!(registry.bound().await.is_none());
    assert!(
        manager.installed(operation_id).is_some(),
        "a failed binding write must keep the prepared install"
    );
    fs::remove_file(&custody_root).unwrap();
    fs::rename(&parked, &custody_root).unwrap();

    let retried = registry.complete(&mut manager, request).await.unwrap();

    assert_eq!(retried.device_id().0, device_id);
    assert!(manager.installed(operation_id).is_none());
}

#[tokio::test]
async fn a_binding_left_before_the_vault_was_sealed_is_cleared_at_open() {
    let root = tempfile::tempdir().unwrap();
    let config = config(&root);
    drop(ConnectorRegistry::open(config.clone(), bridge(&config)).unwrap());
    let mut manager = EnrollmentManager::new(config.clone());
    let request = approve(&mut manager, Uuid::new_v4());
    let (vault_id, device_id) = (request.vault_id, request.admission.device_id);
    manager.complete(request).unwrap();
    // The crash point: the binding was written, the vault was never sealed (no custody record).
    let custody =
        Custody::open_existing(config.state_dir.join("registry-custody"), &config.key_file)
            .unwrap();
    let record = serde_json::json!({
        "binding": { "vault_id": vault_id, "device_id": device_id, "cleanup_pending": false },
        "revoked_fences": [],
    });
    custody
        .store(
            "binding",
            b"peppy-connector-binding-v1",
            &serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();

    let reopened = ConnectorRegistry::open(config.clone(), bridge(&config))
        .expect("an unsealed binding must not stop the worker");

    assert!(reopened.bound().await.is_none());
    assert!(reopened.is_fenced(vault_id, device_id).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_completions_bind_exactly_one_vault() {
    let root = tempfile::tempdir().unwrap();
    let config = config(&root);
    let registry = Arc::new(ConnectorRegistry::open(config.clone(), bridge(&config)).unwrap());
    let mut first_manager = EnrollmentManager::new(config.clone());
    let mut second_manager = EnrollmentManager::new(config.clone());
    let first = approve(&mut first_manager, Uuid::new_v4());
    let second = approve(&mut second_manager, Uuid::new_v4());
    let (first_vault, second_vault) = (first.vault_id, second.vault_id);
    let barrier = Arc::new(Barrier::new(2));

    let run = |mut manager: EnrollmentManager, request: ConnectorWorkerCompleteRequest| {
        let registry = registry.clone();
        let barrier = barrier.clone();
        async move {
            barrier.wait().await;
            registry.complete(&mut manager, request).await
        }
    };
    let (a, b) = tokio::join!(
        tokio::spawn(run(first_manager, first)),
        tokio::spawn(run(second_manager, second))
    );
    let (a, b) = (a.unwrap(), b.unwrap());

    let outcomes = [a.is_ok(), b.is_ok()];
    assert_eq!(outcomes.iter().filter(|ok| **ok).count(), 1);
    assert!(matches!(
        if a.is_err() { a } else { b },
        Err(EnrollmentError::Runtime(RuntimeError::InUse))
    ));
    let bound = registry.bound().await.unwrap().vault_id().0;
    let loser = if bound == first_vault {
        second_vault
    } else {
        assert_eq!(bound, second_vault);
        first_vault
    };
    assert!(!vault_state_dir(&config.state_dir, loser).exists());
}

#[tokio::test]
async fn replayed_completion_after_a_lost_response_returns_the_same_binding() {
    let root = tempfile::tempdir().unwrap();
    let config = config(&root);
    let registry = ConnectorRegistry::open(config.clone(), bridge(&config)).unwrap();
    let mut manager = EnrollmentManager::new(config.clone());
    let request = approve(&mut manager, Uuid::new_v4());
    let (vault_id, device_id) = (request.vault_id, request.admission.device_id);
    registry
        .complete(&mut manager, request.clone())
        .await
        .unwrap();

    let replayed = registry.complete(&mut manager, request).await.unwrap();

    assert_eq!(replayed.vault_id().0, vault_id);
    assert_eq!(replayed.device_id().0, device_id);
}

#[tokio::test]
async fn a_custody_failure_keeps_the_install_and_a_retry_binds() {
    let root = tempfile::tempdir().unwrap();
    let config = config(&root);
    let registry = ConnectorRegistry::open(config.clone(), bridge(&config)).unwrap();
    let mut manager = EnrollmentManager::new(config.clone());
    let request = approve(&mut manager, Uuid::new_v4());
    let (vault_id, device_id) = (request.vault_id, request.admission.device_id);
    // A file where the vault's custody directory belongs makes the sealed write fail.
    let vault_dir = vault_state_dir(&config.state_dir, vault_id);
    fs::create_dir_all(&vault_dir).unwrap();
    fs::write(vault_dir.join("custody"), b"not a directory").unwrap();

    assert!(
        registry
            .complete(&mut manager, request.clone())
            .await
            .is_err()
    );
    assert!(registry.bound().await.is_none());

    fs::remove_file(vault_dir.join("custody")).unwrap();
    let retried = registry.complete(&mut manager, request).await.unwrap();

    assert_eq!(retried.vault_id().0, vault_id);
    assert_eq!(retried.device_id().0, device_id);
}

#[tokio::test]
async fn a_losing_install_is_cleaned_and_fenced_when_another_vault_binds() {
    let root = tempfile::tempdir().unwrap();
    let config = config(&root);
    let registry = ConnectorRegistry::open(config.clone(), bridge(&config)).unwrap();
    let mut manager = EnrollmentManager::new(config.clone());
    // An admitted install that never reached the registry, as after a crash mid-enrollment.
    let losing = approve(&mut manager, Uuid::new_v4());
    let (losing_vault, losing_device) = (losing.vault_id, losing.admission.device_id);
    manager.complete(losing).unwrap();
    let losing_db = vault_state_dir(&config.state_dir, losing_vault).join("vault.sqlite");
    assert!(
        losing_db.exists(),
        "the admitted install created local state"
    );

    let winner = approve(&mut manager, Uuid::new_v4());
    let winner_vault = winner.vault_id;
    registry.complete(&mut manager, winner).await.unwrap();

    assert_eq!(registry.bound().await.unwrap().vault_id().0, winner_vault);
    assert!(!losing_db.exists(), "the losing install must be cleaned");
    assert!(registry.is_fenced(losing_vault, losing_device).await);
}

#[tokio::test]
async fn restart_reopens_the_bound_vault() {
    let root = tempfile::tempdir().unwrap();
    let config = config(&root);
    let registry = ConnectorRegistry::open(config.clone(), bridge(&config)).unwrap();
    let mut manager = EnrollmentManager::new(config.clone());
    let request = approve(&mut manager, Uuid::new_v4());
    let (vault_id, device_id) = (request.vault_id, request.admission.device_id);
    registry.complete(&mut manager, request).await.unwrap();
    drop(registry);

    let reopened = ConnectorRegistry::open(config.clone(), bridge(&config)).unwrap();

    let bound = reopened.bound().await.expect("the vault must reopen");
    assert_eq!(bound.vault_id().0, vault_id);
    assert_eq!(bound.device_id().0, device_id);
}

#[tokio::test]
async fn revoke_unbinds_and_frees_the_worker_for_a_new_vault() {
    let root = tempfile::tempdir().unwrap();
    let config = config(&root);
    let registry = ConnectorRegistry::open(config.clone(), bridge(&config)).unwrap();
    let mut manager = EnrollmentManager::new(config.clone());
    let request = approve(&mut manager, Uuid::new_v4());
    let (vault_id, device_id) = (request.vault_id, request.admission.device_id);
    registry.complete(&mut manager, request).await.unwrap();

    registry
        .revoke(&mut manager, vault_id, device_id)
        .await
        .unwrap();

    assert!(registry.bound().await.is_none());
    assert!(registry.get(vault_id, device_id).await.is_none());
    drop(registry);
    let reopened = ConnectorRegistry::open(config.clone(), bridge(&config)).unwrap();
    assert!(
        reopened.bound().await.is_none(),
        "unbinding must be durable"
    );
    let next = approve(&mut manager, Uuid::new_v4());
    reopened
        .complete(&mut manager, next)
        .await
        .expect("a revoked worker must accept a new vault");
}

#[tokio::test]
async fn revoking_an_unbound_pair_cleans_and_fences_it() {
    let root = tempfile::tempdir().unwrap();
    let config = config(&root);
    let registry = ConnectorRegistry::open(config.clone(), bridge(&config)).unwrap();
    let mut manager = EnrollmentManager::new(config.clone());
    let (vault, device) = (Uuid::new_v4(), Uuid::new_v4());
    let leftover = vault_state_dir(&config.state_dir, vault);
    fs::create_dir_all(&leftover).unwrap();
    fs::write(leftover.join("vault.sqlite"), b"leftover").unwrap();

    registry.revoke(&mut manager, vault, device).await.unwrap();

    assert!(registry.bound().await.is_none());
    assert!(!leftover.join("vault.sqlite").exists());
    assert!(registry.is_fenced(vault, device).await);
}

#[tokio::test]
async fn a_cleanup_whose_local_deletion_ran_finishes_at_open_and_fences_the_pair() {
    let root = tempfile::tempdir().unwrap();
    let config = config(&root);
    let registry = ConnectorRegistry::open(config.clone(), bridge(&config)).unwrap();
    let mut manager = EnrollmentManager::new(config.clone());
    let request = approve(&mut manager, Uuid::new_v4());
    let (vault_id, device_id) = (request.vault_id, request.admission.device_id);
    registry.complete(&mut manager, request).await.unwrap();

    // A directory where the store key file belongs makes the revoke fail after the cleanup is
    // recorded as pending and before any local deletion.
    let key = config.state_dir.join("bridge-store.key");
    fs::create_dir(&key).unwrap();
    assert!(
        registry
            .revoke(&mut manager, vault_id, device_id)
            .await
            .is_err()
    );
    // The crash point: the local deletion ran, the registry commit did not.
    VaultRuntime::cleanup_state_dir(&vault_state_dir(&config.state_dir, vault_id)).unwrap();
    drop(registry);
    fs::remove_dir(&key).unwrap();

    let reopened = ConnectorRegistry::open(config.clone(), bridge(&config))
        .expect("a finished local deletion must not stop the worker");

    assert!(reopened.bound().await.is_none());
    assert!(reopened.is_fenced(vault_id, device_id).await);
}

#[tokio::test]
async fn pending_cleanup_rejects_login_after_restart_and_allows_retry() {
    use peppy_connector::http::{ConnectorService, ServiceError};
    use peppy_connector::service::ConnectorWorker;
    use peppy_hosted_api::connectors::ConnectorWorkerLoginStartRequest;

    let root = tempfile::tempdir().unwrap();
    let config = config(&root);
    let registry = ConnectorRegistry::open(config.clone(), bridge(&config)).unwrap();
    let mut manager = EnrollmentManager::new(config.clone());
    let request = approve(&mut manager, Uuid::new_v4());
    let (vault, device) = (request.vault_id, request.admission.device_id);
    registry
        .complete(&mut manager, request.clone())
        .await
        .unwrap();
    let key = config.state_dir.join("bridge-store.key");
    fs::create_dir(&key).unwrap();
    assert!(registry.revoke(&mut manager, vault, device).await.is_err());
    assert!(registry.complete(&mut manager, request).await.is_err());
    drop(registry);

    let peer = bridge(&config);
    let registry = Arc::new(ConnectorRegistry::open(config.clone(), peer.clone()).unwrap());
    registry.start(CancellationToken::new()).await;
    let service = ConnectorWorker::new(config, peer, registry.clone());
    let result = service
        .login_start(ConnectorWorkerLoginStartRequest {
            vault_id: vault,
            device_id: device,
            network: "whatsapp".into(),
            flow: "qr".into(),
        })
        .await;
    assert!(
        matches!(result, Err(ServiceError::Rejected { status, .. }) if status == axum::http::StatusCode::NOT_FOUND)
    );
    fs::remove_dir(&key).unwrap();
    registry.revoke(&mut manager, vault, device).await.unwrap();
    assert!(registry.is_fenced(vault, device).await);
}

#[tokio::test]
async fn start_and_shutdown_join_the_sync_loop() {
    let root = tempfile::tempdir().unwrap();
    let config = config(&root);
    let registry = ConnectorRegistry::open(config.clone(), bridge(&config)).unwrap();
    let mut manager = EnrollmentManager::new(config.clone());
    let request = approve(&mut manager, Uuid::new_v4());
    registry.complete(&mut manager, request).await.unwrap();
    let shutdown = CancellationToken::new();

    registry.start(shutdown.clone()).await;
    tokio::time::timeout(Duration::from_secs(10), registry.shutdown())
        .await
        .expect("shutdown must cancel and join the sync loop");
}

#[test]
fn state_directory_allows_only_one_owner() {
    let root = tempfile::tempdir().unwrap();
    let _first = StateLock::acquire(root.path()).unwrap();

    assert!(StateLock::acquire(root.path()).is_err());
}
