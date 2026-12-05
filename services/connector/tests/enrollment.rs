//! Enrollment state machine for the connector worker: prepare, activate,
//! complete, cancel and expiry. Mirrors `services/mcp/src/enrollment.rs`
//! minus grants and webhooks.

use std::time::{Duration, Instant};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use peppy_client_core::{Client, ClientConfig, DatabaseKey};
use peppy_connector::{
    config::WorkerConfig,
    enrollment::{CLAIM_TTL, EnrollmentManager},
};
use peppy_crypto::{KeyProfile, create_vault_check_header, derive_root_key};
use peppy_domain::{DeviceId, VaultId};
use peppy_hosted_api::{
    computer_enrollment::{
        ApproveComputerEnrollmentRequest, ComputerEnrollmentCreated, ComputerEnrollmentStatus,
        ComputerPairingQr,
    },
    connectors::{
        ConnectorWorkerActivateRequest, ConnectorWorkerCancelRequest,
        ConnectorWorkerCompleteRequest, ConnectorWorkerPrepareRequest,
        ConnectorWorkerPrepareResponse,
    },
    enrollment::{AdmissionComplete, EnrollmentRole, EnrollmentState, VaultMaterial},
};
use peppy_hosted_client::newenrollment::{ClientKind, EnrollmentClient};
use uuid::Uuid;

