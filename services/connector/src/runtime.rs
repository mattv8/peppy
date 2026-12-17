//! The bound vault runtime: one `Client`, its device credential, and connector-local state.
//! Mirrors `services/mcp/src/runtime.rs`; grants and webhooks do not apply here.

use std::{
    fs::{self, OpenOptions},
    io::{self, ErrorKind},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex as StdMutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use hkdf::Hkdf;
#[cfg(any(test, feature = "test-support"))]
use peppy_client_core::{AttachmentId, networks::payload::NetworkAttachmentState};
use peppy_client_core::{
    Client, ClientConfig, DatabaseKey, NativeKeyCache, networks::payload::NetworkSendOutcome,
};
#[cfg(any(test, feature = "test-support"))]
use peppy_domain::{ConversationId, MessageId};
use peppy_domain::{DeviceId, VaultId};
use peppy_gateway_simulator::{
    HttpTransport, SimulatorError,
    worker_retention::{self, RetentionError, WorkerCapabilityState},
};
use peppy_hosted_api::account_access::{AccountAccessLevel, AccountAccessResponse, routes};
use peppy_hosted_api::connectors::{
    ConnectorAccount, ConnectorAccountState, ConnectorStatusState, ConnectorWaitingDevice,
    ConnectorWorkerLoginFlow, ConnectorWorkerLoginFlowKind, ConnectorWorkerNetworkDescriptor,
    ConnectorWorkerStatusResponse,
};
use peppy_worker_custody::{Custody, CustodyError};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::Sha256;
use thiserror::Error;
use tokio::{sync::Mutex, time::timeout};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

use crate::media::CrashPoint;
use crate::{
    bridge::{BridgeSupervisor, Disposition, InboundSink, RevokeSession},
    bridge_protocol::{AccountState, Event, LoginFlowKind, NetworkDescriptor},
    config::WorkerConfig,
    enrollment::InstalledEnrollment,
    executor,
    inbound::{self, InboundError, MEDIA_MAX_BYTES, PendingMedia},
    media::{self, MediaSource},
};

const RECORD_NAME: &str = "runtime";
/// Maximum `pending_media` rows; overflowed slots are settled before acknowledgement.
const MAX_PENDING_MEDIA: usize = 100_000;
/// Maximum rows moved out of the live queue per pressure-relief pass.
const MEDIA_ARCHIVE_BATCH: i64 = 64;
/// Media of messages older than this is not queued for download.
const MEDIA_MAX_AGE_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// Overall budget for the sequential logouts of one revoke. Over it, revoke fails and retries.
const REVOKE_BUDGET: Duration = Duration::from_secs(50);
const STATE_KEY_INFO: &[u8] = b"peppy.connector.state.v1";
/// Connector-local state: the ack cursor, pending media refs and the account mirror.
const STATE_FILE: &str = "connector-state.sqlite";
const STATE_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS cursor (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        acked_through INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS media_overflow_events (
        seq INTEGER PRIMARY KEY,
        evaluated_at_ms INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS pending_media (
        message_id TEXT NOT NULL,
        slot INTEGER NOT NULL,
        media_ref TEXT NOT NULL,
        network TEXT NOT NULL,
        account_id TEXT NOT NULL,
        media_type TEXT NOT NULL,
        name TEXT NOT NULL,
        byte_size INTEGER NOT NULL,
        state TEXT NOT NULL DEFAULT 'fetch' CHECK (state IN ('fetch', 'upload', 'publish')),
        attachment_id TEXT,
        publish_state TEXT CHECK (publish_state IN ('available', 'failed', 'quota_full')),
        cleanup_pending INTEGER NOT NULL DEFAULT 0 CHECK (cleanup_pending IN (0, 1)),
        attempts INTEGER NOT NULL DEFAULT 0,
        next_attempt_ms INTEGER NOT NULL DEFAULT 0,
        received_at_ms INTEGER NOT NULL,
        PRIMARY KEY (message_id, slot)
    );
    CREATE INDEX IF NOT EXISTS pending_media_due ON pending_media (state, next_attempt_ms, received_at_ms);
    CREATE INDEX IF NOT EXISTS pending_media_network ON pending_media (network);
    CREATE TABLE IF NOT EXISTS pending_results (
        request_id TEXT PRIMARY KEY,
        outcome TEXT NOT NULL,
        remote_id TEXT
    );
    CREATE TABLE IF NOT EXISTS accounts (
        network TEXT NOT NULL,
        account_id TEXT NOT NULL,
        body TEXT NOT NULL,
        published INTEGER NOT NULL DEFAULT 0 CHECK (published IN (0, 1)),
        confirmed INTEGER NOT NULL DEFAULT 0 CHECK (confirmed IN (0, 1)),
        PRIMARY KEY (network, account_id)
    );
    CREATE TABLE IF NOT EXISTS account_inventory_incomplete (
        id INTEGER PRIMARY KEY CHECK (id = 1)
    );";
/// How often the sync batch and the capability gate run.
const SYNC_INTERVAL: Duration = Duration::from_secs(5);
/// Upper bound on mirrored account states; a bridge that reports more is not mirrored past it.
const MAX_MIRRORED_ACCOUNTS: i64 = 256;
const MAX_CONTROL_RESPONSE_BYTES: usize = 8 * 1024 * 1024 + 64 * 1024;

/// Failures of the bound vault runtime. Messages never carry key material or identifiers.
#[derive(Debug, Error)]
pub enum RuntimeError {
    #[error("worker custody is unavailable")]
    Custody(#[from] CustodyError),
    #[error("client core rejected local state")]
    Core(#[from] peppy_client_core::Error),
    #[error("transport is unavailable: {0}")]
    Transport(String),
    #[error("another vault is already bound to this connector")]
    InUse,
    #[error("no sealed runtime record exists for this vault and device")]
    NotFound,
    #[error("bridge operation failed: {0}")]
    Bridge(String),
    #[error("local state I/O failed")]
    Io(#[from] io::Error),
}

/// Sealed restart material for one vault/device binding.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredRuntime {
    vault_id: Uuid,
    device_id: Uuid,
    database_key: Vec<u8>,
    device_credential: String,
    key_cache: Vec<u8>,
}

impl Drop for StoredRuntime {
    fn drop(&mut self) {
        self.database_key.zeroize();
        self.device_credential.zeroize();
        self.key_cache.zeroize();
    }
}

/// What the last capability-gate pass decided. Read by `status`.
#[derive(Clone, Default)]
struct GateState {
    startup_settled: bool,
    roster_ok: bool,
    paused: bool,
    /// True only when the last pass found the roster readable, every device capable, and the
    /// writes accepted. While false, inbound events are held and account states are not published.
    open: bool,
    waiting: Vec<ConnectorWaitingDevice>,
}

#[derive(Deserialize)]
struct RosterResponse {
    devices: Vec<RosterDevice>,
}

#[derive(Deserialize)]
struct RosterDevice {
    device_id: Uuid,
    revoked: bool,
    #[serde(default)]
    name: Option<String>,
}

/// Why a sync batch did not finish. A refusal is the server saying writes are not permitted.
enum BatchError {
    Refused,
    Failed(RuntimeError),
}

#[derive(Default)]
struct CapabilityTracker {
    state: WorkerCapabilityState,
    generation: u64,
}

/// Counts of the run loop's one-time and repeated work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunCounters {
    pub settlements: u32,
    pub passes: u32,
    /// Pending media refs not stored because the cap was reached. Counted, never logged with content.
    pub media_refs_dropped: u64,
}

/// One `Client` for the vault this connector is bound to.
pub struct VaultRuntime {
    state_dir: PathBuf,
    pub(crate) transport: HttpTransport,
    pub(crate) client: Client,
    pub(crate) state: StdMutex<Connection>,
    /// Fail closed in this process even if persisting the inventory marker fails.
    inventory_incomplete: AtomicBool,
    vault_id: VaultId,
    device_id: DeviceId,
    pub(crate) credential: Zeroizing<String>,
    gate: StdMutex<GateState>,
    /// Logout budget of one revoke; a test seam can shorten it.
    revoke_budget: StdMutex<Duration>,
    counters: StdMutex<RunCounters>,
    /// Row cap of `pending_media`; a test seam can lower it.
    media_limit: AtomicUsize,
    /// An unacknowledged overflow encountered rows on an unregistered network.
    media_capacity_blocked: AtomicBool,
    /// Serializes sync, gate and revoke work on this vault.
    work: Mutex<()>,
    /// Cached retention/compaction capability state across sync and media passes.
    capabilities: StdMutex<CapabilityTracker>,
    /// Publishes that fail before they reach core. A test seam; production never sets it.
    #[cfg(any(test, feature = "test-support"))]
    publish_faults: AtomicUsize,
    /// The armed crash point, if any. A test seam; production never arms one.
    #[cfg(any(test, feature = "test-support"))]
    crash_point: StdMutex<Option<CrashPoint>>,
    /// Cleanup releases that fail after the unlink. A test seam.
    #[cfg(any(test, feature = "test-support"))]
    release_faults: AtomicUsize,
    /// Terminal captures actually sent to core. A test seam for the single-publication checks.
    #[cfg(any(test, feature = "test-support"))]
    captures: AtomicUsize,
    /// Available captures actually sent to core. A test seam.
    #[cfg(any(test, feature = "test-support"))]
    available_captures: AtomicUsize,
    /// Slot link-state reads that fail. A test seam.
    #[cfg(any(test, feature = "test-support"))]
    link_state_faults: AtomicUsize,
}

impl VaultRuntime {
    /// Opens only a complete, previously sealed binding. A missing record is `NotFound`; it never
    /// allocates a replacement device, database key or cache.
    pub fn open_existing(
        config: &WorkerConfig,
        state_dir: PathBuf,
        vault: VaultId,
        device: DeviceId,
    ) -> Result<Self, RuntimeError> {
        let custody = Custody::open_existing(state_dir.join("custody"), &config.key_file)?;
        let Some(bytes) = custody.load(RECORD_NAME, &runtime_aad(vault, device))? else {
            return Err(RuntimeError::NotFound);
        };
        let mut stored: StoredRuntime =
            serde_json::from_slice(&bytes).map_err(|_| CustodyError::Invalid)?;
        if stored.vault_id != vault.0
            || stored.device_id != device.0
            || stored.database_key.len() != 32
            || stored.device_credential.is_empty()
            || stored.key_cache.is_empty()
        {
            return Err(CustodyError::Invalid.into());
        }
        let client = Client::open(
            ClientConfig {
                database_path: state_dir.join("vault.sqlite"),
                vault_id: vault,
                device_id: device,
            },
            DatabaseKey::new(&stored.database_key)?,
        )?;
        client.import_native_key_cache(&NativeKeyCache::from_native_storage(std::mem::take(
            &mut stored.key_cache,
        )))?;
        let state = open_state(
            &state_dir.join(STATE_FILE),
            &connector_state_key(&stored.database_key),
        )?;
        Ok(Self {
            transport: peppy_gateway_simulator::private_http_transport(&config.api_url)
                .map_err(|_| RuntimeError::Transport("private API origin".into()))?,
            state_dir,
            client,
            state: StdMutex::new(state),
            inventory_incomplete: AtomicBool::new(false),
            vault_id: vault,
            device_id: device,
            credential: Zeroizing::new(std::mem::take(&mut stored.device_credential)),
            gate: StdMutex::new(GateState::default()),
            revoke_budget: StdMutex::new(REVOKE_BUDGET),
            counters: StdMutex::new(RunCounters {
                settlements: 0,
                passes: 0,
                media_refs_dropped: 0,
            }),
            media_limit: AtomicUsize::new(MAX_PENDING_MEDIA),
            media_capacity_blocked: AtomicBool::new(false),
            work: Mutex::new(()),
            capabilities: StdMutex::new(CapabilityTracker::default()),
            #[cfg(any(test, feature = "test-support"))]
            publish_faults: AtomicUsize::new(0),
            #[cfg(any(test, feature = "test-support"))]
            crash_point: StdMutex::new(None),
            #[cfg(any(test, feature = "test-support"))]
            release_faults: AtomicUsize::new(0),
            #[cfg(any(test, feature = "test-support"))]
            captures: AtomicUsize::new(0),
            #[cfg(any(test, feature = "test-support"))]
            available_captures: AtomicUsize::new(0),
            #[cfg(any(test, feature = "test-support"))]
            link_state_faults: AtomicUsize::new(0),
        })
    }

    /// Seals the restart material of a completed enrollment, then opens the vault the same way a
    /// later start does.
    /// Seals a completed enrollment and opens the vault. `installed` is only borrowed: the handoff
    /// commit is the last step, so a failure at any earlier step leaves the material usable for the
    /// registry's retry. A replayed install (already committed) is refused.
    pub fn from_install(
        config: &WorkerConfig,
        state_dir: PathBuf,
        installed: &mut InstalledEnrollment,
    ) -> Result<Self, RuntimeError> {
        let (vault, device) = (installed.vault_id, installed.device_id);
        let custody = Custody::open_existing(state_dir.join("custody"), &config.key_file)?;
        let record = StoredRuntime {
            vault_id: vault.0,
            device_id: device.0,
            database_key: installed.database_key.to_vec(),
            device_credential: installed.device_credential.clone(),
            key_cache: installed.key_cache.native_storage_bytes().to_vec(),
        };
        let bytes = Zeroizing::new(serde_json::to_vec(&record).map_err(|_| CustodyError::Invalid)?);
        custody.store(RECORD_NAME, &runtime_aad(vault, device), &bytes)?;
        let runtime = Self::open_existing(config, state_dir, vault, device)?;
        // Commit last: the retained capability is released only once the sealed record opens.
        if !installed.identity.commit_verified_handoff_activation() {
            return Err(CustodyError::Invalid.into());
        }
        Ok(runtime)
    }

    /// Removes only the artifacts this vault owns in its state directory. The bridge store key
    /// is not one of them; the bridge owns its deletion (`BridgeSupervisor::forget_store_key`).
    pub fn cleanup_state_dir(state_dir: &Path) -> Result<(), RuntimeError> {
        for name in [
            "vault.sqlite",
            "vault.sqlite-shm",
            "vault.sqlite-wal",
            STATE_FILE,
            "connector-state.sqlite-shm",
            "connector-state.sqlite-wal",
            "connector-state.sqlite-journal",
        ] {
            remove_if_present(&state_dir.join(name))?;
        }
        for name in ["vault.sqlite.media", "SIMULATED-downloads", "custody"] {
            remove_dir_if_present(&state_dir.join(name))?;
        }
        sync_directory(state_dir)?;
        Ok(())
    }

    pub fn vault_id(&self) -> VaultId {
        self.vault_id
    }

    pub fn device_id(&self) -> DeviceId {
        self.device_id
    }

    /// Keep admission ordered with sync applying the latest accepted owner registration.
    pub(crate) async fn admit_registered_login<T>(
        &self,
        network: &str,
        operation: impl std::future::Future<Output = T>,
    ) -> Option<T> {
        let _work = self.work.lock().await;
        if !lock(&self.gate).open {
            return None;
        }
        if !self.owner_events_supported().await {
            let mut gate = lock(&self.gate);
            gate.open = false;
            gate.paused = true;
            return None;
        }
        let networks = self
            .client
            .registered_network_connector_networks(self.device_id)
            .ok()?;
        if !networks.iter().any(|registered| registered == network) {
            return None;
        }
        Some(operation.await)
    }

    /// How many times startup settlement ran and how many sync passes ran. Diagnostics and tests.
    pub fn run_counters(&self) -> RunCounters {
        *lock(&self.counters)
    }

    /// Accounts the bridge reported for this vault, as last mirrored locally.
    pub async fn accounts(&self) -> Vec<ConnectorAccount> {
        self.mirrored_accounts().unwrap_or_default()
    }

    /// The local account mirror, the inventory revoke works from. A read error is an error.
    fn mirrored_accounts(&self) -> Result<Vec<ConnectorAccount>, RuntimeError> {
        read_accounts(&lock(&self.state), false).map_err(state_error)
    }

    /// The bridge's state for this vault, derived from the last gate pass.
    pub async fn status(&self, bridge: &BridgeSupervisor) -> ConnectorWorkerStatusResponse {
        let gate = lock(&self.gate).clone();
        let state = if !gate.roster_ok || !gate.startup_settled || !bridge.connected() {
            ConnectorStatusState::Unavailable
        } else if !gate.waiting.is_empty() {
            ConnectorStatusState::WaitingForDevices
        } else if gate.paused {
            ConnectorStatusState::Paused
        } else {
            ConnectorStatusState::Ready
        };
        ConnectorWorkerStatusResponse {
            state,
            networks: bridge
                .networks()
                .await
                .into_iter()
                .map(network_descriptor_view)
                .collect(),
            waiting_devices: gate.waiting,
            accounts: self.accounts().await,
        }
    }

    /// Logs out every account through the bridge, deletes the bridge store key, then removes the
    /// vault state. A failed logout stops before any deletion, so the caller can retry.
    pub async fn revoke(&self, bridge: &BridgeSupervisor) -> Result<(), RuntimeError> {
        let _work = self.work.lock().await;
        let session = bridge.revoke_session().await?;
        let budget = *lock(&self.revoke_budget);
        match timeout(budget, self.logout_unconfirmed(bridge, session.as_ref())).await {
            Ok(result) => result?,
            Err(_) => return Err(RuntimeError::Bridge("logout budget exceeded".into())),
        }
        bridge.retire_revoke_session(session.as_ref()).await?;
        Self::cleanup_state_dir(&self.state_dir)
    }

    /// Logs out, one at a time, every account without a persisted confirmation. Each confirmed
    /// logout is recorded before the next one starts, so a retry never repeats it.
    async fn logout_unconfirmed(
        &self,
        bridge: &BridgeSupervisor,
        session: Option<&RevokeSession>,
    ) -> Result<(), RuntimeError> {
        if self.inventory_incomplete.load(Ordering::SeqCst) {
            return Err(RuntimeError::Bridge("account inventory incomplete".into()));
        }
        if session.is_none() && !self.mirrored_accounts()?.is_empty() {
            return Err(RuntimeError::Bridge("bridge unavailable".into()));
        }
        let pending = read_revoke_inventory(&lock(&self.state)).map_err(state_error)?;
        for account in pending {
            let session =
                session.ok_or_else(|| RuntimeError::Bridge("bridge unavailable".into()))?;
            bridge
                .revoke_logout(session, &account.network, &account.account_id)
                .await
                .map_err(|error| RuntimeError::Bridge(error.to_string()))?;
            let connection = lock(&self.state);
            connection
                .execute(
                    "UPDATE accounts SET confirmed = 1 WHERE network = ?1 AND account_id = ?2",
                    params![account.network, account.account_id],
                )
                .map_err(state_error)?;
        }
        if self.inventory_incomplete.load(Ordering::SeqCst)
            || !read_revoke_inventory(&lock(&self.state))
                .map_err(state_error)?
                .is_empty()
        {
            return Err(RuntimeError::Bridge("account inventory incomplete".into()));
        }
        Ok(())
    }

    /// Runs one sync batch per interval until shutdown. Startup settles unfinished send attempts
    /// once, before anything else; the capability gate is evaluated after each batch.
    pub async fn run(self: Arc<Self>, bridge: Arc<BridgeSupervisor>, shutdown: CancellationToken) {
        // Held bridge outcomes are recorded before startup settlement, so a result the bridge
        // already returned is not settled as `unknown`.
        executor::flush_held_results(&*self);
        self.settle_startup();
        let mut ticker = tokio::time::interval(SYNC_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            if shutdown.run_until_cancelled(ticker.tick()).await.is_none() {
                break;
            }
            self.pass(&bridge).await;
            self.send_requests(&bridge).await;
            self.media_pass(bridge.as_ref(), &shutdown).await;
        }
    }

    /// Runs one media pass under the work lock, and only while the gate is open. The pass stops as
    /// soon as `cancel` fires, which is the run's shutdown or a revoke.
    pub(crate) async fn media_pass<S: MediaSource>(&self, source: &S, cancel: &CancellationToken) {
        if cancel.is_cancelled() || !lock(&self.gate).open {
            return;
        }
        let _work = tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            guard = self.work.lock() => guard,
        };
        if cancel.is_cancelled() || !lock(&self.gate).open {
            return;
        }
        if self.media_capacity_blocked.swap(false, Ordering::SeqCst)
            && let Err(error) = self.archive_inactive_media()
        {
            self.media_capacity_blocked.store(true, Ordering::SeqCst);
            tracing::warn!(%error, "connector media custody could not be archived");
        }
        media::media_pass(self, source, cancel, || lock(&self.gate).open).await;
    }

    /// Called under the vault work lock, before any media operation loads rows from the queue.
    fn archive_inactive_media(&self) -> Result<(), RuntimeError> {
        let registered = self
            .client
            .registered_network_connector_networks(self.device_id)?;
        let mut connection = lock(&self.state);
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(state_error)?;
        let Some(network) =
            inactive_media_network(&transaction, &registered).map_err(state_error)?
        else {
            return Ok(());
        };
        let selection =
            "SELECT rowid FROM pending_media WHERE network = ?1 ORDER BY rowid LIMIT ?2";
        transaction
            .execute(
                &format!("INSERT INTO legacy_pending_media SELECT * FROM pending_media WHERE rowid IN ({selection})"),
                params![network, MEDIA_ARCHIVE_BATCH],
            )
            .map_err(state_error)?;
        transaction
            .execute(
                &format!("DELETE FROM pending_media WHERE rowid IN ({selection})"),
                params![network, MEDIA_ARCHIVE_BATCH],
            )
            .map_err(state_error)?;
        transaction.commit().map_err(state_error)
    }

    /// Consumes one injected publish fault, if any. Production never injects one.
    pub(crate) fn take_publish_fault(&self) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        let fault = self
            .publish_faults
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok();
        #[cfg(not(any(test, feature = "test-support")))]
        let fault = false;
        fault
    }

    /// Consumes one injected cleanup fault, if any. Production never injects one.
    pub(crate) fn take_release_fault(&self) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        let fault = self
            .release_faults
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok();
        #[cfg(not(any(test, feature = "test-support")))]
        let fault = false;
        fault
    }

    /// Counts one terminal capture sent to core. A test seam.
    pub(crate) fn note_capture(&self) {
        #[cfg(any(test, feature = "test-support"))]
        self.captures.fetch_add(1, Ordering::SeqCst);
    }

    /// Counts one Available capture sent to core. A test seam.
    pub(crate) fn note_available(&self) {
        #[cfg(any(test, feature = "test-support"))]
        self.available_captures.fetch_add(1, Ordering::SeqCst);
    }

    /// Consumes one injected slot link-state read failure, if any. Production never injects one.
    pub(crate) fn take_link_state_fault(&self) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        let fault = self
            .link_state_faults
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok();
        #[cfg(not(any(test, feature = "test-support")))]
        let fault = false;
        fault
    }

    /// Makes the next `count` slot link-state reads fail. A test seam.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_link_state_faults_for_test(&self, count: usize) {
        self.link_state_faults.store(count, Ordering::SeqCst);
    }

    /// The Available captures this runtime sent to core. A test seam.
    #[cfg(any(test, feature = "test-support"))]
    pub fn available_captures_for_test(&self) -> usize {
        self.available_captures.load(Ordering::SeqCst)
    }

    /// Makes the next `count` cleanup releases fail after their unlink. A test seam.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_release_fault_for_test(&self, count: usize) {
        self.release_faults.store(count, Ordering::SeqCst);
    }

    /// The terminal captures this runtime sent to core. A test seam.
    #[cfg(any(test, feature = "test-support"))]
    pub fn captures_for_test(&self) -> usize {
        self.captures.load(Ordering::SeqCst)
    }

    /// Runs the media pass as the run loop does, with a caller-supplied source and cancel token.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn run_media_pass_for_test<S: MediaSource>(
        &self,
        source: &S,
        cancel: &CancellationToken,
    ) {
        self.media_pass(source, cancel).await;
    }

    /// Consumes the armed crash point when it is `point`. Production never arms one.
    pub(crate) fn take_crash_point(&self, point: CrashPoint) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        let fired = {
            let mut armed = lock(&self.crash_point);
            if *armed == Some(point) {
                *armed = None;
                true
            } else {
                false
            }
        };
        #[cfg(not(any(test, feature = "test-support")))]
        let fired = {
            let _ = point;
            false
        };
        fired
    }

    /// Arms a simulated crash at one recovery boundary of the next pass. A test seam.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_crash_point_for_test(&self, point: Option<CrashPoint>) {
        *lock(&self.crash_point) = point;
    }

    /// The decrypted bytes of a stored attachment, as the connector's own client reads them. A test
    /// seam.
    #[cfg(any(test, feature = "test-support"))]
    pub fn attachment_bytes_for_test(&self, attachment_id: &str) -> Option<Vec<u8>> {
        let id = AttachmentId(Uuid::parse_str(attachment_id).ok()?);
        let file = self.client.open_native_plaintext(id).ok()?;
        std::fs::read(file.path()).ok()
    }

    /// Whether the connector's client still holds the attachment. A test seam.
    #[cfg(any(test, feature = "test-support"))]
    pub fn attachment_exists_for_test(&self, attachment_id: &str) -> bool {
        Uuid::parse_str(attachment_id)
            .ok()
            .is_some_and(|id| self.client.attachment_info(AttachmentId(id)).is_ok())
    }

    /// Whether a slot of a message the connector produced still holds a prepared link. A test seam.
    #[cfg(any(test, feature = "test-support"))]
    pub fn has_network_link_for_test(&self, message: MessageId, slot: u8) -> bool {
        matches!(self.client.network_media_link(message, slot), Ok(Some(_)))
    }

    /// Makes the next `count` publishes fail transiently. A test seam.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_publish_faults_for_test(&self, count: usize) {
        self.publish_faults.store(count, Ordering::SeqCst);
    }

    /// The query plan of the due-row read. A test seam for the queue index.
    #[cfg(any(test, feature = "test-support"))]
    pub fn due_rows_plan_for_test(&self) -> Vec<String> {
        let connection = lock(&self.state);
        let mut statement = connection
            .prepare(&format!("EXPLAIN QUERY PLAN {}", media::DUE_ROWS_SQL))
            .unwrap();
        statement
            .query_map(params!["fetch", 0_i64, 1_i64], |row| {
                row.get::<_, String>(3)
            })
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// Runs the send executor after a pass, under the work lock, and only while the gate is open.
    /// The executor reads the gate again before each permit.
    async fn send_requests(&self, bridge: &BridgeSupervisor) {
        if !lock(&self.gate).open {
            return;
        }
        let _work = self.work.lock().await;
        executor::send_pass(self, bridge, || lock(&self.gate).open).await;
    }

    // No registration happens here. `Client::register_network_connector` refuses the connector's
    // own device (ADR B1), so the enabling desktop registers the networks after `complete`
    // (W5-D-NAT). This runtime never registers itself.
    fn settle_startup(&self) {
        lock(&self.counters).settlements += 1;
        match self.client.pending_network_send_jobs() {
            Ok(jobs) => {
                tracing::info!(
                    pending = jobs.len(),
                    "network send attempts settled at startup"
                );
                lock(&self.gate).startup_settled = true;
            }
            Err(_) => {
                tracing::error!("network send startup settlement failed; bridge stays paused")
            }
        }
    }

    /// The connector's own view of the first attachment of a message it produced. A test seam.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn first_attachment_state_for_test(
        &self,
        conversation: ConversationId,
    ) -> Option<(NetworkAttachmentState, Option<String>)> {
        let page = self
            .client
            .network_messages_page(conversation, None, 10)
            .ok()?;
        let attachment = page.first()?.attachments.first()?;
        Some((attachment.state, attachment.attachment_id.clone()))
    }

    /// Forces the capability gate open or closed. A test seam; production sets it in `pass`.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn set_gate_open_for_test(&self, open: bool) {
        lock(&self.gate).open = open;
    }

    /// Runs one settle, pass and send round without the run loop. A test seam; production uses `run`.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub async fn sync_once(&self, bridge: &BridgeSupervisor) {
        self.settle_startup();
        self.pass(bridge).await;
        self.send_requests(bridge).await;
    }

    async fn pass(&self, bridge: &BridgeSupervisor) {
        let _work = self.work.lock().await;
        let roster = self.roster().await;
        if roster.is_err() {
            self.reset_capabilities();
        }
        // Only an affirmative full-write answer opens the gate. An empty outbox is not evidence.
        let writable = self.write_access().await;
        let sync_paused = match self.sync_batch().await {
            Ok(()) => false,
            Err(BatchError::Refused) => {
                tracing::warn!("server refused connector writes; bridge paused");
                true
            }
            Err(BatchError::Failed(error)) => {
                tracing::warn!(error = %error, "connector sync batch failed; bridge paused");
                true
            }
        };
        let owner_events = self.owner_events_supported().await;
        let gate_paused = self.gate_update(roster.as_deref().ok());
        let registered = self
            .client
            .registered_network_connector_networks(self.device_id)
            .is_ok_and(|networks| !networks.is_empty());
        let paused = gate_paused || !registered || !owner_events || !writable || sync_paused;
        lock(&self.counters).passes += 1;
        let open = {
            let mut gate = lock(&self.gate);
            gate.paused = paused;
            gate.open = !paused && gate.roster_ok && gate.startup_settled;
            gate.open
        };
        if open {
            self.publish_accounts();
        }
        // The desired pause is written every pass. Nothing is cached here: the supervisor keeps
        // the pause and re-applies it after a reconnect.
        if let Err(error) = bridge.set_paused(paused).await {
            tracing::warn!(error = %error, "bridge pause update failed");
        }
    }

    /// Reads the server's write access for this device. Anything other than an affirmative
    /// full-write answer, including a failed read, reads as no write access.
    async fn write_access(&self) -> bool {
        let response = self
            .transport
            .client()
            .get(format!(
                "{}{}",
                self.transport.origin(),
                routes::DEVICE_ACCOUNT_ACCESS
            ))
            .bearer_auth(self.credential.as_str())
            .send()
            .await;
        let Ok(response) = response else {
            return false;
        };
        matches!(
            read_bounded_json::<AccountAccessResponse>(response).await,
            Ok(AccountAccessResponse {
                access: AccountAccessLevel::ReadWrite,
                ..
            })
        )
    }

    /// Require this credential's server to enforce owner-only event markers.
    async fn owner_events_supported(&self) -> bool {
        let response = self
            .transport
            .client()
            .get(format!("{}/v1/vault", self.transport.origin()))
            .bearer_auth(self.credential.as_str())
            .send()
            .await;
        let Ok(response) = response else {
            return false;
        };
        matches!(
            read_bounded_json::<OwnerEventsResponse>(response).await,
            Ok(header) if header.vault_id == self.vault_id.0
                && header.device_id == self.device_id.0
                && header.owner_only_events
        )
    }
    /// Records the roster view and returns whether the bridge must stay paused. A failed roster
    /// read, a failed capability read, or an unsettled startup all keep it paused (B4).
    fn gate_update(&self, roster: Option<&[RosterDevice]>) -> bool {
        let (roster_ok, waiting, capable) = match roster {
            None => (false, Vec::new(), false),
            Some(devices) => {
                let live: Vec<DeviceId> = devices
                    .iter()
                    .filter(|device| !device.revoked)
                    .map(|device| DeviceId(device.device_id))
                    .collect();
                match self.client.network_capability_status(&live) {
                    Ok(status) => {
                        let waiting = status
                            .waiting_devices
                            .iter()
                            .map(|id| ConnectorWaitingDevice {
                                id: id.0,
                                name: devices
                                    .iter()
                                    .find(|device| device.device_id == id.0)
                                    .and_then(|device| device.name.clone())
                                    .unwrap_or_default(),
                            })
                            .collect();
                        (true, waiting, status.is_ready())
                    }
                    Err(_) => (true, Vec::new(), false),
                }
            }
        };
        let mut gate = lock(&self.gate);
        gate.roster_ok = roster_ok;
        gate.waiting = waiting;
        !capable || !gate.startup_settled
    }

    async fn roster(&self) -> Result<Vec<RosterDevice>, RuntimeError> {
        let response = self
            .transport
            .client()
            .get(format!("{}/v1/devices", self.transport.origin()))
            .bearer_auth(self.credential.as_str())
            .send()
            .await
            .map_err(|_| RuntimeError::Transport("roster".into()))?;
        let roster: RosterResponse = read_bounded_json(response).await?;
        Ok(roster.devices)
    }

    pub(crate) fn reset_capabilities(&self) {
        let mut capabilities = lock(&self.capabilities);
        capabilities.state = WorkerCapabilityState::default();
        capabilities.generation = capabilities.generation.wrapping_add(1);
    }

    pub(crate) async fn negotiate_capabilities(&self) -> Result<bool, RetentionError> {
        let (mut state, generation) = {
            let capabilities = lock(&self.capabilities);
            (capabilities.state, capabilities.generation)
        };
        let result = worker_retention::negotiate_if_needed(
            &self.transport,
            &self.client,
            self.credential.as_str(),
            &mut state,
        )
        .await;
        match result {
            Ok(enabled) => {
                let mut capabilities = lock(&self.capabilities);
                if capabilities.generation == generation {
                    capabilities.state = state;
                }
                Ok(enabled)
            }
            Err(error) => {
                self.reset_capabilities();
                Err(error)
            }
        }
    }

    async fn sync_batch(&self) -> Result<(), BatchError> {
        let result = self.sync_batch_inner().await;
        if result.is_err() {
            self.reset_capabilities();
        }
        result
    }

    async fn sync_batch_inner(&self) -> Result<(), BatchError> {
        self.ensure_key_profile()
            .await
            .map_err(BatchError::Failed)?;
        let retention = self.negotiate_capabilities().await.map_err(|error| {
            BatchError::Failed(RuntimeError::Transport(match error {
                RetentionError::Transport => "retention negotiation".into(),
                RetentionError::Core => "retention client state".into(),
            }))
        })?;
        peppy_gateway_simulator::sync_http_with_transport_report(
            &self.client,
            &self.transport,
            self.credential.as_str(),
        )
        .await
        .map_err(classify_simulator_error)?;
        peppy_gateway_simulator::upload_pending_worker_batch_with_transport_retention(
            &self.client,
            &self.transport,
            self.credential.as_str(),
            retention,
        )
        .await
        .map_err(classify_simulator_error)?;
        Ok(())
    }

    /// Checks the server's vault header against the local key profile before any sync.
    async fn ensure_key_profile(&self) -> Result<(), RuntimeError> {
        let response = self
            .transport
            .client()
            .get(format!("{}/v1/vault", self.transport.origin()))
            .bearer_auth(self.credential.as_str())
            .send()
            .await
            .map_err(|_| RuntimeError::Transport("vault".into()))?;
        let header: VaultResponse = read_bounded_json(response).await?;
        let profile = self.client.active_key_profile()?;
        let fingerprint = profile
            .fingerprint()
            .map_err(|_| RuntimeError::Transport("key profile".into()))?;
        let matches = header.vault_id == self.vault_id.0
            && header.device_id == self.device_id.0
            && header.key_epoch == profile.key_epoch as u64
            && header.profile_fingerprint == fingerprint;
        if matches {
            Ok(())
        } else {
            Err(RuntimeError::Transport("key profile mismatch".into()))
        }
    }

    /// Overrides the revoke logout budget. A test seam; production keeps the default.
    #[doc(hidden)]
    pub fn set_revoke_budget(&self, budget: Duration) {
        *lock(&self.revoke_budget) = budget;
    }

    /// Lowers or raises the `pending_media` row cap. A test seam; production keeps the default.
    #[doc(hidden)]
    pub fn set_pending_media_limit(&self, limit: usize) {
        self.media_limit.store(limit, Ordering::SeqCst);
    }

    /// Stores accepted refs, settles overflow, then advances the cursor. Each step is replay-safe.
    fn acknowledge(&self, seq: u64, media: &[PendingMedia]) -> Disposition {
        let Ok(seq) = i64::try_from(seq) else {
            tracing::error!("bridge sequence out of range; event held");
            return Disposition::Hold;
        };
        let limit = self.media_limit.load(Ordering::SeqCst);
        let mut open = Vec::new();
        for item in media {
            match self
                .client
                .network_media_slot_pending(item.message_id, item.slot)
            {
                Ok(true) => open.push(item.clone()),
                Ok(false) => {}
                Err(_) => return Disposition::Hold,
            }
        }
        let overflow = match write_event(&mut lock(&self.state), seq, &open, limit, now_ms()) {
            Ok(overflow) => overflow,
            Err(error) => {
                tracing::error!(error = %error, "connector state write failed; event held");
                return Disposition::Hold;
            }
        };
        if !overflow.is_empty() && !self.settle_media_overflow(&overflow) {
            return Disposition::Hold;
        }
        if let Err(error) = write_cursor(&mut lock(&self.state), seq) {
            tracing::error!(error = %error, "connector cursor write failed; event held");
            return Disposition::Hold;
        }
        lock(&self.counters).media_refs_dropped += overflow.len() as u64;
        Disposition::Ack
    }

    fn settle_media_overflow(&self, overflow: &[PendingMedia]) -> bool {
        let Ok(registered) = self
            .client
            .registered_network_connector_networks(self.device_id)
        else {
            return false;
        };
        match inactive_media_network(&lock(&self.state), &registered) {
            Ok(None) => {}
            Ok(Some(_)) => {
                self.media_capacity_blocked.store(true, Ordering::SeqCst);
                return false;
            }
            Err(_) => return false,
        }
        for item in overflow {
            if self.take_publish_fault()
                || self
                    .client
                    .capture_network_media_overflow_for_registration(
                        item.message_id,
                        item.slot,
                        &registered,
                    )
                    .is_err()
            {
                tracing::warn!("overflow settlement failed; event held");
                return false;
            }
        }
        true
    }

    fn remember_account(&self, state: &AccountState, published: bool) {
        let account = ConnectorAccount {
            network: state.network.clone(),
            account_id: state.account_id.clone(),
            display_name: state.display_name.clone().unwrap_or_default(),
            state: state.state,
        };
        let mut state = lock(&self.state);
        if let Err(error) = write_account(&mut state, &account, published) {
            self.inventory_incomplete.store(true, Ordering::SeqCst);
            if let Err(marker_error) = mark_account_inventory_incomplete(&state) {
                tracing::error!(error = %marker_error, "account inventory marker write failed");
            }
            tracing::error!(error = %error, "account mirror write failed");
        }
    }

    /// Publishes every mirrored account state that has not been accepted yet. A state is marked
    /// published only when its exact body was accepted, so a newer state is never marked by an
    /// older publish.
    fn publish_accounts(&self) {
        let pending = match read_unpublished(&lock(&self.state)) {
            Ok(pending) => pending,
            Err(error) => {
                tracing::error!(error = %error, "reading unpublished account states failed");
                return;
            }
        };
        for (body, account) in pending {
            let state = AccountState {
                network: account.network.clone(),
                account_id: account.account_id.clone(),
                state: account.state,
                display_name: Some(account.display_name.clone()),
            };
            match inbound::apply_account_state(&self.client, &state, now_ms()) {
                Ok(_) => {
                    if let Err(error) = mark_published(&lock(&self.state), &account, &body) {
                        tracing::error!(error = %error, "marking an account state published failed");
                    }
                }
                Err(InboundError::Rejected(code)) => {
                    tracing::warn!(code, "account state still unpublished; retried next pass");
                }
                Err(InboundError::Core(_)) => {
                    tracing::error!("account state publish failed; retried next pass");
                }
            }
        }
    }
}

