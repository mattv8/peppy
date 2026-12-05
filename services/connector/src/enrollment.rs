//! Enrollment state for the connector worker. Mirrors `services/mcp/src/enrollment.rs` minus
//! grants and webhooks: a claimant waits for owner approval, and an admitted install waits for
//! the registry's custody write.

use std::{
    collections::BTreeMap,
    fs,
    time::{Duration, Instant},
};

use peppy_client_core::{Client, ClientConfig, DatabaseKey, NativeKeyCache};
use peppy_domain::{DeviceId, VaultId};
use peppy_hosted_api::{
    computer_enrollment::ComputerPairingQr,
    connectors::{
        ConnectorWorkerActivateRequest, ConnectorWorkerActivateResponse,
        ConnectorWorkerCancelRequest, ConnectorWorkerCompleteRequest,
        ConnectorWorkerPrepareRequest, ConnectorWorkerPrepareResponse,
    },
};
use peppy_hosted_client::{
    HostedClientError,
    newenrollment::{ClientKind, EnrollmentClient, NativeEnrollmentIdentity},
};
use thiserror::Error;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{config::WorkerConfig, registry::vault_state_dir, runtime::RuntimeError};

#[derive(Debug, Error)]
pub enum EnrollmentError {
    #[error("enrollment request is invalid or no longer pending")]
    Invalid,
    #[error("enrollment cryptographic verification failed")]
    Enrollment(#[from] HostedClientError),
    #[error("worker local state could not be installed")]
    Runtime(#[from] RuntimeError),
}

/// Lifetime of an unactivated claimant; matches computer enrollment expiry.
pub const CLAIM_TTL: Duration = Duration::from_secs(300);

/// A verified enrollment whose local vault database exists and whose handoff is imported.
/// `VaultRuntime::from_install` seals the restart material and commits `identity`; a failed seal
/// leaves this value in place for a retry.
pub struct InstalledEnrollment {
    pub vault_id: VaultId,
    pub device_id: DeviceId,
    pub operation_id: Uuid,
    /// Fingerprint of the admission the host submitted.
    pub admission: [u8; 32],
    pub database_key: Zeroizing<[u8; 32]>,
    pub device_credential: String,
    pub key_cache: NativeKeyCache,
    pub identity: NativeEnrollmentIdentity,
}

/// Ephemeral enrollment state. It intentionally cannot survive a restart: the computer transfer
/// keys are non-exportable, so a restart needs a fresh owner approval rather than a serialized
/// pairing secret.
pub struct EnrollmentManager {
    config: WorkerConfig,
    pending: BTreeMap<Uuid, Pending>,
}

enum Pending {
    /// Waiting for owner approval and admission.
    Claimant(Box<PendingClaim>),
    /// Admitted and verified. Kept until the registry finishes the custody write, so a failed
    /// write can be retried with the same identity.
    Installing(Box<Installing>),
}

struct PendingClaim {
    vault_id: Uuid,
    owner_device_id: Uuid,
    created_at: Instant,
    client: EnrollmentClient,
}

/// The verified install. Its `admission` field is the only stored copy of the fingerprint.
struct Installing {
    installed: InstalledEnrollment,
}

impl PendingClaim {
    fn expired_at(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.created_at) > CLAIM_TTL
    }
}

impl EnrollmentManager {
    pub fn new(config: WorkerConfig) -> Self {
        Self {
            config,
            pending: BTreeMap::new(),
        }
    }

    /// Creates the single claimant for this vault and owner, replacing any earlier unactivated
    /// one so an abandoned preparation cannot linger.
    pub fn prepare(
        &mut self,
        request: ConnectorWorkerPrepareRequest,
    ) -> Result<ConnectorWorkerPrepareResponse, EnrollmentError> {
        let now = Instant::now();
        self.sweep_expired(now);
        let mut client = EnrollmentClient::new(
            self.config.public_api_url.clone(),
            ClientKind::Desktop,
            "Peppy Connector".into(),
        )?;
        let pairing: ComputerPairingQr = serde_json::from_str(&client.begin_computer_claimant()?)
            .map_err(|_| EnrollmentError::Invalid)?;
        let operation_id = pairing.invitation_id;
        self.pending.retain(|_, pending| {
            !matches!(pending, Pending::Claimant(claim)
                if claim.vault_id == request.vault_id && claim.owner_device_id == request.owner_device_id)
        });
        let claim = PendingClaim {
            vault_id: request.vault_id,
            owner_device_id: request.owner_device_id,
            created_at: now,
            client,
        };
        if self
            .pending
            .insert(operation_id, Pending::Claimant(Box::new(claim)))
            .is_some()
        {
            return Err(EnrollmentError::Invalid);
        }
        Ok(ConnectorWorkerPrepareResponse {
            operation_id,
            pairing,
        })
    }

    /// Removes the claimant only when both its vault and owner match. Unknown, mismatched and
    /// already-removed claimants are no-ops, and an admitted install is never removed here.
    pub fn cancel(&mut self, request: ConnectorWorkerCancelRequest) {
        self.sweep_expired(Instant::now());
        let matches = matches!(
            self.pending.get(&request.invitation_id),
            Some(Pending::Claimant(claim))
                if claim.vault_id == request.vault_id && claim.owner_device_id == request.owner_device_id
        );
        if matches {
            self.pending.remove(&request.invitation_id);
        }
    }

    /// Drops claimants older than `CLAIM_TTL`. Admitted installs are not timed out: their retry
    /// must stay possible until the registry finishes or discards them.
    pub fn sweep_expired(&mut self, now: Instant) {
        self.pending.retain(|_, pending| match pending {
            Pending::Claimant(claim) => !claim.expired_at(now),
            Pending::Installing(_) => true,
        });
    }