fn config(root: &tempfile::TempDir) -> WorkerConfig {
    WorkerConfig {
        api_url: "https://api.example".into(),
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

fn prepare_for(
    manager: &mut EnrollmentManager,
    vault_id: Uuid,
    owner_device_id: Uuid,
) -> ConnectorWorkerPrepareResponse {
    manager
        .prepare(ConnectorWorkerPrepareRequest {
            vault_id,
            owner_device_id,
        })
        .unwrap()
}

/// Runs the claimant and owner handoff exchange up to the host-owned server
/// admission boundary, and returns the admission the host would submit.
fn approved_admission(manager: &mut EnrollmentManager) -> ConnectorWorkerCompleteRequest {
    let vault_id = Uuid::new_v4();
    let owner_device_id = Uuid::new_v4();
    let prepared = prepare_for(manager, vault_id, owner_device_id);
    let (status, material) = approved_status(&prepared.pairing, vault_id, owner_device_id);
    let device_id = status
        .transcript
        .as_ref()
        .unwrap()
        .recipient
        .device
        .device_id;
    let replay_status = serde_json::to_value(&status).unwrap();
    let confirmation = manager
        .activate(ConnectorWorkerActivateRequest {
            vault_id,
            operation_id: prepared.operation_id,
            status,
        })
        .unwrap();
    let replay = manager
        .activate(ConnectorWorkerActivateRequest {
            vault_id,
            operation_id: prepared.operation_id,
            status: serde_json::from_value(replay_status).unwrap(),
        })
        .unwrap();
    assert_eq!(
        serde_json::to_value(confirmation).unwrap(),
        serde_json::to_value(replay).unwrap()
    );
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

#[test]
fn prepare_returns_a_pairing_whose_operation_is_the_invitation() {
    let root = tempfile::tempdir().unwrap();
    let mut manager = EnrollmentManager::new(config(&root));

    let prepared = prepare_for(&mut manager, Uuid::new_v4(), Uuid::new_v4());

    assert_eq!(prepared.operation_id, prepared.pairing.invitation_id);
}

#[test]
fn complete_keeps_the_installed_enrollment_until_it_is_finished() {
    let root = tempfile::tempdir().unwrap();
    let mut manager = EnrollmentManager::new(config(&root));
    let request = approved_admission(&mut manager);

    manager.complete(request.clone()).unwrap();

    let installed = manager
        .installed(request.operation_id)
        .expect("the installed enrollment is retained for a custody retry");
    assert_eq!(installed.vault_id.0, request.vault_id);
    assert_eq!(installed.device_id.0, request.admission.device_id);
    assert_eq!(installed.operation_id, request.operation_id);
    assert!(!installed.device_credential.is_empty());
}

#[test]
fn an_unfinished_install_replays_idempotently_and_a_finished_one_is_gone() {
    let root = tempfile::tempdir().unwrap();
    let mut manager = EnrollmentManager::new(config(&root));
    let request = approved_admission(&mut manager);
    manager.complete(request.clone()).unwrap();

    assert!(
        manager.complete(request.clone()).is_ok(),
        "a retry of an unfinished install must be accepted"
    );
    manager.finish(request.operation_id);

    assert!(manager.installed(request.operation_id).is_none());
    assert!(manager.complete(request).is_err());
}

#[test]
fn invalid_admission_keeps_the_verified_claimant_for_a_matching_retry() {
    let root = tempfile::tempdir().unwrap();
    let mut manager = EnrollmentManager::new(config(&root));
    let request = approved_admission(&mut manager);
    let mut invalid = request.clone();
    invalid.vault_id = Uuid::new_v4();

    assert!(manager.complete(invalid).is_err());
    assert!(manager.complete(request).is_ok());
}

#[test]
fn activation_rejects_a_valid_approval_for_the_wrong_vault_or_owner() {
    let root = tempfile::tempdir().unwrap();
    let mut manager = EnrollmentManager::new(config(&root));
    let vault_id = Uuid::new_v4();
    let owner_device_id = Uuid::new_v4();
    let prepared = prepare_for(&mut manager, vault_id, owner_device_id);

    let wrong_vault = approved_status(&prepared.pairing, Uuid::new_v4(), owner_device_id).0;
    assert!(
        manager
            .activate(ConnectorWorkerActivateRequest {
                vault_id,
                operation_id: prepared.operation_id,
                status: wrong_vault,
            })
            .is_err()
    );

    let wrong_owner = approved_status(&prepared.pairing, vault_id, Uuid::new_v4()).0;
    assert!(
        manager
            .activate(ConnectorWorkerActivateRequest {
                vault_id,
                operation_id: prepared.operation_id,
                status: wrong_owner,
            })
            .is_err()
    );

    assert!(
        manager
            .activate(ConnectorWorkerActivateRequest {
                vault_id,
                operation_id: prepared.operation_id,
                status: approved_status(&prepared.pairing, vault_id, owner_device_id).0,
            })
            .is_ok()
    );
}

#[test]
fn repeated_prepare_for_one_owner_replaces_the_abandoned_claimant() {
    let root = tempfile::tempdir().unwrap();
    let mut manager = EnrollmentManager::new(config(&root));
    let vault_id = Uuid::new_v4();
    let owner_device_id = Uuid::new_v4();
    let abandoned = prepare_for(&mut manager, vault_id, owner_device_id);
    let abandoned_status = approved_status(&abandoned.pairing, vault_id, owner_device_id).0;
    let fresh = prepare_for(&mut manager, vault_id, owner_device_id);

    assert!(
        manager
            .activate(ConnectorWorkerActivateRequest {
                vault_id,
                operation_id: abandoned.operation_id,
                status: abandoned_status,
            })
            .is_err(),
        "an abandoned claimant must not be activated"
    );
    assert!(
        manager
            .activate(ConnectorWorkerActivateRequest {
                vault_id,
                operation_id: fresh.operation_id,
                status: approved_status(&fresh.pairing, vault_id, owner_device_id).0,
            })
            .is_ok()
    );
}

#[test]
fn prepare_for_another_owner_keeps_the_existing_claimant() {
    let root = tempfile::tempdir().unwrap();
    let mut manager = EnrollmentManager::new(config(&root));
    let vault_id = Uuid::new_v4();
    let owner_device_id = Uuid::new_v4();
    let first = prepare_for(&mut manager, vault_id, owner_device_id);
    let other_owner = Uuid::new_v4();
    prepare_for(&mut manager, vault_id, other_owner);

    assert!(
        manager
            .activate(ConnectorWorkerActivateRequest {
                vault_id,
                operation_id: first.operation_id,
                status: approved_status(&first.pairing, vault_id, owner_device_id).0,
            })
            .is_ok()
    );
}

#[test]
fn cancel_removes_only_the_exact_claimant() {
    let root = tempfile::tempdir().unwrap();
    let mut manager = EnrollmentManager::new(config(&root));
    let vault_id = Uuid::new_v4();
    let owner_device_id = Uuid::new_v4();
    let prepared = prepare_for(&mut manager, vault_id, owner_device_id);
    let status = || approved_status(&prepared.pairing, vault_id, owner_device_id).0;

    manager.cancel(ConnectorWorkerCancelRequest {
        vault_id: Uuid::new_v4(),
        owner_device_id,
        invitation_id: prepared.operation_id,
    });
    manager.cancel(ConnectorWorkerCancelRequest {
        vault_id,
        owner_device_id: Uuid::new_v4(),
        invitation_id: prepared.operation_id,
    });
    assert!(
        manager
            .activate(ConnectorWorkerActivateRequest {
                vault_id,
                operation_id: prepared.operation_id,
                status: status(),
            })
            .is_ok(),
        "a mismatched vault or owner must not remove the claimant"
    );

    manager.cancel(ConnectorWorkerCancelRequest {
        vault_id,
        owner_device_id,
        invitation_id: prepared.operation_id,
    });
    assert!(
        manager
            .activate(ConnectorWorkerActivateRequest {
                vault_id,
                operation_id: prepared.operation_id,
                status: status(),
            })
            .is_err()
    );
    manager.cancel(ConnectorWorkerCancelRequest {
        vault_id,
        owner_device_id,
        invitation_id: prepared.operation_id,
    });
}

#[test]
fn sweep_drops_claimants_only_after_the_ttl() {
    let root = tempfile::tempdir().unwrap();
    let mut manager = EnrollmentManager::new(config(&root));
    let vault_id = Uuid::new_v4();
    let owner_device_id = Uuid::new_v4();
    let prepared = prepare_for(&mut manager, vault_id, owner_device_id);
    let status = || approved_status(&prepared.pairing, vault_id, owner_device_id).0;

    manager.sweep_expired(Instant::now() + CLAIM_TTL - Duration::from_secs(1));
    assert!(
        manager
            .activate(ConnectorWorkerActivateRequest {
                vault_id,
                operation_id: prepared.operation_id,
                status: status(),
            })
            .is_ok(),
        "a claimant inside the TTL must survive a sweep"
    );

    manager.sweep_expired(Instant::now() + CLAIM_TTL + Duration::from_secs(1));
    assert!(
        manager
            .activate(ConnectorWorkerActivateRequest {
                vault_id,
                operation_id: prepared.operation_id,
                status: status(),
            })
            .is_err(),
        "a claimant past the TTL must be dropped"
    );
}

#[test]
fn expired_claimant_cannot_complete() {
    let root = tempfile::tempdir().unwrap();
    let mut manager = EnrollmentManager::new(config(&root));
    let request = approved_admission_without_completing(&mut manager);

    manager.sweep_expired(Instant::now() + CLAIM_TTL + Duration::from_secs(1));

    assert!(manager.complete(request).is_err());
}

/// Like `approved_admission`, but the claimant is left pending so a test can
/// age it out before completion.
fn approved_admission_without_completing(
    manager: &mut EnrollmentManager,
) -> ConnectorWorkerCompleteRequest {
    let vault_id = Uuid::new_v4();
    let owner_device_id = Uuid::new_v4();
    let prepared = prepare_for(manager, vault_id, owner_device_id);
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