impl InboundSink for VaultRuntime {
    fn acked_through(&self) -> Option<u64> {
        lock(&self.state)
            .query_row("SELECT acked_through FROM cursor WHERE id = 1", [], |row| {
                row.get::<_, i64>(0)
            })
            .optional()
            .ok()
            .flatten()
            .and_then(|seq| u64::try_from(seq).ok())
    }

    fn event(&self, event: &Event) -> Disposition {
        if !lock(&self.gate).open {
            return Disposition::Hold;
        }
        let decoded = inbound::decode_event(event);
        if let Ok(inbound::Decoded::Message { media, .. }) = &decoded {
            let Ok(seq) = i64::try_from(event.seq) else {
                return Disposition::Hold;
            };
            if let Err(error) = stamp_media_event(&lock(&self.state), seq, media, now_ms()) {
                tracing::error!(error = %error, "connector media stamp failed; event held");
                return Disposition::Hold;
            }
        }
        match decoded.and_then(|decoded| inbound::apply_decoded(&self.client, decoded)) {
            Ok(outcome) => self.acknowledge(event.seq, &outcome.media),
            // Not poison: the connector's own registration has not reached its journal yet, so the
            // produce path refuses. Acknowledging would drop the event for good; hold it instead.
            Err(InboundError::Rejected("network connector")) => {
                tracing::warn!(
                    seq = event.seq,
                    "connector registration not yet synced; event held"
                );
                Disposition::Hold
            }
            Err(InboundError::Rejected(code)) => {
                tracing::warn!(code, seq = event.seq, "bridge event rejected; acknowledged");
                self.acknowledge(event.seq, &[])
            }
            Err(InboundError::Core(_)) => Disposition::Hold,
        }
    }