    /// The host acquires `status` with its current owner authorization; account credentials never
    /// cross this process boundary.
    pub fn activate(
        &mut self,
        request: ConnectorWorkerActivateRequest,
    ) -> Result<ConnectorWorkerActivateResponse, EnrollmentError> {
        self.sweep_expired(Instant::now());
        let Some(Pending::Claimant(claim)) = self.pending.get_mut(&request.operation_id) else {
            return Err(EnrollmentError::Invalid);
        };
        let transcript = request
            .status
            .transcript
            .as_ref()
            .ok_or(EnrollmentError::Invalid)?;
        if claim.vault_id != request.vault_id
            || transcript.vault_id != claim.vault_id
            || transcript.owner_device_id != claim.owner_device_id
        {
            return Err(EnrollmentError::Invalid);
        }
        let status =
            serde_json::to_string(&request.status).map_err(|_| EnrollmentError::Invalid)?;
        let confirm = claim.client.confirm_computer_enrollment(status)?;
        let confirm = serde_json::from_str(&confirm).map_err(|_| EnrollmentError::Invalid)?;
        Ok(ConnectorWorkerActivateResponse { confirm })
    }

    /// Verifies the admission and imports the handoff into a new SQLCipher client. The claimant is
    /// consumed on success and replaced by an install that waits for the registry. Repeating an
    /// unfinished admission is accepted without a second verification.
    pub fn complete(
        &mut self,
        request: ConnectorWorkerCompleteRequest,
    ) -> Result<(), EnrollmentError> {
        self.sweep_expired(Instant::now());
        let admission = peppy_worker_custody::admission_fingerprint(&request.admission)
            .map_err(|_| EnrollmentError::Invalid)?;
        let claim = match self.pending.get_mut(&request.operation_id) {
            Some(Pending::Installing(installing)) => {
                return if installing.installed.admission == admission
                    && installing.installed.vault_id.0 == request.vault_id
                {
                    Ok(())
                } else {
                    Err(EnrollmentError::Invalid)
                };
            }
            Some(Pending::Claimant(claim)) if claim.vault_id == request.vault_id => claim,
            _ => return Err(EnrollmentError::Invalid),
        };
        let admission_json =
            serde_json::to_string(&request.admission).map_err(|_| EnrollmentError::Invalid)?;
        let identity = claim.client.finish_computer_admission(admission_json)?;
        // The admission flow is one-shot, so the claimant has no further use after it.
        self.pending.remove(&request.operation_id);
        if identity.metadata().vault_id != request.vault_id {
            return Err(EnrollmentError::Invalid);
        }
        let installed = install(&self.config, identity, request.operation_id, admission)?;
        self.pending.insert(
            request.operation_id,
            Pending::Installing(Box::new(Installing { installed })),
        );
        Ok(())
    }

    /// The verified install awaiting the registry's custody write, if it is not finished.
    pub fn installed(&mut self, operation_id: Uuid) -> Option<&mut InstalledEnrollment> {
        match self.pending.get_mut(&operation_id) {
            Some(Pending::Installing(installing)) => Some(&mut installing.installed),
            _ => None,
        }
    }

    /// Drops an install the registry has durably bound.
    pub fn finish(&mut self, operation_id: Uuid) {
        if matches!(
            self.pending.get(&operation_id),
            Some(Pending::Installing(_))
        ) {
            self.pending.remove(&operation_id);
        }
    }

    /// Removes every admitted install whose pair `keep` rejects, and returns those pairs so the
    /// registry can clean and fence their local state.
    pub fn discard_installed(&mut self, keep: impl Fn(Uuid, Uuid) -> bool) -> Vec<(Uuid, Uuid)> {
        let discarded: Vec<(Uuid, Uuid, Uuid)> = self
            .pending
            .iter()
            .filter_map(|(operation_id, pending)| match pending {
                Pending::Installing(installing) => {
                    let vault = installing.installed.vault_id.0;
                    let device = installing.installed.device_id.0;
                    (!keep(vault, device)).then_some((*operation_id, vault, device))
                }
                Pending::Claimant(_) => None,
            })
            .collect();
        for (operation_id, _, _) in &discarded {
            self.pending.remove(operation_id);
        }
        discarded
            .into_iter()
            .map(|(_, vault, device)| (vault, device))
            .collect()
    }
}

fn install(
    config: &WorkerConfig,
    identity: NativeEnrollmentIdentity,
    operation_id: Uuid,
    admission: [u8; 32],
) -> Result<InstalledEnrollment, EnrollmentError> {
    let metadata = identity.metadata();
    let vault_id = VaultId(metadata.vault_id);
    let device_id = DeviceId(metadata.device_id);
    let key_epoch = metadata.profile.key_epoch;
    let state_dir = vault_state_dir(&config.state_dir, metadata.vault_id);
    fs::create_dir_all(&state_dir).map_err(RuntimeError::Io)?;
    let mut database_key = [0_u8; 32];
    libsodium_rs::random::fill_bytes(&mut database_key);
    let database_key = Zeroizing::new(database_key);
    let client = Client::open(
        ClientConfig {
            database_path: state_dir.join("vault.sqlite"),
            vault_id,
            device_id,
        },
        DatabaseKey::new(database_key.as_ref()).map_err(|_| EnrollmentError::Invalid)?,
    )
    .map_err(|_| EnrollmentError::Invalid)?;
    identity.prepare_verified_handoff_activation(&client)?;
    let key_cache = client
        .export_native_key_cache(key_epoch)
        .map_err(|_| EnrollmentError::Invalid)?;
    let device_credential = identity.device_credential_for_native_secure_store();
    Ok(InstalledEnrollment {
        vault_id,
        device_id,
        operation_id,
        admission,
        database_key,
        device_credential,
        key_cache,
        identity,
    })
}
