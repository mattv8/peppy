use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex as StdMutex},
    time::{Duration, Instant, SystemTime},
};

use peppy_client_core::{Client, ClientConfig, DatabaseKey, NativeKeyCache};
use peppy_domain::{AttachmentId, DeviceId, VaultId};
use peppy_gateway_simulator::worker_retention::{RetentionError, WorkerCapabilityState};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use thiserror::Error;
use tokio::sync::{Mutex, Notify};
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

use crate::{
    custody::{Custody, CustodyError},
    registry::{OrderedSet, RevokedGrant},
};

const RECORD_NAME: &str = "runtime";
const MAX_CONTROL_RESPONSE_BYTES: usize = 8 * 1024 * 1024 + 64 * 1024;
const DOWNLOAD_BACKOFF_INITIAL: Duration = Duration::from_secs(30);
const DOWNLOAD_BACKOFF_MAX: Duration = Duration::from_secs(15 * 60);
const MAX_DOWNLOAD_BACKOFF_ENTRIES: usize = 256;

#[derive(Default)]
struct CapabilityTracker {
    state: WorkerCapabilityState,
    generation: u64,
}

#[derive(Clone, Copy, Debug)]
struct DownloadRetry {
    attempts: u32,
    next_attempt: Instant,
}

fn download_retry_delay(attempts: u32) -> Duration {
    let shift = attempts.saturating_sub(1).min(16);
    DOWNLOAD_BACKOFF_INITIAL
        .saturating_mul(1_u32 << shift)
        .min(DOWNLOAD_BACKOFF_MAX)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeState {
    Offline,
    Online,
    NeedsApproval,
    Revoked,
}

#[derive(Debug, Error)]
pub enum RuntimeError {
    #[error("runtime needs owner approval")]
    NeedsApproval,
    #[error("runtime identity does not match the requested vault")]
    IdentityMismatch,
    #[error("runtime state is unavailable")]
    Custody(#[from] CustodyError),
    #[error("client core rejected local state")]
    Core,
    #[error("device sync failed")]
    Sync,
    #[error("outbox upload was rejected by the server")]
    OutboxRejected,
    #[error("device is no longer authorized")]
    NotLive,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredRuntime {
    vault_id: Uuid,
    device_id: Uuid,
    database_key: Vec<u8>,
    device_credential: String,
    key_cache: Vec<u8>,
    completion: Option<CompletionBinding>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct CompletionBinding {
    pub operation_id: Uuid,
    pub admission: [u8; 32],
}

/// Approved restart material for one vault/device binding, handed to
/// `Runtime::persist_approved` as a single unit.
pub(crate) struct ApprovedBinding {
    pub vault_id: VaultId,
    pub device_id: DeviceId,
    pub database_key: [u8; 32],
    pub device_credential: String,
    pub key_cache: NativeKeyCache,
    pub completion: CompletionBinding,
}

impl Drop for StoredRuntime {
    fn drop(&mut self) {
        self.database_key.zeroize();
        self.device_credential.zeroize();
        self.key_cache.zeroize();
    }
}

/// One actual `Client` and credential for one enabled vault. Calls serialize
/// sync/publish locally; server lifecycle fencing still decides whether it may run.
pub struct Runtime {
    state_dir: PathBuf,
    transport: peppy_gateway_simulator::HttpTransport,
    client: Client,
    vault_id: VaultId,
    device_id: DeviceId,
    credential: Zeroizing<String>,
    state: Arc<Mutex<RuntimeState>>,
    last_synced_at: Arc<Mutex<Option<SystemTime>>>,
    work: Mutex<()>,
    sync_notify: Arc<Notify>,
    capabilities: StdMutex<CapabilityTracker>,
    download_backoff: StdMutex<HashMap<AttachmentId, DownloadRetry>>,
    /// Registry-owned tombstones. Shared, so a revoke-grant applies to every
    /// runtime without taking the registry mutation lock on the write path.
    grant_fence: Arc<Mutex<OrderedSet<RevokedGrant>>>,
    #[cfg(test)]
    panic_next_sync: std::sync::atomic::AtomicBool,
}

impl Runtime {
    pub(crate) fn attach_grant_fence(&mut self, grants: Arc<Mutex<OrderedSet<RevokedGrant>>>) {
        self.grant_fence = grants;
    }

    /// True once the host revoked this grant on this vault and device. Checked
    /// under the work guard, immediately before each durable write.
    pub(crate) async fn grant_revoked(&self, grant_id: Uuid) -> bool {
        let grant = RevokedGrant {
            vault_id: self.vault_id.0,
            device_id: self.device_id.0,
            grant_id,
        };
        self.grant_fence.lock().await.contains(&grant)
    }

    #[cfg(test)]
    pub(crate) fn test_runtime_for_registry(path: PathBuf, origin: String) -> Self {
        let vault_id = VaultId(Uuid::new_v4());
        let device_id = DeviceId(Uuid::new_v4());
        let client = Client::open(
            ClientConfig {
                database_path: path.join("vault.sqlite"),
                vault_id,
                device_id,
            },
            DatabaseKey::new(&[7; 32]).unwrap(),
        )
        .unwrap();
        let profile = peppy_crypto::KeyProfile::new(vault_id.0, 1).unwrap();
        let phrase = "correct horse battery staple";
        let root = peppy_crypto::derive_root_key(phrase, &profile).unwrap();
        let header = peppy_crypto::create_vault_check_header(&root, profile.clone()).unwrap();
        client.unlock(&profile, &header, phrase).unwrap();
        Self {
            state_dir: path,
            transport: peppy_gateway_simulator::private_http_transport(&origin).unwrap(),
            client,
            vault_id,
            device_id,
            credential: Zeroizing::new("test-device-token".into()),
            state: Arc::new(Mutex::new(RuntimeState::Offline)),
            last_synced_at: Arc::new(Mutex::new(None)),
            work: Mutex::new(()),
            sync_notify: Arc::new(Notify::new()),
            capabilities: StdMutex::new(CapabilityTracker::default()),
            download_backoff: StdMutex::new(HashMap::new()),
            grant_fence: Arc::default(),
            #[cfg(test)]
            panic_next_sync: std::sync::atomic::AtomicBool::new(false),
        }
    }
    /// Deletes only artifacts owned by this vault state directory. It is usable
    /// for a tombstone whose sealed record can no longer be opened.
    pub fn cleanup_state_dir(state_dir: &std::path::Path) -> Result<(), RuntimeError> {
        remove_if_present(&state_dir.join("vault.sqlite"))
            .map_err(|_| RuntimeError::Custody(CustodyError::Invalid))?;
        remove_if_present(&state_dir.join("vault.sqlite-shm"))
            .map_err(|_| RuntimeError::Custody(CustodyError::Invalid))?;
        remove_if_present(&state_dir.join("vault.sqlite-wal"))
            .map_err(|_| RuntimeError::Custody(CustodyError::Invalid))?;
        remove_dir_if_present(&state_dir.join("vault.sqlite.media"))
            .map_err(|_| RuntimeError::Custody(CustodyError::Invalid))?;
        remove_dir_if_present(&state_dir.join("SIMULATED-downloads"))
            .map_err(|_| RuntimeError::Custody(CustodyError::Invalid))?;
        remove_owned_scratch(state_dir)
            .map_err(|_| RuntimeError::Custody(CustodyError::Invalid))?;
        remove_dir_if_present(&state_dir.join("custody"))
            .map_err(|_| RuntimeError::Custody(CustodyError::Invalid))?;
        sync_directory(state_dir).map_err(|_| RuntimeError::Custody(CustodyError::Invalid))?;
        Ok(())
    }
    /// Opens only a complete already-approved binding. Any absent, altered, or
    /// incompatible component leaves the vault in `NeedsApproval`; it never
    /// allocates a replacement device, database key, or cache.
    pub fn open_existing(
        state_dir: PathBuf,
        key_file: PathBuf,
        api_url: String,
        expected_vault: VaultId,
        expected_device: DeviceId,
    ) -> Result<Self, RuntimeError> {
        Self::open_existing_with_completion(
            state_dir,
            key_file,
            api_url,
            expected_vault,
            expected_device,
            None,
        )
    }

    pub(crate) fn open_completed_existing(
        state_dir: PathBuf,
        key_file: PathBuf,
        api_url: String,
        expected_vault: VaultId,
        expected_device: DeviceId,
        completion: CompletionBinding,
    ) -> Result<Self, RuntimeError> {
        Self::open_existing_with_completion(
            state_dir,
            key_file,
            api_url,
            expected_vault,
            expected_device,
            Some(completion),
        )
    }

    fn open_existing_with_completion(
        state_dir: PathBuf,
        key_file: PathBuf,
        api_url: String,
        expected_vault: VaultId,
        expected_device: DeviceId,
        completion: Option<CompletionBinding>,
    ) -> Result<Self, RuntimeError> {
        let custody = Custody::open_existing(state_dir.join("custody"), key_file)?;
        let aad = runtime_aad(expected_vault, expected_device);
        let Some(bytes) = custody.load(RECORD_NAME, &aad)? else {
            return Err(RuntimeError::NeedsApproval);
        };
        let mut stored: StoredRuntime =
            serde_json::from_slice(&bytes).map_err(|_| RuntimeError::NeedsApproval)?;
        if stored.vault_id != expected_vault.0
            || stored.device_id != expected_device.0
            || stored.database_key.len() != 32
            || stored.device_credential.is_empty()
            || stored.key_cache.is_empty()
            || completion
                .as_ref()
                .is_some_and(|expected| stored.completion.as_ref() != Some(expected))
        {
            return Err(RuntimeError::NeedsApproval);
        }
        let client = Client::open(
            ClientConfig {
                database_path: state_dir.join("vault.sqlite"),
                vault_id: expected_vault,
                device_id: expected_device,
            },
            DatabaseKey::new(&stored.database_key).map_err(|_| RuntimeError::NeedsApproval)?,
        )
        .map_err(|_| RuntimeError::NeedsApproval)?;
        client
            .import_native_key_cache(&NativeKeyCache::from_native_storage(std::mem::take(
                &mut stored.key_cache,
            )))
            .map_err(|_| RuntimeError::NeedsApproval)?;
        Ok(Self {
            state_dir,
            transport: peppy_gateway_simulator::private_http_transport(&api_url)
                .map_err(|_| RuntimeError::Sync)?,
            client,
            vault_id: expected_vault,
            device_id: expected_device,
            credential: Zeroizing::new(std::mem::take(&mut stored.device_credential)),
            state: Arc::new(Mutex::new(RuntimeState::Offline)),
            last_synced_at: Arc::new(Mutex::new(None)),
            work: Mutex::new(()),
            sync_notify: Arc::new(Notify::new()),
            capabilities: StdMutex::new(CapabilityTracker::default()),
            download_backoff: StdMutex::new(HashMap::new()),
            grant_fence: Arc::default(),
            #[cfg(test)]
            panic_next_sync: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// Durably writes all restart material as one encrypted custody record only
    /// after client-core has installed the verified handoff and exported its
    /// bound purpose-key cache.
    pub(crate) fn persist_approved(
        state_dir: PathBuf,
        key_file: PathBuf,
        approved: ApprovedBinding,
    ) -> Result<(), RuntimeError> {
        let ApprovedBinding {
            vault_id,
            device_id,
            database_key,
            device_credential,
            key_cache,
            completion,
        } = approved;
        if device_credential.is_empty() {
            return Err(RuntimeError::NeedsApproval);
        }
        let custody = Custody::open_existing(state_dir.join("custody"), key_file)?;
        let record = StoredRuntime {
            vault_id: vault_id.0,
            device_id: device_id.0,
            database_key: database_key.to_vec(),
            device_credential,
            key_cache: key_cache.native_storage_bytes().to_vec(),
            completion: Some(completion),
        };
        let bytes = Zeroizing::new(serde_json::to_vec(&record).map_err(|_| RuntimeError::Core)?);
        custody.store(RECORD_NAME, &runtime_aad(vault_id, device_id), &bytes)?;
        Ok(())
    }

    pub fn client(&self) -> &Client {
        &self.client
    }
    pub(crate) fn state_dir(&self) -> &std::path::Path {
        &self.state_dir
    }
    pub(crate) async fn work_guard(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.work.lock().await
    }
    pub fn request_sync(&self) {
        self.sync_notify.notify_one();
    }
    pub(crate) async fn sync_requested(&self) {
        self.sync_notify.notified().await;
    }

    /// Uses the device bearer against the ordinary roster endpoint. This is a
    /// live fence, not an administrator or worker-control credential bypass.
    pub async fn ensure_live(&self) -> Result<(), RuntimeError> {
        if self.state().await == RuntimeState::Revoked {
            return Err(RuntimeError::NotLive);
        }
        let (device_result, profile_result) =
            tokio::join!(self.check_device_live(), self.check_current_key_profile());
        self.apply_device_live_result(device_result).await?;
        self.apply_key_profile_result(profile_result).await
    }

    async fn ensure_device_live(&self) -> Result<(), RuntimeError> {
        let result = self.check_device_live().await;
        self.apply_device_live_result(result).await
    }

    async fn check_device_live(&self) -> Result<(), DeviceCheckError> {
        let response = self
            .transport
            .client()
            .get(format!("{}/v1/devices", self.transport.origin()))
            .bearer_auth(self.credential.as_str())
            .send()
            .await
            .map_err(|_| DeviceCheckError::Sync)?;
        if !response.status().is_success() {
            return Err(DeviceCheckError::Offline);
        }
        let roster: RosterResponse = read_bounded_json(response)
            .await
            .map_err(|_| DeviceCheckError::Sync)?;
        let device_is_live = roster
            .devices
            .iter()
            .find(|device| device.device_id == self.device_id.0)
            .is_some_and(|device| !device.revoked);
        if device_is_live {
            Ok(())
        } else {
            Err(DeviceCheckError::Revoked)
        }
    }

    async fn apply_device_live_result(
        &self,
        result: Result<(), DeviceCheckError>,
    ) -> Result<(), RuntimeError> {
        match result {
            Ok(()) => Ok(()),
            Err(DeviceCheckError::Revoked) => {
                *self.state.lock().await = RuntimeState::Revoked;
                Err(RuntimeError::NotLive)
            }
            Err(DeviceCheckError::Offline) => {
                self.mark_offline().await;
                Err(RuntimeError::Sync)
            }
            Err(DeviceCheckError::Sync) => Err(RuntimeError::Sync),
        }
    }

    async fn check_current_key_profile(&self) -> Result<(), ProfileCheckError> {
        let response = self
            .transport
            .client()
            .get(format!("{}/v1/vault", self.transport.origin()))
            .bearer_auth(self.credential.as_str())
            .send()
            .await
            .map_err(|_| ProfileCheckError::Sync)?;
        if !response.status().is_success() {
            return Err(ProfileCheckError::Offline);
        }
        let header: VaultResponse = read_bounded_json(response)
            .await
            .map_err(|_| ProfileCheckError::Sync)?;
        let client = self.client.clone();
        let (key_epoch, fingerprint) = tokio::task::spawn_blocking(move || {
            let profile = client
                .active_key_profile()
                .map_err(|_| ProfileCheckError::MissingLocalProfile)?;
            let fingerprint = profile
                .fingerprint()
                .map_err(|_| ProfileCheckError::MissingLocalProfile)?;
            Ok((profile.key_epoch as u64, fingerprint))
        })
        .await
        .map_err(|_| ProfileCheckError::MissingLocalProfile)??;
        let matches = header.vault_id == self.vault_id.0
            && header.device_id == self.device_id.0
            && header.key_epoch == key_epoch
            && header.profile_fingerprint == fingerprint;
        if matches {
            Ok(())
        } else {
            Err(ProfileCheckError::Mismatch)
        }
    }

    async fn apply_key_profile_result(
        &self,
        result: Result<(), ProfileCheckError>,
    ) -> Result<(), RuntimeError> {
        match result {
            Ok(()) => Ok(()),
            Err(ProfileCheckError::Mismatch) => {
                let mut state = self.state.lock().await;
                if *state != RuntimeState::Revoked {
                    *state = RuntimeState::NeedsApproval;
                }
                Err(RuntimeError::NeedsApproval)
            }
            Err(ProfileCheckError::MissingLocalProfile) => Err(RuntimeError::NeedsApproval),
            Err(ProfileCheckError::Offline) => {
                self.mark_offline().await;
                Err(RuntimeError::Sync)
            }
            Err(ProfileCheckError::Sync) => Err(RuntimeError::Sync),
        }
    }

    /// Gets only server-declared gateway routes for this authenticated device.
    /// The active roster identity is validated before capability data is used.
    pub async fn gateway_views(&self) -> Result<Vec<peppy_desktop_api::GatewayView>, RuntimeError> {
        let http = self.transport.client();
        let devices: peppy_desktop_api::gateways::DevicesResponse = read_bounded_json(
            http.get(format!("{}/v1/devices", self.transport.origin()))
                .bearer_auth(self.credential.as_str())
                .send()
                .await
                .map_err(|_| RuntimeError::Sync)?,
        )
        .await?;
        if peppy_desktop_api::gateways::extract_device_role(&devices, &self.device_id.0.to_string())
            .is_none()
        {
            *self.state.lock().await = RuntimeState::Revoked;
            return Err(RuntimeError::NotLive);
        }
        let capabilities: peppy_desktop_api::gateways::CapabilitiesResponse = read_bounded_json(
            http.get(format!("{}/v1/capabilities", self.transport.origin()))
                .bearer_auth(self.credential.as_str())
                .send()
                .await
                .map_err(|_| RuntimeError::Sync)?,
        )
        .await?;
        Ok(peppy_desktop_api::gateways::gateway_views(
            &devices,
            &capabilities,
        ))
    }
    pub fn vault_id(&self) -> VaultId {
        self.vault_id
    }
    pub fn device_id(&self) -> DeviceId {
        self.device_id
    }
    pub async fn state(&self) -> RuntimeState {
        *self.state.lock().await
    }
    pub async fn last_synced_at(&self) -> Option<SystemTime> {
        *self.last_synced_at.lock().await
    }

    pub(crate) async fn mark_offline(&self) {
        let mut state = self.state.lock().await;
        if !matches!(*state, RuntimeState::NeedsApproval | RuntimeState::Revoked) {
            *state = RuntimeState::Offline;
        }
        drop(state);
        self.reset_capabilities();
    }

    fn reset_capabilities(&self) {
        let mut capabilities = self
            .capabilities
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        capabilities.state = WorkerCapabilityState::default();
        capabilities.generation = capabilities.generation.wrapping_add(1);
    }

    async fn negotiate_capabilities(&self) -> Result<bool, RetentionError> {
        let (mut state, generation) = {
            let capabilities = self
                .capabilities
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            (capabilities.state, capabilities.generation)
        };
        let result = peppy_gateway_simulator::worker_retention::negotiate_if_needed(
            &self.transport,
            &self.client,
            self.credential.as_str(),
            &mut state,
        )
        .await;
        if result.is_ok() {
            let mut capabilities = self
                .capabilities
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if capabilities.generation == generation {
                capabilities.state = state;
            }
        }
        result
    }

    fn should_attempt_download(&self, attachment_id: AttachmentId) -> bool {
        let now = Instant::now();
        let map = self
            .download_backoff
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        map.get(&attachment_id)
            .is_none_or(|retry| retry.next_attempt <= now)
    }

    fn record_download_outcome(&self, attachment_id: AttachmentId, succeeded: bool) {
        let mut map = self
            .download_backoff
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if succeeded {
            map.remove(&attachment_id);
            return;
        }
        let now = Instant::now();
        if !map.contains_key(&attachment_id) && map.len() >= MAX_DOWNLOAD_BACKOFF_ENTRIES {
            map.retain(|_, entry| entry.next_attempt > now);
            if map.len() >= MAX_DOWNLOAD_BACKOFF_ENTRIES
                && let Some(oldest) = map
                    .iter()
                    .min_by_key(|(_, entry)| entry.next_attempt)
                    .map(|(id, _)| *id)
            {
                map.remove(&oldest);
            }
        }
        let entry = map.entry(attachment_id).or_insert(DownloadRetry {
            attempts: 0,
            next_attempt: now,
        });
        entry.attempts = entry.attempts.saturating_add(1);
        entry.next_attempt = now + download_retry_delay(entry.attempts);
    }

    pub(crate) fn clear_download_backoff(&self, attachment_id: AttachmentId) -> bool {
        self.download_backoff
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(&attachment_id)
            .is_some()
    }

    /// Runs replay, retained-history snapshot recovery, and byte-identical
    /// outbox publishing through the existing gateway host loop.
    pub async fn sync_once(&self) -> Result<usize, RuntimeError> {
        Ok(self.sync_once_report().await?.applied)
    }

    pub(crate) async fn sync_once_report(
        &self,
    ) -> Result<peppy_gateway_simulator::SyncReport, RuntimeError> {
        #[cfg(test)]
        if self
            .panic_next_sync
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            panic!("test sync panic");
        }
        let _work = self.work.lock().await;
        match self.state().await {
            RuntimeState::Revoked => return Err(RuntimeError::NotLive),
            RuntimeState::NeedsApproval => match self.ensure_device_live().await {
                Ok(()) | Err(RuntimeError::Sync) => return Err(RuntimeError::NeedsApproval),
                Err(error) => return Err(error),
            },
            RuntimeState::Offline | RuntimeState::Online => {}
        }
        if let Err(error) = peppy_apm::child(
            peppy_apm::Operation::ProviderCall,
            self.ensure_live(),
            peppy_apm::Outcome::from_result,
        )
        .await
        {
            self.mark_offline().await;
            return Err(error);
        }
        let retention_protocol = match peppy_apm::child(
            peppy_apm::Operation::ProviderCall,
            self.negotiate_capabilities(),
            peppy_apm::Outcome::from_result,
        )
        .await
        {
            Ok(enabled) => enabled,
            Err(error) => {
                self.mark_offline().await;
                return Err(match error {
                    RetentionError::Transport => RuntimeError::Sync,
                    RetentionError::Core => RuntimeError::Core,
                });
            }
        };
        let report = match peppy_apm::child(
            peppy_apm::Operation::Sync,
            peppy_gateway_simulator::sync_http_with_transport_report(
                &self.client,
                &self.transport,
                &self.credential,
            ),
            peppy_apm::Outcome::from_result,
        )
        .await
        {
            Ok(report) => report,
            Err(_) => {
                self.mark_offline().await;
                return Err(RuntimeError::Sync);
            }
        };
        if let Err(error) = peppy_apm::child(
            peppy_apm::Operation::ProviderCall,
            peppy_gateway_simulator::download_media_with_transport_filtered(
                &self.client,
                &self.transport,
                &self.credential,
                &self.state_dir,
                |attachment_id| self.should_attempt_download(attachment_id),
                |attachment_id, succeeded| self.record_download_outcome(attachment_id, succeeded),
            ),
            peppy_apm::Outcome::from_result,
        )
        .await
            && !matches!(
                error,
                peppy_gateway_simulator::SimulatorError::RecoverableAttachmentDownload
            )
        {
            self.mark_offline().await;
            return Err(RuntimeError::Sync);
        }
        if let Err(error) = peppy_apm::child(
            peppy_apm::Operation::ProviderCall,
            peppy_gateway_simulator::upload_media_with_transport_retention(
                &self.client,
                &self.transport,
                &self.credential,
                retention_protocol,
            ),
            |result| match result {
                Ok(()) => peppy_apm::Outcome::Ok,
                Err(peppy_gateway_simulator::SimulatorError::Rejected(_)) => {
                    peppy_apm::Outcome::Rejected
                }
                Err(_) => peppy_apm::Outcome::Error,
            },
        )
        .await
            && !matches!(error, peppy_gateway_simulator::SimulatorError::Rejected(_))
        {
            self.mark_offline().await;
            return Err(RuntimeError::Sync);
        }
        let publication = match peppy_apm::child(
            peppy_apm::Operation::ProviderCall,
            peppy_gateway_simulator::upload_pending_worker_batch_with_transport_retention(
                &self.client,
                &self.transport,
                &self.credential,
                retention_protocol,
            ),
            |result| match result {
                Ok(_) => peppy_apm::Outcome::Ok,
                Err(peppy_gateway_simulator::SimulatorError::Rejected(_)) => {
                    peppy_apm::Outcome::Rejected
                }
                Err(_) => peppy_apm::Outcome::Error,
            },
        )
        .await
        {
            Ok(publication) => publication,
            Err(error) => match error {
                peppy_gateway_simulator::SimulatorError::Rejected(
                    peppy_gateway_simulator::RejectedEndpoint::Outbox,
                ) => {
                    self.mark_offline().await;
                    return Err(RuntimeError::OutboxRejected);
                }
                _ => {
                    self.mark_offline().await;
                    return Err(RuntimeError::Sync);
                }
            },
        };
        if publication.continuation {
            self.request_sync();
        }
        *self.state.lock().await = RuntimeState::Online;
        *self.last_synced_at.lock().await = Some(SystemTime::now());
        Ok(report)
    }

    #[cfg(test)]
    pub(crate) fn panic_next_sync(&self) {
        self.panic_next_sync
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(crate) fn sync_panic_pending(&self) -> bool {
        self.panic_next_sync
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Server fencing precedes this call. The durable record is removed only
    /// after that fence; failure to remove is surfaced instead of reopening.
    pub async fn revoke(&self) -> Result<(), RuntimeError> {
        let _work = self.work.lock().await;
        *self.state.lock().await = RuntimeState::Revoked;
        Self::cleanup_state_dir(&self.state_dir)
    }
}

fn remove_if_present(path: &std::path::Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn remove_dir_if_present(path: &std::path::Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn sync_directory(path: &std::path::Path) -> std::io::Result<()> {
    match std::fs::File::open(path) {
        Ok(directory) => directory.sync_all(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn remove_owned_scratch(state_dir: &std::path::Path) -> std::io::Result<()> {
    let entries = match std::fs::read_dir(state_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with("mcp-image-")
        {
            if entry.file_type()?.is_dir() {
                std::fs::remove_dir_all(entry.path())?;
            } else {
                std::fs::remove_file(entry.path())?;
            }
        }
    }
    Ok(())
}

pub(crate) fn sweep_owned_scratch(state_dir: &std::path::Path) -> std::io::Result<()> {
    let vaults = state_dir.join("vaults");
    let entries = match std::fs::read_dir(vaults) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            remove_owned_scratch(&entry.path())?;
        }
    }
    Ok(())
}

enum DeviceCheckError {
    Revoked,
    Offline,
    Sync,
}

enum ProfileCheckError {
    Mismatch,
    MissingLocalProfile,
    Offline,
    Sync,
}

#[derive(Deserialize)]
struct RosterResponse {
    devices: Vec<RosterDevice>,
}
#[derive(Deserialize)]
struct RosterDevice {
    device_id: Uuid,
    revoked: bool,
}
#[derive(Deserialize)]
struct VaultResponse {
    vault_id: Uuid,
    device_id: Uuid,
    key_epoch: u64,
    profile_fingerprint: String,
}

async fn read_bounded_json<T: DeserializeOwned>(
    response: reqwest::Response,
) -> Result<T, RuntimeError> {
    if !response.status().is_success() {
        return Err(RuntimeError::Sync);
    }
    let mut bytes = Vec::new();
    let mut response = response;
    while let Some(chunk) = response.chunk().await.map_err(|_| RuntimeError::Sync)? {
        let next = bytes
            .len()
            .checked_add(chunk.len())
            .ok_or(RuntimeError::Sync)?;
        if next > MAX_CONTROL_RESPONSE_BYTES {
            return Err(RuntimeError::Sync);
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| RuntimeError::Sync)
}

fn runtime_aad(vault_id: VaultId, device_id: DeviceId) -> Vec<u8> {
    format!("peppy-mcp-runtime-v1:{}:{}", vault_id.0, device_id.0).into_bytes()
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashSet,
        fs,
        path::PathBuf,
        sync::{
            Arc as StdArc, Mutex as StdMutex,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use super::*;
    use axum::{
        Json, Router,
        body::Bytes,
        extract::{Path, State},
        http::StatusCode,
        response::{IntoResponse, Response},
        routing::{get, post, put},
    };
    use peppy_client_core::{IncomingMms, VaultCheckHeader};

    use crate::{config::WorkerConfig, registry::RuntimeRegistry};

    #[derive(Clone, Copy)]
    enum EventResponse {
        Accept,
        PolicyRejected,
        BodilessRejected,
    }

    struct SyncFixture {
        devices_status: StatusCode,
        devices_code: Option<&'static str>,
        device_revoked: bool,
        device_id: String,
        vault: serde_json::Value,
        events: Vec<serde_json::Value>,
        ciphertext: Vec<u8>,
        /// Set by a PUT; finalize before it answers `attachment_unavailable`, as the server does.
        /// Object ids whose bytes were stored; each reservation has its own upload state.
        uploaded: std::collections::HashSet<String>,
        event_response: EventResponse,
        reject_media: bool,
        download_status: StatusCode,
        retention_status: StatusCode,
        retention_readiness: Vec<bool>,
        compaction_calls: usize,
        download_calls: usize,
        transfers: usize,
        sync_passes: usize,
        publication_gate: Option<StdArc<WorkerPublicationGate>>,
    }

    type SharedFixture = StdArc<StdMutex<SyncFixture>>;

    struct WorkerPublicationGate {
        pause_after: usize,
        posts: AtomicUsize,
        entered: Notify,
        release: Notify,
    }

    impl WorkerPublicationGate {
        fn after(posts: usize) -> StdArc<Self> {
            StdArc::new(Self {
                pause_after: posts,
                posts: AtomicUsize::new(0),
                entered: Notify::new(),
                release: Notify::new(),
            })
        }
    }

    fn policy_rejection() -> Response {
        (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({"code":"operation_not_permitted"})),
        )
            .into_response()
    }

    async fn fixture_devices(State(fixture): State<SharedFixture>) -> Response {
        let mut fixture = fixture.lock().unwrap();
        fixture.sync_passes += 1;
        if !fixture.devices_status.is_success() {
            if let Some(code) = fixture.devices_code {
                return (
                    fixture.devices_status,
                    Json(serde_json::json!({"code": code})),
                )
                    .into_response();
            }
            return fixture.devices_status.into_response();
        }
        Json(serde_json::json!({"devices":[{"device_id":fixture.device_id,"revoked":fixture.device_revoked}]}))
            .into_response()
    }

    async fn fixture_vault(State(fixture): State<SharedFixture>) -> Json<serde_json::Value> {
        Json(fixture.lock().unwrap().vault.clone())
    }

    async fn fixture_events_get(State(fixture): State<SharedFixture>) -> Json<serde_json::Value> {
        let mut fixture = fixture.lock().unwrap();
        fixture.transfers += 1;
        Json(
            serde_json::json!({"events":fixture.events.iter().enumerate().map(|(index, envelope)| serde_json::json!({"cursor":(index + 1).to_string(),"envelope":envelope})).collect::<Vec<_>>() }),
        )
    }

    async fn fixture_events_post(
        State(fixture): State<SharedFixture>,
        Json(envelope): Json<serde_json::Value>,
    ) -> Response {
        let (response, gate) = {
            let mut fixture = fixture.lock().unwrap();
            fixture.transfers += 1;
            let gate = fixture.publication_gate.clone();
            let response = match fixture.event_response {
                EventResponse::Accept => {
                    fixture.events.push(envelope);
                    Json(serde_json::json!({"cursor":fixture.events.len().to_string(),"duplicate":false})).into_response()
                }
                EventResponse::PolicyRejected => policy_rejection(),
                EventResponse::BodilessRejected => StatusCode::FORBIDDEN.into_response(),
            };
            (response, gate)
        };
        if let Some(gate) = gate
            && gate.posts.fetch_add(1, Ordering::SeqCst) + 1 == gate.pause_after
        {
            gate.entered.notify_one();
            gate.release.notified().await;
        }
        response
    }

    async fn fixture_reserve(State(fixture): State<SharedFixture>) -> Response {
        let mut fixture = fixture.lock().unwrap();
        fixture.transfers += 1;
        if fixture.reject_media {
            return policy_rejection();
        }
        Json(serde_json::json!({"attachment_id":"6f1d2c3b-4a59-4e7f-8a1b-2c3d4e5f6a7b"}))
            .into_response()
    }

    async fn fixture_upload(
        State(fixture): State<SharedFixture>,
        Path(id): Path<String>,
        body: Bytes,
    ) -> StatusCode {
        let mut fixture = fixture.lock().unwrap();
        fixture.transfers += 1;
        fixture.ciphertext = body.to_vec();
        fixture.uploaded.insert(id);
        StatusCode::NO_CONTENT
    }

    async fn fixture_finalize(
        State(fixture): State<SharedFixture>,
        Path(id): Path<String>,
    ) -> Response {
        let mut fixture = fixture.lock().unwrap();
        fixture.transfers += 1;
        if !fixture.uploaded.contains(&id) {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({"code":"attachment_unavailable"})),
            )
                .into_response();
        }
        StatusCode::OK.into_response()
    }

    async fn fixture_compaction(State(fixture): State<SharedFixture>) -> StatusCode {
        fixture.lock().unwrap().compaction_calls += 1;
        StatusCode::NO_CONTENT
    }

    async fn fixture_retention(
        State(fixture): State<SharedFixture>,
        Json(request): Json<serde_json::Value>,
    ) -> StatusCode {
        let mut fixture = fixture.lock().unwrap();
        fixture.retention_readiness.push(
            request
                .get("cleanup_ready")
                .and_then(serde_json::Value::as_bool)
                .unwrap(),
        );
        fixture.retention_status
    }

    async fn fixture_download(State(fixture): State<SharedFixture>) -> (StatusCode, Vec<u8>) {
        let mut fixture = fixture.lock().unwrap();
        fixture.transfers += 1;
        fixture.download_calls += 1;
        (fixture.download_status, fixture.ciphertext.clone())
    }

    fn test_runtime(path: &std::path::Path, origin: String) -> Runtime {
        let vault_id = VaultId(Uuid::new_v4());
        let device_id = DeviceId(Uuid::new_v4());
        let client = Client::open(
            ClientConfig {
                database_path: path.join("vault.sqlite"),
                vault_id,
                device_id,
            },
            DatabaseKey::new(&[7; 32]).unwrap(),
        )
        .unwrap();
        let profile = peppy_crypto::KeyProfile::new(vault_id.0, 1).unwrap();
        let phrase = "correct horse battery staple";
        let root = peppy_crypto::derive_root_key(phrase, &profile).unwrap();
        let header = peppy_crypto::create_vault_check_header(&root, profile.clone()).unwrap();
        client.unlock(&profile, &header, phrase).unwrap();
        Runtime {
            state_dir: path.to_owned(),
            transport: peppy_gateway_simulator::private_http_transport(&origin).unwrap(),
            client,
            vault_id,
            device_id,
            credential: Zeroizing::new("test-device-token".into()),
            state: Arc::new(Mutex::new(RuntimeState::Offline)),
            last_synced_at: Arc::new(Mutex::new(None)),
            work: Mutex::new(()),
            sync_notify: Arc::new(Notify::new()),
            capabilities: StdMutex::new(CapabilityTracker::default()),
            download_backoff: StdMutex::new(HashMap::new()),
            grant_fence: Arc::default(),
            panic_next_sync: std::sync::atomic::AtomicBool::new(false),
        }
    }

    async fn sync_fixture(
        path: &std::path::Path,
    ) -> (Runtime, SharedFixture, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let runtime = test_runtime(path, format!("http://{}", listener.local_addr().unwrap()));
        let profile = runtime.client.active_key_profile().unwrap();
        let fixture = StdArc::new(StdMutex::new(SyncFixture {
            devices_status: StatusCode::OK,
            devices_code: None,
            device_revoked: false,
            device_id: runtime.device_id.0.to_string(),
            vault: serde_json::json!({
                "vault_id": runtime.vault_id.0,
                "device_id": runtime.device_id.0,
                "key_epoch": profile.key_epoch,
                "profile_fingerprint": profile.fingerprint().unwrap(),
            }),
            events: Vec::new(),
            ciphertext: Vec::new(),
            uploaded: std::collections::HashSet::new(),
            event_response: EventResponse::Accept,
            reject_media: false,
            download_status: StatusCode::OK,
            retention_status: StatusCode::NO_CONTENT,
            retention_readiness: Vec::new(),
            compaction_calls: 0,
            download_calls: 0,
            transfers: 0,
            sync_passes: 0,
            publication_gate: None,
        }));
        let router = Router::new()
            .route("/v1/devices", get(fixture_devices))
            .route("/v1/vault", get(fixture_vault))
            .route(
                "/v1/events",
                get(fixture_events_get).post(fixture_events_post),
            )
            .route("/v1/attachments/reserve", post(fixture_reserve))
            .route("/v1/attachments/{id}/upload", put(fixture_upload))
            .route("/v1/attachments/{id}/finalize", post(fixture_finalize))
            .route(
                "/v1/devices/self/retention-capability",
                put(fixture_retention),
            )
            .route("/v1/compaction/capability", post(fixture_compaction))
            .route("/v1/attachments/{id}", get(fixture_download))
            .layer(axum::extract::DefaultBodyLimit::max(16 * 1024 * 1024))
            .with_state(fixture.clone());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (runtime, fixture, server)
    }

    fn registry_config(path: &std::path::Path) -> WorkerConfig {
        WorkerConfig {
            api_url: "http://127.0.0.1:1".into(),
            public_api_url: "http://127.0.0.1:1".into(),
            state_dir: path.join("registry-state"),
            key_file: path.join("registry-key"),
            worker_token_file: path.join("worker-token"),
            bind_addr: "127.0.0.1:0".parse().unwrap(),
        }
    }

    async fn wait_for_events(fixture: &SharedFixture, expected: usize) {
        tokio::time::timeout(Duration::from_secs(2), async {
            while fixture.lock().unwrap().events.len() < expected {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("registry worker did not publish the expected envelopes");
    }

    async fn wait_for_sync_passes(fixture: &SharedFixture, expected: usize) {
        tokio::time::timeout(Duration::from_secs(2), async {
            while fixture.lock().unwrap().sync_passes < expected {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("registry worker did not start the expected pass");
    }

    async fn wait_for_publication_gate(gate: &WorkerPublicationGate) {
        tokio::time::timeout(Duration::from_secs(2), gate.entered.notified())
            .await
            .expect("registry worker did not reach the gated publication");
    }

    fn fixture_gateway(path: &std::path::Path, runtime: &Runtime) -> Client {
        let client = Client::open(
            ClientConfig {
                database_path: path.join("gateway.sqlite"),
                vault_id: runtime.vault_id,
                device_id: DeviceId::new(),
            },
            DatabaseKey::new(&[8; 32]).unwrap(),
        )
        .unwrap();
        let profile = runtime.client.active_key_profile().unwrap();
        let phrase = "correct horse battery staple";
        let root = peppy_crypto::derive_root_key(phrase, &profile).unwrap();
        let header: VaultCheckHeader =
            peppy_crypto::create_vault_check_header(&root, profile.clone()).unwrap();
        client.unlock(&profile, &header, phrase).unwrap();
        client
    }

    fn queue_outbox(client: &Client, provider_message_id: &str) {
        client
            .capture_incoming_mms(IncomingMms {
                conversation_id: None,
                sender_address: "+15555550100".into(),
                body: "fixture outbox".into(),
                recipients: Vec::new(),
                subject: None,
                provider_message_id: Some(provider_message_id.into()),
                imported: false,
                attachment_ids: Vec::new(),
            })
            .unwrap();
    }

    fn queue_publishable_text(runtime: &Runtime, provider_message_id: &str) -> String {
        queue_outbox(&runtime.client, provider_message_id);
        runtime.client.seal_pending_batch(1).unwrap();
        let pending = runtime.client.pending_outbox_batch(1).unwrap();
        assert_eq!(pending.len(), 1, "the independent text must be publishable");
        pending[0].envelope_id.to_string()
    }

    async fn queue_remote_attachment(runtime: &Runtime) {
        let gateway = fixture_gateway(&runtime.state_dir, runtime);
        let source = runtime.state_dir.join("incoming.png");
        fs::write(
            &source,
            fs::read(
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/fixtures/media/valid-1x1.png"),
            )
            .unwrap(),
        )
        .unwrap();
        let attachment = gateway
            .prepare_attachment(&source, "image/png", "incoming.png")
            .unwrap();
        gateway
            .capture_incoming_mms(IncomingMms {
                conversation_id: None,
                sender_address: "+15555550104".into(),
                body: "attachment remains pending".into(),
                recipients: Vec::new(),
                subject: None,
                provider_message_id: Some("fixture-pending-download".into()),
                imported: false,
                attachment_ids: vec![attachment.attachment_id],
            })
            .unwrap();
        peppy_gateway_simulator::upload_media_with_transport(
            &gateway,
            &runtime.transport,
            &runtime.credential,
        )
        .await
        .unwrap();
        peppy_gateway_simulator::upload_pending_with_transport(
            &gateway,
            &runtime.transport,
            &runtime.credential,
        )
        .await
        .unwrap();
    }

    /// A remote original, uploaded by a gateway phone and captured as a held-back download.
    async fn queue_large_remote(
        runtime: &Runtime,
        bytes: &[u8],
        media_type: &str,
        name: &str,
    ) -> peppy_client_core::AttachmentId {
        let gateway = fixture_gateway(&runtime.state_dir, runtime);
        let source = runtime.state_dir.join(name);
        fs::write(&source, bytes).unwrap();
        let attachment = gateway
            .prepare_attachment(&source, media_type, name)
            .unwrap();
        gateway
            .capture_incoming_mms(IncomingMms {
                conversation_id: None,
                sender_address: "+15555550106".into(),
                body: "large attachment".into(),
                recipients: Vec::new(),
                subject: None,
                provider_message_id: Some(format!("fixture-{name}")),
                imported: false,
                attachment_ids: vec![attachment.attachment_id],
            })
            .unwrap();
        peppy_gateway_simulator::upload_media_with_transport(
            &gateway,
            &runtime.transport,
            &runtime.credential,
        )
        .await
        .unwrap();
        peppy_gateway_simulator::upload_pending_with_transport(
            &gateway,
            &runtime.transport,
            &runtime.credential,
        )
        .await
        .unwrap();
        attachment.attachment_id
    }

    /// A PNG of deterministic noise, so it stays above the eager-download size.
    fn noise_png(side: u32) -> Vec<u8> {
        let mut state = 0x2545_f491_u32;
        let image = image::RgbImage::from_fn(side, side, |_, _| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let [r, g, b, _] = state.to_le_bytes();
            image::Rgb([r, g, b])
        });
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        bytes.into_inner()
    }

    fn tool_payload(result: &serde_json::Value) -> serde_json::Value {
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    #[tokio::test]
    async fn get_attachment_demands_a_remote_original_and_serves_it_after_sync() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, _fixture, server) = sync_fixture(temp.path()).await;
        let png = noise_png(1024);
        assert!(png.len() as u64 > peppy_client_core::EAGER_MEDIA_PLAINTEXT_BYTES);
        let id = queue_large_remote(&runtime, &png, "image/png", "large.png").await;
        runtime.sync_once().await.unwrap();
        assert!(!runtime.client.attachment_download_requested(id).unwrap());
        let args = serde_json::json!({"attachment_id": id});
        let woken = std::sync::atomic::AtomicBool::new(false);
        let wake = || woken.store(true, std::sync::atomic::Ordering::SeqCst);

        let first = crate::tools::fetch_attachment(&runtime.client, &args, &wake)
            .await
            .unwrap();
        assert_eq!(first["status"], "downloading");
        assert!(runtime.client.attachment_download_requested(id).unwrap());
        assert!(woken.load(std::sync::atomic::Ordering::SeqCst));

        runtime.sync_once().await.unwrap();
        let ready = crate::tools::fetch_attachment(&runtime.client, &args, &|| {})
            .await
            .unwrap();
        let meta = tool_payload(&ready);
        assert_eq!(meta["status"], "ready");
        assert_eq!(meta["downscaled_from"]["bytes"], png.len());
        assert_eq!(ready["content"][1]["type"], "image");
        assert_eq!(ready["content"][1]["mimeType"], "image/jpeg");
        server.abort();
    }

    #[tokio::test]
    async fn get_attachment_refuses_an_oversize_remote_original_without_demand() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, _fixture, server) = sync_fixture(temp.path()).await;
        let archive = vec![7_u8; 3 * 1024 * 1024];
        let id = queue_large_remote(&runtime, &archive, "application/zip", "large.zip").await;
        runtime.sync_once().await.unwrap();
        let woken = std::sync::atomic::AtomicBool::new(false);
        let wake = || woken.store(true, std::sync::atomic::Ordering::SeqCst);

        let result = crate::tools::fetch_attachment(
            &runtime.client,
            &serde_json::json!({"attachment_id": id}),
            &wake,
        )
        .await
        .unwrap();
        assert_eq!(result["isError"], true);
        assert_eq!(tool_payload(&result)["code"], "attachment_too_large");
        assert!(!runtime.client.attachment_download_requested(id).unwrap());
        assert!(!woken.load(std::sync::atomic::Ordering::SeqCst));
        server.abort();
    }

    fn queue_dependent_mms(runtime: &Runtime) {
        let source = runtime.state_dir.join("dependent.png");
        fs::write(
            &source,
            fs::read(
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/fixtures/media/valid-1x1.png"),
            )
            .unwrap(),
        )
        .unwrap();
        let attachment = runtime
            .client
            .prepare_attachment(&source, "image/png", "dependent.png")
            .unwrap();
        runtime
            .client
            .capture_incoming_mms(IncomingMms {
                conversation_id: None,
                sender_address: "+15555550105".into(),
                body: "dependent MMS remains held".into(),
                recipients: Vec::new(),
                subject: None,
                provider_message_id: Some("fixture-dependent-mms".into()),
                imported: false,
                attachment_ids: vec![attachment.attachment_id],
            })
            .unwrap();
    }

    fn posted_envelope_ids(fixture: &SharedFixture) -> Vec<String> {
        fixture
            .lock()
            .unwrap()
            .events
            .iter()
            .map(|event| event["envelope_id"].as_str().unwrap().to_owned())
            .collect()
    }

    #[tokio::test]
    async fn sync_downloads_before_a_coded_outbox_rejection() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, fixture, server) = sync_fixture(temp.path()).await;
        let gateway = fixture_gateway(temp.path(), &runtime);
        let png = fs::read(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures/media/valid-1x1.png"),
        )
        .unwrap();
        let source = temp.path().join("incoming.png");
        fs::write(&source, &png).unwrap();
        let attachment = gateway
            .prepare_attachment(&source, "image/png", "incoming.png")
            .unwrap();
        gateway
            .capture_incoming_mms(IncomingMms {
                conversation_id: None,
                sender_address: "+15555550101".into(),
                body: "fixture image".into(),
                recipients: Vec::new(),
                subject: None,
                provider_message_id: Some("fixture-image".into()),
                imported: false,
                attachment_ids: vec![attachment.attachment_id],
            })
            .unwrap();
        peppy_gateway_simulator::upload_media_with_transport(
            &gateway,
            &runtime.transport,
            &runtime.credential,
        )
        .await
        .unwrap();
        peppy_gateway_simulator::upload_pending_with_transport(
            &gateway,
            &runtime.transport,
            &runtime.credential,
        )
        .await
        .unwrap();
        queue_outbox(&runtime.client, "fixture-local");
        fixture.lock().unwrap().event_response = EventResponse::PolicyRejected;

        assert!(matches!(
            runtime.sync_once().await,
            Err(RuntimeError::OutboxRejected)
        ));
        assert_eq!(runtime.state().await, RuntimeState::Offline);
        assert!(runtime.client.pending_downloads().unwrap().is_empty());
        assert!(
            fs::read_dir(runtime.state_dir.join("vault.sqlite.media"))
                .unwrap()
                .next()
                .is_some(),
            "the replayed image was not installed"
        );
        assert!(!runtime.client.pending_outbox_batch(100).unwrap().is_empty());
        server.abort();
    }

    #[tokio::test]
    async fn sync_keeps_online_after_a_coded_attachment_rejection() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, fixture, server) = sync_fixture(temp.path()).await;
        queue_outbox(&runtime.client, "fixture-independent-outbox");
        let source = temp.path().join("outgoing.png");
        fs::write(
            &source,
            fs::read(
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/fixtures/media/valid-1x1.png"),
            )
            .unwrap(),
        )
        .unwrap();
        let attachment = runtime
            .client
            .prepare_attachment(&source, "image/png", "outgoing.png")
            .unwrap();
        runtime
            .client
            .capture_incoming_mms(IncomingMms {
                conversation_id: None,
                sender_address: "+15555550102".into(),
                body: "fixture attachment".into(),
                recipients: Vec::new(),
                subject: None,
                provider_message_id: Some("fixture-attachment".into()),
                imported: false,
                attachment_ids: vec![attachment.attachment_id],
            })
            .unwrap();
        fixture.lock().unwrap().reject_media = true;

        runtime.sync_once().await.unwrap();
        assert_eq!(runtime.state().await, RuntimeState::Online);
        assert_eq!(fixture.lock().unwrap().events.len(), 2);
        server.abort();
    }

    #[tokio::test]
    async fn recoverable_incoming_attachment_failure_holds_dependent_mms_and_publishes_text_once() {
        for corrupt_ciphertext in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let (runtime, fixture, server) = sync_fixture(temp.path()).await;
            queue_remote_attachment(&runtime).await;
            let text_id = queue_publishable_text(&runtime, "fixture-independent-text");
            queue_dependent_mms(&runtime);
            {
                let mut fixture_state = fixture.lock().unwrap();
                if corrupt_ciphertext {
                    fixture_state.ciphertext[0] ^= 1;
                } else {
                    fixture_state.download_status = StatusCode::NOT_FOUND;
                }
                fixture_state.reject_media = true;
            }

            runtime.sync_once().await.unwrap();

            assert_eq!(runtime.state().await, RuntimeState::Online);
            assert_eq!(
                posted_envelope_ids(&fixture)
                    .iter()
                    .filter(|id| *id == &text_id)
                    .count(),
                1
            );
            assert_eq!(posted_envelope_ids(&fixture).len(), 4);
            assert!(!runtime.client.pending_downloads().unwrap().is_empty());
            assert_eq!(runtime.client.pending_uploads().unwrap().len(), 1);
            assert!(runtime.client.pending_outbox_batch(100).unwrap().is_empty());

            runtime.sync_once().await.unwrap();
            assert_eq!(
                posted_envelope_ids(&fixture)
                    .iter()
                    .filter(|id| *id == &text_id)
                    .count(),
                1,
                "the independent text is posted exactly once"
            );
            assert_eq!(posted_envelope_ids(&fixture).len(), 4);
            assert!(!runtime.client.pending_downloads().unwrap().is_empty());
            server.abort();
        }
    }

    #[tokio::test]
    async fn attachment_download_auth_failure_prevents_publishable_text_publication() {
        for status in [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN] {
            let temp = tempfile::tempdir().unwrap();
            let (runtime, fixture, server) = sync_fixture(temp.path()).await;
            queue_remote_attachment(&runtime).await;
            let text_id = queue_publishable_text(&runtime, "fixture-auth-blocked-text");
            fixture.lock().unwrap().download_status = status;

            assert!(matches!(runtime.sync_once().await, Err(RuntimeError::Sync)));
            assert_eq!(runtime.state().await, RuntimeState::Offline);
            assert_eq!(posted_envelope_ids(&fixture).len(), 2);
            assert!(!posted_envelope_ids(&fixture).contains(&text_id));
            assert_eq!(
                runtime.client.pending_outbox_batch(1).unwrap()[0]
                    .envelope_id
                    .to_string(),
                text_id
            );
            server.abort();
        }
    }

    #[tokio::test]
    async fn local_storage_failure_prevents_publishable_text_publication() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, fixture, server) = sync_fixture(temp.path()).await;
        queue_remote_attachment(&runtime).await;
        let text_id = queue_publishable_text(&runtime, "fixture-storage-blocked-text");
        let scratch = runtime.state_dir.join("SIMULATED-downloads");
        fs::write(&scratch, b"not a directory").unwrap();

        assert!(matches!(runtime.sync_once().await, Err(RuntimeError::Sync)));
        assert_eq!(runtime.state().await, RuntimeState::Offline);
        assert_eq!(posted_envelope_ids(&fixture).len(), 2);
        assert!(!posted_envelope_ids(&fixture).contains(&text_id));
        assert_eq!(
            runtime.client.pending_outbox_batch(1).unwrap()[0]
                .envelope_id
                .to_string(),
            text_id
        );
        server.abort();
    }

    #[tokio::test]
    async fn fatal_core_download_failure_prevents_publishable_text_publication() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, fixture, server) = sync_fixture(temp.path()).await;
        queue_remote_attachment(&runtime).await;
        let text_id = queue_publishable_text(&runtime, "fixture-core-blocked-text");
        let staging_dir = runtime.state_dir.join("vault.sqlite.media").join("tmp");
        fs::remove_dir(&staging_dir).unwrap();
        fs::write(&staging_dir, b"not a directory").unwrap();

        assert!(matches!(runtime.sync_once().await, Err(RuntimeError::Sync)));
        assert_eq!(runtime.state().await, RuntimeState::Offline);
        assert_eq!(posted_envelope_ids(&fixture).len(), 2);
        assert!(!posted_envelope_ids(&fixture).contains(&text_id));
        assert_eq!(
            runtime.client.pending_outbox_batch(1).unwrap()[0]
                .envelope_id
                .to_string(),
            text_id
        );
        server.abort();
    }

    #[tokio::test]
    async fn sync_uploads_an_attachment_and_its_dependent_envelope_in_one_pass() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, fixture, server) = sync_fixture(temp.path()).await;
        let source = temp.path().join("queued-image.png");
        fs::write(
            &source,
            fs::read(
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/fixtures/media/valid-1x1.png"),
            )
            .unwrap(),
        )
        .unwrap();
        let attachment = runtime
            .client
            .prepare_attachment(&source, "image/png", "queued-image.png")
            .unwrap();
        runtime
            .client
            .capture_incoming_mms(IncomingMms {
                conversation_id: None,
                sender_address: "+15555550103".into(),
                body: "queued image command".into(),
                recipients: Vec::new(),
                subject: None,
                provider_message_id: Some("fixture-dependent-image".into()),
                imported: false,
                attachment_ids: vec![attachment.attachment_id],
            })
            .unwrap();

        runtime.sync_once().await.unwrap();

        assert_eq!(runtime.state().await, RuntimeState::Online);
        assert_eq!(fixture.lock().unwrap().events.len(), 2);
        assert!(runtime.client.pending_uploads().unwrap().is_empty());
        assert!(runtime.client.pending_outbox_batch(100).unwrap().is_empty());
        server.abort();
    }

    #[tokio::test]
    async fn retention_capability_uses_the_device_put_route_for_readiness() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, fixture, server) = sync_fixture(temp.path()).await;

        runtime.sync_once().await.unwrap();

        assert_eq!(
            fixture.lock().unwrap().retention_readiness,
            vec![false, true]
        );
        server.abort();
    }

    #[tokio::test]
    async fn steady_state_sync_skips_redundant_retention_and_compaction_capability_calls() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, fixture, server) = sync_fixture(temp.path()).await;

        runtime.sync_once().await.unwrap();
        assert_eq!(
            fixture.lock().unwrap().retention_readiness,
            vec![false, true]
        );
        assert_eq!(fixture.lock().unwrap().compaction_calls, 1);

        runtime.sync_once().await.unwrap();
        assert_eq!(
            fixture.lock().unwrap().retention_readiness,
            vec![false, true],
            "second steady-state pass must perform 0 retention-capability PUT calls"
        );
        assert_eq!(
            fixture.lock().unwrap().compaction_calls,
            1,
            "second steady-state pass must perform 0 compaction/capability POST calls"
        );
        server.abort();
    }

    #[tokio::test]
    async fn offline_recovery_resets_capabilities_and_renegotiates_on_next_pass() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, fixture, server) = sync_fixture(temp.path()).await;

        runtime.sync_once().await.unwrap();
        assert_eq!(
            fixture.lock().unwrap().retention_readiness,
            vec![false, true]
        );
        assert_eq!(fixture.lock().unwrap().compaction_calls, 1);

        fixture.lock().unwrap().devices_status = StatusCode::SERVICE_UNAVAILABLE;
        assert!(matches!(runtime.sync_once().await, Err(RuntimeError::Sync)));
        assert_eq!(runtime.state().await, RuntimeState::Offline);

        fixture.lock().unwrap().devices_status = StatusCode::OK;
        runtime.sync_once().await.unwrap();
        assert_eq!(runtime.state().await, RuntimeState::Online);
        assert_eq!(
            fixture.lock().unwrap().retention_readiness,
            vec![false, true, false, true]
        );
        assert_eq!(fixture.lock().unwrap().compaction_calls, 2);
        server.abort();
    }

    #[tokio::test]
    async fn recoverable_download_failure_backs_off_until_cleared_by_get_attachment() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, fixture, server) = sync_fixture(temp.path()).await;
        queue_remote_attachment(&runtime).await;
        fixture.lock().unwrap().download_status = StatusCode::NOT_FOUND;

        runtime.sync_once().await.unwrap();
        assert_eq!(runtime.state().await, RuntimeState::Online);
        assert_eq!(fixture.lock().unwrap().download_calls, 1);
        let pending = runtime.client.pending_downloads().unwrap();
        assert_eq!(pending.len(), 1);
        let attachment_id = pending[0].attachment_id;

        // Immediate follow-up sync must back off instead of re-fetching the missing attachment.
        runtime.sync_once().await.unwrap();
        assert_eq!(
            fixture.lock().unwrap().download_calls,
            1,
            "backed-off attachment must not be immediately re-fetched"
        );

        // Explicit get_attachment demand clears the backoff so the next sync retries immediately.
        fixture.lock().unwrap().download_status = StatusCode::OK;
        let call = peppy_hosted_api::mcp::McpWorkerCallRequest {
            vault_id: runtime.vault_id().0,
            device_id: runtime.device_id().0,
            grant_id: Uuid::new_v4(),
            scopes: vec![peppy_hosted_api::mcp::McpScope::ConversationsRead],
            request: serde_json::json!({
                "method": "tools/call",
                "params": {
                    "name": "get_attachment",
                    "arguments": { "attachment_id": attachment_id }
                }
            }),
        };
        let response = crate::tools::call_tool(&runtime, &call).await.unwrap();
        assert_eq!(tool_payload(&response)["status"], "downloading");

        runtime.sync_once().await.unwrap();
        assert_eq!(fixture.lock().unwrap().download_calls, 2);
        assert!(runtime.client.pending_downloads().unwrap().is_empty());
        server.abort();
    }

    #[tokio::test]
    async fn ensure_live_revocation_takes_precedence_over_key_profile_mismatch() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, fixture, server) = sync_fixture(temp.path()).await;
        {
            let mut fixture = fixture.lock().unwrap();
            fixture.device_revoked = true;
            fixture.vault["profile_fingerprint"] = serde_json::json!("mismatched-fingerprint");
        }

        assert!(matches!(
            runtime.ensure_live().await,
            Err(RuntimeError::NotLive)
        ));
        assert_eq!(runtime.state().await, RuntimeState::Revoked);
        server.abort();
    }

    #[tokio::test]
    async fn retention_capability_put_preserves_the_legacy_unsupported_fallback() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, fixture, server) = sync_fixture(temp.path()).await;
        fixture.lock().unwrap().retention_status = StatusCode::METHOD_NOT_ALLOWED;

        runtime.sync_once().await.unwrap();

        assert_eq!(fixture.lock().unwrap().retention_readiness, vec![false]);
        assert!(
            !runtime
                .client
                .attachment_retention_protocol_enabled()
                .unwrap()
        );
        server.abort();
    }

    #[tokio::test]
    async fn retention_auth_denial_is_retryable_without_revoking() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, fixture, server) = sync_fixture(temp.path()).await;
        fixture.lock().unwrap().retention_status = StatusCode::UNAUTHORIZED;
        assert!(matches!(runtime.sync_once().await, Err(RuntimeError::Sync)));
        assert_eq!(runtime.state().await, RuntimeState::Offline);
        assert!(temp.path().join("vault.sqlite").exists());
        fixture.lock().unwrap().retention_status = StatusCode::NO_CONTENT;
        runtime.sync_once().await.unwrap();
        assert_eq!(runtime.state().await, RuntimeState::Online);
        server.abort();
    }

    #[tokio::test]
    async fn bounded_publication_schedules_an_eligible_follow_up_pass() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, fixture, server) = sync_fixture(temp.path()).await;
        for index in 0..101 {
            queue_outbox(&runtime.client, &format!("fixture-bounded-{index}"));
        }

        runtime.sync_once().await.unwrap();

        assert_eq!(fixture.lock().unwrap().events.len(), 100);
        tokio::time::timeout(
            std::time::Duration::from_millis(100),
            runtime.sync_requested(),
        )
        .await
        .expect("an eligible sealed envelope schedules a later pass");
        runtime.sync_once().await.unwrap();
        assert_eq!(fixture.lock().unwrap().events.len(), 102);
        server.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn registry_worker_yields_between_publication_batches_and_delivers_each_envelope_once() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, fixture, server) = sync_fixture(temp.path()).await;
        for index in 0..101 {
            queue_outbox(&runtime.client, &format!("fixture-worker-fairness-{index}"));
        }
        let vault_id = runtime.vault_id().0;
        let gate = WorkerPublicationGate::after(100);
        fixture.lock().unwrap().publication_gate = Some(gate.clone());
        let registry = RuntimeRegistry::open(registry_config(temp.path())).unwrap();
        registry.insert(runtime).await.unwrap();
        let runtime = registry.get(vault_id).await.unwrap();

        wait_for_publication_gate(&gate).await;
        let read_acquired = StdArc::new(Notify::new());
        let release_read = StdArc::new(Notify::new());
        let reader_runtime = runtime.clone();
        let reader_acquired = read_acquired.clone();
        let reader_release = release_read.clone();
        let reader = tokio::spawn(async move {
            let _work = reader_runtime.work_guard().await;
            reader_acquired.notify_one();
            reader_release.notified().await;
        });
        tokio::task::yield_now().await;
        gate.release.notify_one();

        tokio::time::timeout(Duration::from_secs(2), read_acquired.notified())
            .await
            .expect("queued MCP read did not acquire work between publication batches");
        assert_eq!(fixture.lock().unwrap().events.len(), 100);

        release_read.notify_one();
        reader.await.unwrap();
        wait_for_events(&fixture, 102).await;
        let published = fixture
            .lock()
            .unwrap()
            .events
            .iter()
            .map(|event| serde_json::to_vec(event).unwrap())
            .collect::<HashSet<_>>();
        assert_eq!(
            published.len(),
            102,
            "an envelope was published more than once"
        );
        registry.shutdown().await;
        server.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn registry_worker_revocation_fences_the_queued_publication_pass() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, fixture, server) = sync_fixture(temp.path()).await;
        for index in 0..101 {
            queue_outbox(&runtime.client, &format!("fixture-worker-revoke-{index}"));
        }
        let vault_id = runtime.vault_id().0;
        let device_id = runtime.device_id().0;
        let gate = WorkerPublicationGate::after(100);
        fixture.lock().unwrap().publication_gate = Some(gate.clone());
        let registry = RuntimeRegistry::open(registry_config(temp.path())).unwrap();
        registry.insert(runtime).await.unwrap();
        let runtime = registry.get(vault_id).await.unwrap();

        wait_for_publication_gate(&gate).await;
        let read_acquired = StdArc::new(Notify::new());
        let release_read = StdArc::new(Notify::new());
        let reader_runtime = runtime.clone();
        let reader_acquired = read_acquired.clone();
        let reader_release = release_read.clone();
        let reader = tokio::spawn(async move {
            let _work = reader_runtime.work_guard().await;
            reader_acquired.notify_one();
            reader_release.notified().await;
        });
        tokio::task::yield_now().await;
        gate.release.notify_one();
        tokio::time::timeout(Duration::from_secs(2), read_acquired.notified())
            .await
            .expect("queued MCP read did not acquire work before revocation");

        let revoke = tokio::spawn(async move { registry.revoke(vault_id, device_id).await });
        tokio::task::yield_now().await;
        release_read.notify_one();
        reader.await.unwrap();
        revoke.await.unwrap().unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(fixture.lock().unwrap().events.len(), 100);
        server.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn registry_worker_quiesces_when_only_a_held_attachment_envelope_remains() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, fixture, server) = sync_fixture(temp.path()).await;
        let source = temp.path().join("held-worker-image.png");
        fs::write(
            &source,
            fs::read(
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/fixtures/media/valid-1x1.png"),
            )
            .unwrap(),
        )
        .unwrap();
        let attachment = runtime
            .client
            .prepare_attachment(&source, "image/png", "held-worker-image.png")
            .unwrap();
        runtime
            .client
            .capture_incoming_mms(IncomingMms {
                conversation_id: None,
                sender_address: "+15555550104".into(),
                body: "held worker attachment".into(),
                recipients: Vec::new(),
                subject: None,
                provider_message_id: Some("fixture-held-worker".into()),
                imported: false,
                attachment_ids: vec![attachment.attachment_id],
            })
            .unwrap();
        fixture.lock().unwrap().reject_media = true;
        let vault_id = runtime.vault_id().0;
        let registry = RuntimeRegistry::open(registry_config(temp.path())).unwrap();
        registry.insert(runtime).await.unwrap();

        wait_for_sync_passes(&fixture, 1).await;
        let runtime = registry.get(vault_id).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while runtime.state().await != RuntimeState::Online {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("held-only publication pass did not settle");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(fixture.lock().unwrap().sync_passes, 1);
        assert_eq!(fixture.lock().unwrap().events.len(), 1);
        assert_eq!(runtime.client.pending_outbox_batch(1).unwrap().len(), 0);
        assert_eq!(runtime.client.pending_uploads().unwrap().len(), 1);
        registry.shutdown().await;
        server.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn registry_worker_coalesces_wakes_arriving_during_a_successful_final_pass() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, fixture, server) = sync_fixture(temp.path()).await;
        for index in 0..100 {
            queue_outbox(&runtime.client, &format!("fixture-worker-wake-{index}"));
        }
        let vault_id = runtime.vault_id().0;
        let gate = WorkerPublicationGate::after(100);
        fixture.lock().unwrap().publication_gate = Some(gate.clone());
        let registry = RuntimeRegistry::open(registry_config(temp.path())).unwrap();
        registry.insert(runtime).await.unwrap();
        let runtime = registry.get(vault_id).await.unwrap();

        wait_for_publication_gate(&gate).await;
        for _ in 0..3 {
            runtime.request_sync();
        }
        gate.release.notify_one();
        wait_for_sync_passes(&fixture, 2).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(fixture.lock().unwrap().sync_passes, 2);
        assert_eq!(fixture.lock().unwrap().events.len(), 100);
        registry.shutdown().await;
        server.abort();
    }

    #[tokio::test]
    async fn sync_marks_bodiless_event_rejections_offline() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, fixture, server) = sync_fixture(temp.path()).await;
        queue_outbox(&runtime.client, "fixture-bodiless");
        fixture.lock().unwrap().event_response = EventResponse::BodilessRejected;

        assert!(matches!(runtime.sync_once().await, Err(RuntimeError::Sync)));
        assert_eq!(runtime.state().await, RuntimeState::Offline);
        server.abort();
    }

    #[tokio::test]
    async fn liveness_rejection_precedes_all_transfers_and_recovers() {
        for code in [None, Some("operation_not_permitted")] {
            let temp = tempfile::tempdir().unwrap();
            let (runtime, fixture, server) = sync_fixture(temp.path()).await;
            queue_outbox(&runtime.client, "fixture-liveness");
            {
                let mut fixture = fixture.lock().unwrap();
                fixture.devices_status = StatusCode::FORBIDDEN;
                fixture.devices_code = code;
            }
            assert!(matches!(
                runtime.ensure_live().await,
                Err(RuntimeError::Sync)
            ));
            assert!(matches!(runtime.sync_once().await, Err(RuntimeError::Sync)));
            assert_eq!(runtime.state().await, RuntimeState::Offline);
            assert_eq!(fixture.lock().unwrap().transfers, 0);
            assert!(temp.path().join("vault.sqlite").exists());
            fixture.lock().unwrap().devices_status = StatusCode::OK;
            runtime.sync_once().await.unwrap();
            assert_eq!(runtime.state().await, RuntimeState::Online);
            server.abort();
        }
    }

    #[tokio::test]
    async fn authoritative_roster_revocation_remains_terminal() {
        let temp = tempfile::tempdir().unwrap();
        let (runtime, fixture, server) = sync_fixture(temp.path()).await;
        fixture.lock().unwrap().device_revoked = true;
        assert!(matches!(
            runtime.sync_once().await,
            Err(RuntimeError::NotLive)
        ));
        assert_eq!(runtime.state().await, RuntimeState::Revoked);
        fixture.lock().unwrap().device_revoked = false;
        assert!(matches!(
            runtime.ensure_live().await,
            Err(RuntimeError::NotLive)
        ));
        runtime.revoke().await.unwrap();
        assert!(!temp.path().join("vault.sqlite").exists());
        server.abort();
    }

    #[tokio::test]
    async fn malformed_roster_is_transient_and_does_not_revoke_the_runtime() {
        let temp = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let runtime = test_runtime(
            temp.path(),
            format!("http://{}", listener.local_addr().unwrap()),
        );
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                axum::Router::new().route(
                    "/v1/devices",
                    axum::routing::get(|| async {
                        axum::Json(serde_json::json!({"devices":"bad"}))
                    }),
                ),
            )
            .await
            .unwrap()
        });

        assert!(matches!(runtime.sync_once().await, Err(RuntimeError::Sync)));
        assert_eq!(runtime.state().await, RuntimeState::Offline);
        server.abort();
    }

    #[tokio::test]
    async fn status_reports_exact_wire_states_and_recorded_sync_time() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = test_runtime(temp.path(), "http://127.0.0.1:1".into());
        let timestamp = std::time::UNIX_EPOCH + std::time::Duration::from_millis(1_700_000_000_123);
        *runtime.last_synced_at.lock().await = Some(timestamp);
        assert_eq!(runtime.last_synced_at().await, Some(timestamp));
        for (state, wire) in [
            (RuntimeState::Offline, "offline"),
            (RuntimeState::Online, "online"),
            (RuntimeState::NeedsApproval, "needs_approval"),
            (RuntimeState::Revoked, "revoked"),
        ] {
            *runtime.state.lock().await = state;
            let status = crate::http::status_response(runtime.vault_id.0, Some(&runtime)).await;
            assert_eq!(status["state"], wire);
            assert_eq!(status["last_synced_at"], "2023-11-14T22:13:20.123Z");
        }
        let missing = crate::http::status_response(runtime.vault_id.0, None).await;
        assert_eq!(missing["state"], "needs_approval");
        assert!(missing["last_synced_at"].is_null());
    }

    #[tokio::test]
    async fn malformed_vault_response_is_transient_and_preserves_revocation() {
        let temp = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let runtime = test_runtime(
            temp.path(),
            format!("http://{}", listener.local_addr().unwrap()),
        );
        let device_id = runtime.device_id.0;
        let router = axum::Router::new()
            .route(
                "/v1/devices",
                axum::routing::get(move || async move {
                    axum::Json(
                        serde_json::json!({"devices":[{"device_id":device_id,"revoked":false}]}),
                    )
                }),
            )
            .route(
                "/v1/vault",
                axum::routing::get(|| async {
                    axum::Json(serde_json::json!({"profile_fingerprint":"mismatched"}))
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        assert!(matches!(runtime.sync_once().await, Err(RuntimeError::Sync)));
        assert_eq!(runtime.state().await, RuntimeState::Offline);
        server.abort();
        assert!(matches!(runtime.sync_once().await, Err(RuntimeError::Sync)));
        assert_eq!(runtime.state().await, RuntimeState::Offline);
        *runtime.state.lock().await = RuntimeState::Revoked;
        assert!(runtime.sync_once().await.is_err());
        runtime.mark_offline().await;
        assert_eq!(runtime.state().await, RuntimeState::Revoked);
    }

    #[tokio::test]
    async fn revoked_before_sync_reports_terminal_not_live() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = test_runtime(temp.path(), "http://127.0.0.1:1".into());
        *runtime.state.lock().await = RuntimeState::Revoked;

        assert!(matches!(
            runtime.sync_once().await,
            Err(RuntimeError::NotLive)
        ));
    }

    #[tokio::test]
    async fn needs_approval_still_detects_deleted_device_without_key_access() {
        let temp = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let runtime = test_runtime(
            temp.path(),
            format!("http://{}", listener.local_addr().unwrap()),
        );
        *runtime.state.lock().await = RuntimeState::NeedsApproval;
        let router = axum::Router::new().route(
            "/v1/devices",
            axum::routing::get(|| async { axum::Json(serde_json::json!({"devices":[]})) }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

        assert!(matches!(
            runtime.sync_once().await,
            Err(RuntimeError::NotLive)
        ));
        assert_eq!(runtime.state().await, RuntimeState::Revoked);
        server.abort();
    }

    #[test]
    fn cleanup_removes_sqlite_media_and_owned_scratch_only() {
        let state = tempfile::tempdir().unwrap();
        for file in [
            "vault.sqlite",
            "vault.sqlite-wal",
            "vault.sqlite-shm",
            "mcp-image-a",
        ] {
            fs::write(state.path().join(file), b"local").unwrap();
        }
        fs::create_dir(state.path().join("vault.sqlite.media")).unwrap();
        fs::create_dir(state.path().join("SIMULATED-downloads")).unwrap();
        fs::create_dir(state.path().join("custody")).unwrap();
        fs::write(state.path().join("unrelated"), b"preserve").unwrap();

        Runtime::cleanup_state_dir(state.path()).unwrap();

        assert!(!state.path().join("vault.sqlite").exists());
        assert!(!state.path().join("vault.sqlite-wal").exists());
        assert!(!state.path().join("vault.sqlite-shm").exists());
        assert!(!state.path().join("vault.sqlite.media").exists());
        assert!(!state.path().join("SIMULATED-downloads").exists());
        assert!(!state.path().join("mcp-image-a").exists());
        assert!(state.path().join("unrelated").exists());
    }

    #[test]
    fn cleanup_accepts_a_missing_state_directory() {
        let state = tempfile::tempdir().unwrap();

        Runtime::cleanup_state_dir(&state.path().join("missing")).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_unlinks_a_symlinked_download_directory_without_following_it() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let state = tempfile::tempdir().unwrap();
        let external = tempfile::tempdir().unwrap();
        let external_part = external.path().join("x.part");
        fs::write(&external_part, b"preserve").unwrap();
        fs::set_permissions(external.path(), fs::Permissions::from_mode(0o755)).unwrap();
        let original_permissions = fs::metadata(external.path()).unwrap().permissions().mode();
        let download_dir = state.path().join("SIMULATED-downloads");
        symlink(external.path(), &download_dir).unwrap();

        Runtime::cleanup_state_dir(state.path()).unwrap();

        assert!(fs::symlink_metadata(&download_dir).is_err());
        assert_eq!(fs::read(&external_part).unwrap(), b"preserve");
        assert_eq!(
            fs::metadata(external.path()).unwrap().permissions().mode(),
            original_permissions
        );
    }
}