    fn account(&self, state: &AccountState) {
        // The latest state is always mirrored. It is published now when the produce path accepts
        // it, and otherwise on a later pass (for example once the registration has synced).
        if !lock(&self.gate).open {
            self.remember_account(state, false);
            return;
        }
        let published = match inbound::apply_account_state(&self.client, state, now_ms()) {
            Ok(_) => true,
            Err(InboundError::Rejected(code)) => {
                tracing::warn!(code, "account state not published yet");
                false
            }
            Err(InboundError::Core(_)) => {
                tracing::error!("account state write failed");
                false
            }
        };
        self.remember_account(state, published);
    }
}

fn classify_simulator_error(error: SimulatorError) -> BatchError {
    match error {
        SimulatorError::Rejected(_) => BatchError::Refused,
        other => BatchError::Failed(RuntimeError::Transport(other.to_string())),
    }
}

/// The worker's view of one bridge network. `service.rs` reports networks through this too.
pub(crate) fn network_descriptor_view(
    descriptor: NetworkDescriptor,
) -> ConnectorWorkerNetworkDescriptor {
    ConnectorWorkerNetworkDescriptor {
        id: descriptor.id,
        name: descriptor.name,
        login_flows: descriptor
            .login_flows
            .into_iter()
            .map(|flow| ConnectorWorkerLoginFlow {
                id: flow.id,
                label: flow.label,
                kind: match flow.kind {
                    LoginFlowKind::Qr => ConnectorWorkerLoginFlowKind::Qr,
                    LoginFlowKind::Code => ConnectorWorkerLoginFlowKind::Code,
                    LoginFlowKind::Input => ConnectorWorkerLoginFlowKind::Input,
                },
            })
            .collect(),
        send_supported: descriptor.send_supported,
    }
}

#[derive(Deserialize)]
struct OwnerEventsResponse {
    vault_id: Uuid,
    device_id: Uuid,
    #[serde(default)]
    owner_only_events: bool,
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
        return Err(RuntimeError::Transport("status".into()));
    }
    let mut bytes = Vec::new();
    let mut response = response;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| RuntimeError::Transport("body".into()))?
    {
        let next = bytes
            .len()
            .checked_add(chunk.len())
            .ok_or_else(|| RuntimeError::Transport("body".into()))?;
        if next > MAX_CONTROL_RESPONSE_BYTES {
            return Err(RuntimeError::Transport("body".into()));
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| RuntimeError::Transport("body".into()))
}

/// Opens the connector-local database, SQLCipher-keyed with the connector state key. The file is
/// checked before the key is applied (see `prepare_state_file`).
fn open_state(path: &Path, key: &[u8; 32]) -> Result<Connection, RuntimeError> {
    prepare_state_file(path)?;
    // SQLITE_OPEN_NOFOLLOW is not used: the bundled SQLite refuses to open a regular file with
    // it set. The owner-only parent directory (checked above) is what closes the swap window.
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(state_error)?;
    connection
        .execute_batch(&format!("PRAGMA key = \"x'{}'\";", hex(key)))
        .map_err(state_error)?;
    connection
        .execute_batch(STATE_SCHEMA)
        .map_err(state_error)?;
    connection
        .execute_batch(
            "BEGIN IMMEDIATE;
         CREATE TABLE IF NOT EXISTS media_state_migrations (id INTEGER PRIMARY KEY);
         CREATE TABLE IF NOT EXISTS legacy_pending_media AS SELECT * FROM pending_media WHERE 0;
         INSERT INTO legacy_pending_media SELECT * FROM pending_media
           WHERE NOT EXISTS (SELECT 1 FROM media_state_migrations WHERE id=1);
         DELETE FROM pending_media
           WHERE NOT EXISTS (SELECT 1 FROM media_state_migrations WHERE id=1);
         INSERT OR IGNORE INTO media_state_migrations(id) VALUES(1);
         COMMIT;",
        )
        .map_err(state_error)?;
    Ok(connection)
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The SQLCipher key of the connector-local state: HKDF-SHA256 (RFC 5869, zero salt, one block)
/// of the vault database key, with info `peppy.connector.state.v1`.
#[doc(hidden)]
pub fn connector_state_key(database_key: &[u8]) -> Zeroizing<[u8; 32]> {
    let hkdf = Hkdf::<Sha256>::new(None, database_key);
    let mut okm = Zeroizing::new([0_u8; 32]);
    hkdf.expand(STATE_KEY_INFO, okm.as_mut_slice())
        .expect("32 bytes is a valid HKDF-SHA256 output length");
    okm
}

/// Makes the state file private before it is opened. A new file is created owner-only without
/// following a link. An existing file must be a regular file owned by this process, with one
/// link and mode 0600, checked on the path and again on the opened descriptor.
fn prepare_state_file(path: &Path) -> io::Result<()> {
    let refused = || {
        io::Error::new(
            ErrorKind::PermissionDenied,
            "connector state is not in a private directory and file",
        )
    };
    let owner = process_uid();
    let parent = path.parent().ok_or_else(refused)?;
    // The vault directory must be ours and not a link. An owned directory that other users can
    // read is tightened to owner-only before use; the enrollment path creates it with the default
    // mode.
    let directory = fs::symlink_metadata(parent)?;
    if !directory.file_type().is_dir() || directory.uid() != owner {
        return Err(refused());
    }
    if directory.mode() & 0o777 != 0o700 {
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
    }
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
    {
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    if !fs::symlink_metadata(path)?.file_type().is_file() {
        return Err(refused());
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let metadata = file.metadata()?;
    let private = metadata.file_type().is_file()
        && metadata.uid() == owner
        && metadata.nlink() == 1
        && metadata.mode() & 0o777 == 0o600;
    if private { Ok(()) } else { Err(refused()) }
}

/// The effective UID of this process; the state directory and file must belong to it.
fn process_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}
fn state_error(_: rusqlite::Error) -> RuntimeError {
    RuntimeError::Io(io::Error::other("connector state database"))
}

/// Whether an attachment is queued for download: not imported, sent within the last seven days,
/// and no larger than the media cap. Other attachments keep their core state and are not queued.
fn media_is_queued(item: &PendingMedia, now: i64) -> bool {
    !item.imported && item.sent_at_ms >= now - MEDIA_MAX_AGE_MS && item.byte_size <= MEDIA_MAX_BYTES
}

/// Seek to each distinct network via the queue index; stop at the first one outside the grant.
fn inactive_media_network(
    connection: &Connection,
    registered: &[String],
) -> Result<Option<String>, rusqlite::Error> {
    let mut next = connection
        .query_row(
            "SELECT network FROM pending_media ORDER BY network LIMIT 1",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    let mut seek = connection
        .prepare("SELECT network FROM pending_media WHERE network > ?1 ORDER BY network LIMIT 1")?;
    while let Some(network) = next {
        if !registered.contains(&network) {
            return Ok(Some(network));
        }
        next = seek.query_row([network], |row| row.get(0)).optional()?;
    }
    Ok(None)
}

fn stamp_media_event(
    connection: &Connection,
    seq: i64,
    media: &[PendingMedia],
    now: i64,
) -> Result<(), rusqlite::Error> {
    if media.iter().any(|item| media_is_queued(item, now)) {
        connection.execute(
            "INSERT OR IGNORE INTO media_overflow_events (seq, evaluated_at_ms) VALUES (?1, ?2)",
            params![seq, now],
        )?;
    }
    Ok(())
}

fn write_event(
    connection: &mut Connection,
    seq: i64,
    media: &[PendingMedia],
    limit: usize,
    now: i64,
) -> Result<Vec<PendingMedia>, rusqlite::Error> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let evaluated_at = transaction
        .query_row(
            "SELECT evaluated_at_ms FROM media_overflow_events WHERE seq = ?1",
            [seq],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
        .unwrap_or(now);
    let queued: Vec<&PendingMedia> = media
        .iter()
        .filter(|item| media_is_queued(item, evaluated_at))
        .collect();
    let mut count = if queued.is_empty() {
        0
    } else {
        usize::try_from(
            transaction.query_row("SELECT COUNT(*) FROM pending_media", [], |row| {
                row.get::<_, i64>(0)
            })?,
        )
        .unwrap_or(usize::MAX)
    };
    let mut overflow = Vec::new();
    for item in queued {
        let message = item.message_id.0.to_string();
        let stored: bool = transaction.query_row(
            "SELECT EXISTS (SELECT 1 FROM pending_media WHERE message_id = ?1 AND slot = ?2)",
            params![message, item.slot],
            |row| row.get(0),
        )?;
        if !stored {
            if count >= limit {
                overflow.push(item.clone());
                continue;
            }
            count += 1;
        }
        // A redelivered event must not reset a row that already has progress.
        transaction.execute(
            "INSERT OR IGNORE INTO pending_media (message_id, slot, media_ref, network, account_id,
                media_type, name, byte_size, received_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                message,
                item.slot,
                item.media_ref,
                item.network,
                item.account_id,
                item.media_type,
                item.name,
                i64::try_from(item.byte_size).unwrap_or(i64::MAX),
                now,
            ],
        )?;
    }
    transaction.commit()?;
    Ok(overflow)
}

fn write_cursor(connection: &mut Connection, seq: i64) -> Result<(), rusqlite::Error> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    transaction.execute(
        "INSERT INTO cursor (id, acked_through) VALUES (1, ?1)
         ON CONFLICT (id) DO UPDATE SET acked_through = MAX(acked_through, excluded.acked_through)",
        params![seq],
    )?;
    transaction.execute("DELETE FROM media_overflow_events WHERE seq = ?1", [seq])?;
    transaction.commit()?;
    Ok(())
}

fn write_account(
    connection: &mut Connection,
    account: &ConnectorAccount,
    published: bool,
) -> Result<(), String> {
    let body = serde_json::to_string(account).map_err(|error| error.to_string())?;
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|error| error.to_string())?;
    let known: bool = transaction
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM accounts WHERE network = ?1 AND account_id = ?2)",
            params![account.network, account.account_id],
            |row| row.get(0),
        )
        .map_err(|error| error.to_string())?;
    if !known {
        let count: i64 = transaction
            .query_row("SELECT COUNT(*) FROM accounts", [], |row| row.get(0))
            .map_err(|error| error.to_string())?;
        if count >= MAX_MIRRORED_ACCOUNTS {
            mark_account_inventory_incomplete(&transaction).map_err(|error| error.to_string())?;
            transaction.commit().map_err(|error| error.to_string())?;
            return Err("account mirror is full".into());
        }
    }
    // A confirmation is kept while the account stays logged out; any other state clears it.
    let logged_out = account.state == ConnectorAccountState::LoggedOut;
    transaction
        .execute(
            "INSERT INTO accounts (network, account_id, body, published) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (network, account_id) DO UPDATE SET
                body = excluded.body,
                published = excluded.published,
                confirmed = CASE WHEN ?5 THEN accounts.confirmed ELSE 0 END",
            params![
                account.network,
                account.account_id,
                body,
                i64::from(published),
                logged_out
            ],
        )
        .map_err(|error| error.to_string())?;
    transaction.commit().map_err(|error| error.to_string())
}

fn mark_account_inventory_incomplete(connection: &Connection) -> Result<(), rusqlite::Error> {
    connection.execute(
        "INSERT OR IGNORE INTO account_inventory_incomplete (id) VALUES (1)",
        [],
    )?;
    Ok(())
}
/// Unpublished account states, as `(stored body, account)`, in a stable order.
fn read_unpublished(
    connection: &Connection,
) -> Result<Vec<(String, ConnectorAccount)>, rusqlite::Error> {
    let mut statement = connection
        .prepare("SELECT body FROM accounts WHERE published = 0 ORDER BY network, account_id")?;
    let bodies = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(bodies
        .into_iter()
        .filter_map(|body| {
            let account = serde_json::from_str(&body).ok()?;
            Some((body, account))
        })
        .collect())
}

/// Marks one account state published, only if the stored body is still the one that was accepted.
fn mark_published(
    connection: &Connection,
    account: &ConnectorAccount,
    body: &str,
) -> Result<(), rusqlite::Error> {
    connection.execute(
        "UPDATE accounts SET published = 1 WHERE network = ?1 AND account_id = ?2 AND body = ?3",
        params![account.network, account.account_id, body],
    )?;
    Ok(())
}

impl executor::ResultStore for VaultRuntime {
    fn client(&self) -> &Client {
        &self.client
    }

    fn hold(&self, held: &executor::HeldResult) -> bool {
        match write_pending_result(&lock(&self.state), held) {
            Ok(()) => true,
            Err(error) => {
                tracing::error!(error = %error, "holding a network send outcome failed");
                false
            }
        }
    }

    fn held(&self) -> Vec<executor::HeldResult> {
        read_pending_results(&lock(&self.state)).unwrap_or_else(|error| {
            tracing::error!(error = %error, "reading held network send outcomes failed");
            Vec::new()
        })
    }

    fn release(&self, request_id: &str) {
        if let Err(error) = lock(&self.state).execute(
            "DELETE FROM pending_results WHERE request_id = ?1",
            params![request_id],
        ) {
            tracing::error!(error = %error, "releasing a held network send outcome failed");
        }
    }
}

fn outcome_code(outcome: NetworkSendOutcome) -> &'static str {
    match outcome {
        NetworkSendOutcome::Sent => "sent",
        NetworkSendOutcome::Failed => "failed",
        NetworkSendOutcome::Unknown => "unknown",
        NetworkSendOutcome::NotSent => "not_sent",
    }
}

fn outcome_from_code(code: &str) -> Option<NetworkSendOutcome> {
    Some(match code {
        "sent" => NetworkSendOutcome::Sent,
        "failed" => NetworkSendOutcome::Failed,
        "unknown" => NetworkSendOutcome::Unknown,
        "not_sent" => NetworkSendOutcome::NotSent,
        _ => return None,
    })
}

fn write_pending_result(
    connection: &Connection,
    held: &executor::HeldResult,
) -> Result<(), rusqlite::Error> {
    connection.execute(
        "INSERT OR REPLACE INTO pending_results (request_id, outcome, remote_id) VALUES (?1, ?2, ?3)",
        params![
            held.request_id,
            outcome_code(held.outcome),
            held.remote_id
        ],
    )?;
    Ok(())
}

/// Held bridge outcomes in a stable order. A row with an unknown outcome code is skipped.
fn read_pending_results(
    connection: &Connection,
) -> Result<Vec<executor::HeldResult>, rusqlite::Error> {
    let mut statement = connection.prepare(
        "SELECT request_id, outcome, remote_id FROM pending_results ORDER BY request_id",
    )?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(request_id, code, remote_id)| {
            Some(executor::HeldResult {
                request_id,
                outcome: outcome_from_code(&code)?,
                remote_id,
            })
        })
        .collect())
}

/// Mirrored accounts in a stable order. With `unconfirmed_only`, accounts whose logout is already
/// confirmed are left out.
fn read_accounts(
    connection: &Connection,
    unconfirmed_only: bool,
) -> Result<Vec<ConnectorAccount>, rusqlite::Error> {
    let mut statement = connection.prepare(
        "SELECT network, account_id, body, confirmed FROM accounts ORDER BY network, account_id",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, bool>(3)?,
        ))
    })?;
    let mut accounts = Vec::new();
    for row in rows {
        let (network, account_id, body, confirmed) = row?;
        let account: ConnectorAccount =
            serde_json::from_str(&body).map_err(|_| rusqlite::Error::InvalidQuery)?;
        if network.is_empty()
            || account_id.is_empty()
            || account.network != network
            || account.account_id != account_id
        {
            return Err(rusqlite::Error::InvalidQuery);
        }
        if !unconfirmed_only || !confirmed {
            accounts.push(account);
        }
    }
    Ok(accounts)
}

fn read_revoke_inventory(
    connection: &Connection,
) -> Result<Vec<ConnectorAccount>, rusqlite::Error> {
    let incomplete: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM account_inventory_incomplete) OR (SELECT COUNT(*) FROM accounts) >= ?1",
        [MAX_MIRRORED_ACCOUNTS],
        |row| row.get(0),
    )?;
    if incomplete {
        return Err(rusqlite::Error::InvalidQuery);
    }
    read_accounts(connection, true)
}
pub(crate) fn lock<T>(mutex: &StdMutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
        .unwrap_or(0)
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn remove_dir_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn sync_directory(path: &Path) -> io::Result<()> {
    match fs::File::open(path) {
        Ok(directory) => directory.sync_all(),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn runtime_aad(vault_id: VaultId, device_id: DeviceId) -> Vec<u8> {
    format!("peppy-connector-runtime-v1:{}:{}", vault_id.0, device_id.0).into_bytes()
}

#[cfg(test)]
mod media_upgrade_tests {
    use super::*;

    #[test]
    fn legacy_media_is_quarantined_once_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        let key = [3; 32];
        prepare_state_file(&path).unwrap();
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(&format!("PRAGMA key = \"x'{}'\";", hex(&key)))
            .unwrap();
        connection.execute_batch(STATE_SCHEMA).unwrap();
        connection.execute_batch(
            "INSERT INTO pending_media(message_id,slot,media_ref,network,account_id,media_type,name,byte_size,state,attachment_id,attempts,received_at_ms)
             VALUES('old',0,'opaque','net','acct','image/png','name',42,'upload','attachment',3,123);
             INSERT INTO pending_media(message_id,slot,media_ref,network,account_id,media_type,name,byte_size,received_at_ms)
             VALUES('fetch',0,'opaque-fetch','net','acct','image/png','name',9,122);"
        ).unwrap();
        drop(connection);
        let connection = open_state(&path, &key).unwrap();
        assert_eq!(
            connection
                .query_row("SELECT count(*) FROM pending_media", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        let row: (String, String, String, i64) = connection.query_row(
            "SELECT media_ref,state,attachment_id,attempts FROM legacy_pending_media WHERE message_id='old'",
            [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        ).unwrap();
        assert_eq!(
            row,
            ("opaque".into(), "upload".into(), "attachment".into(), 3)
        );
        connection.execute_batch(
            "INSERT INTO pending_media(message_id,slot,media_ref,network,account_id,media_type,name,byte_size,received_at_ms)
             VALUES('new',0,'fresh','net','acct','image/png','name',1,124);"
        ).unwrap();
        drop(connection);
        let connection = open_state(&path, &key).unwrap();
        assert_eq!(
            connection
                .query_row(
                    "SELECT count(*) FROM pending_media WHERE message_id='new'",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            1
        );
        assert_eq!(
            connection
                .query_row("SELECT count(*) FROM legacy_pending_media", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            2
        );
        assert_eq!(
            connection
                .query_row(
                    "SELECT media_ref FROM legacy_pending_media WHERE message_id='fetch'",
                    [],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "opaque-fetch"
        );
    }
}
