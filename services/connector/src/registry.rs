//! The worker's single durable vault binding. One connector worker serves one vault (v1): the
//! first completed enrollment binds it, and a second vault is refused with `InUse` until the bound
//! one is revoked. Mirrors `services/mcp/src/registry.rs` minus grants, webhooks and multi-vault
//! state.
//!
//! Eligibility and installation run under one lock: `complete` and `revoke` take the enrollment
//! manager and the registry state together, so a losing install is never left behind.

use std::{
    fs::{self, File, OpenOptions},
    io,
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Arc,
};

use peppy_domain::{DeviceId, VaultId};
use peppy_hosted_api::connectors::ConnectorWorkerCompleteRequest;
use peppy_worker_custody::{Custody, CustodyError};
use serde::{Deserialize, Serialize};
use tokio::{sync::Mutex, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    bridge::{BridgeSupervisor, InboundSink},
    config::WorkerConfig,
    enrollment::{EnrollmentError, EnrollmentManager},
    runtime::{RuntimeError, VaultRuntime},
};

const REGISTRY_RECORD: &str = "binding";
const REGISTRY_AAD: &[u8] = b"peppy-connector-binding-v1";

/// Process-lifetime ownership of the worker state directory. Acquire it before any local state is
/// opened or the private listener binds.
pub struct StateLock {
    _file: File,
}

impl StateLock {
    pub fn acquire(state_dir: &Path) -> io::Result<Self> {
        fs::create_dir_all(state_dir)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(state_dir.join("worker.lock"))?;
        // SAFETY: flock operates only on this valid, open file descriptor.
        let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if result == 0 {
            Ok(Self { _file: file })
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct BoundRecord {
    vault_id: Uuid,
    device_id: Uuid,
    /// Set before revoke starts, so a crash mid-cleanup is finished at the next open or start.
    #[serde(default)]
    cleanup_pending: bool,
    /// Set once the vault's sealed record is durable. An unsealed binding is a crash mid-install.
    #[serde(default)]
    sealed: bool,
}

/// A pair the worker refuses to bind again. Its tombstone is durable, so a completion for the same
/// vault and device stays refused across restarts.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct RevokedFence {
    vault_id: Uuid,
    device_id: Uuid,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RegistryRecord {
    #[serde(default)]
    binding: Option<BoundRecord>,
    #[serde(default)]
    revoked_fences: Vec<RevokedFence>,
}

pub struct ConnectorRegistry {
    config: WorkerConfig,
    custody: Custody,
    bridge: Arc<BridgeSupervisor>,
    state: Mutex<RegistryState>,
}

struct RegistryState {
    record: RegistryRecord,
    bound: Option<Arc<VaultRuntime>>,
    /// Set by `start`; `None` before start and after shutdown, so nothing spawns.
    stop: Option<CancellationToken>,
    run: Option<RunTask>,
}

struct RunTask {
    stop: CancellationToken,
    handle: JoinHandle<()>,
}

impl ConnectorRegistry {
    /// Reopens the bound vault from its sealed record. A revoke whose local deletion already ran
    /// (the vault database is gone) is finished here: its fence is recorded and the binding
    /// cleared, so the worker starts. Any other bound vault that cannot reopen fails the open,
    /// because starting without a binding would let a second vault be enrolled beside it.
    pub fn open(config: WorkerConfig, bridge: Arc<BridgeSupervisor>) -> Result<Self, RuntimeError> {
        let custody = open_custody(&config)?;
        let mut record = match custody
            .load(REGISTRY_RECORD, REGISTRY_AAD)
            .map_err(RuntimeError::Custody)?
        {
            Some(bytes) => serde_json::from_slice(&bytes)
                .map_err(|_| RuntimeError::Custody(CustodyError::Invalid))?,
            None => RegistryRecord::default(),
        };
        let bound = match record.binding {
            Some(binding) if !binding.sealed => {
                // The binding is written before the vault is sealed. A crash in between leaves an
                // unsealed binding, and no runtime ever ran for it. Its local state is kept, so a
                // later revoke still cleans it; only the binding is cleared and the pair fenced.
                fence_and_unbind(&mut record, binding);
                persist(&custody, &record)?;
                None
            }
            Some(binding)
                if binding.cleanup_pending
                    && !vault_state_dir(&config.state_dir, binding.vault_id)
                        .join("vault.sqlite")
                        .exists() =>
            {
                // Local deletion is the last step of revoke, after every logout and the key
                // removal, so only the registry commit is missing.
                VaultRuntime::cleanup_state_dir(&vault_state_dir(
                    &config.state_dir,
                    binding.vault_id,
                ))?;
                fence_and_unbind(&mut record, binding);
                persist(&custody, &record)?;
                None
            }
            Some(binding) => Some(Arc::new(VaultRuntime::open_existing(
                &config,
                vault_state_dir(&config.state_dir, binding.vault_id),
                VaultId(binding.vault_id),
                DeviceId(binding.device_id),
            )?)),
            None => None,
        };
        Ok(Self {
            config,
            custody,
            bridge,
            state: Mutex::new(RegistryState {
                record,
                bound,
                stop: None,
                run: None,
            }),
        })
    }

    /// Starts the bound runtime's sync loop and binds it to the bridge. A binding left mid-revoke
    /// is revoked first and is never started.
    pub async fn start(&self, shutdown: CancellationToken) {
        let mut state = self.state.lock().await;
        if state.stop.is_some() {
            return;
        }
        state.stop = Some(shutdown);
        if let Some(binding) = state
            .record
            .binding
            .filter(|binding| binding.cleanup_pending)
        {
            if let Err(error) = self
                .revoke_locked(&mut state, binding.vault_id, binding.device_id)
                .await
            {
                tracing::warn!(category = "cleanup", %error, "connector revoke retry failed");
            }
            return;
        }
        self.start_run_locked(&mut state).await;
    }

    pub async fn bound(&self) -> Option<Arc<VaultRuntime>> {
        self.state.lock().await.bound.clone()
    }

    /// The bound runtime, only when both the vault and device match.
    pub async fn get(&self, vault_id: Uuid, device_id: Uuid) -> Option<Arc<VaultRuntime>> {
        self.state.lock().await.bound.clone().filter(|runtime| {
            runtime.vault_id().0 == vault_id && runtime.device_id().0 == device_id
        })
    }

    /// Serialize login admission and its socket write with the durable revoke transition.
    pub(crate) async fn admit_login<T, F: std::future::Future<Output = T>>(
        &self,
        vault_id: Uuid,
        device_id: Uuid,
        operation: impl FnOnce(Arc<VaultRuntime>) -> F,
    ) -> Option<T> {
        let state = self.state.lock().await;
        let binding = state.record.binding?;
        if binding.vault_id != vault_id
            || binding.device_id != device_id
            || binding.cleanup_pending
            || state.bound.is_none()
        {
            return None;
        }
        Some(operation(state.bound.clone()?).await)
    }

    /// Whether a pair was revoked and is refused for binding.
    pub async fn is_fenced(&self, vault_id: Uuid, device_id: Uuid) -> bool {
        is_fenced_in(&self.state.lock().await.record, vault_id, device_id)
    }

    /// Binds the admitted vault and returns its runtime. Eligibility and installation run under
    /// the caller's enrollment manager and this registry's lock together.
    ///
    /// - A replay that matches the bound vault and device returns the same runtime.
    /// - Any other request is refused with `InUse` while a binding exists. Its own admitted install
    ///   is cleaned and fenced.
    /// - A fenced pair is refused with `NotFound`.
    /// - A custody failure keeps the admitted install, so a retry can bind.
    pub async fn complete(
        &self,
        enrollments: &mut EnrollmentManager,
        request: ConnectorWorkerCompleteRequest,
    ) -> Result<Arc<VaultRuntime>, EnrollmentError> {
        let mut state = self.state.lock().await;
        let (vault_id, device_id, operation_id) = (
            request.vault_id,
            request.admission.device_id,
            request.operation_id,
        );
        if let Some(bound) = state.bound.clone()
            && bound.vault_id().0 == vault_id
            && bound.device_id().0 == device_id
        {
            if state
                .record
                .binding
                .is_some_and(|binding| binding.cleanup_pending)
            {
                return Err(RuntimeError::NotFound.into());
            }
            return Ok(bound);
        }
        if state.bound.is_some() || state.record.binding.is_some() {
            let losers = enrollments
                .discard_installed(|vault, device| !(vault == vault_id && device == device_id));
            log_discard(self.discard_installs_locked(&mut state, losers));
            return Err(RuntimeError::InUse.into());
        }
        if is_fenced_in(&state.record, vault_id, device_id) {
            return Err(RuntimeError::NotFound.into());
        }
        enrollments.complete(request)?;
        // The binding is written before `from_install` commits the handoff. A failed write leaves
        // the admitted install untouched for a retry; a failed install rolls the binding back.
        let mut next = state.record.clone();
        next.binding = Some(BoundRecord {
            vault_id,
            device_id,
            cleanup_pending: false,
            sealed: false,
        });
        persist(&self.custody, &next)?;
        let installed = enrollments
            .installed(operation_id)
            .ok_or(EnrollmentError::Invalid)?;
        let runtime = match VaultRuntime::from_install(
            &self.config,
            vault_state_dir(&self.config.state_dir, vault_id),
            installed,
        ) {
            Ok(runtime) => Arc::new(runtime),
            Err(error) => {
                // The retained install stays for a retry. The rollback writes the record that
                // was current before this attempt.
                log_discard(persist(&self.custody, &state.record));
                return Err(error.into());
            }
        };
        enrollments.finish(operation_id);
        let losers =
            enrollments.discard_installed(|vault, device| vault == vault_id && device == device_id);
        if let Some(binding) = next.binding.as_mut() {
            binding.sealed = true;
        }
        persist(&self.custody, &next)?;
        state.record = next;
        state.bound = Some(runtime.clone());
        log_discard(self.discard_installs_locked(&mut state, losers));
        self.start_run_locked(&mut state).await;
        Ok(runtime)
    }

    /// Revokes a pair: the bound vault is stopped, logged out, its key removed and its state
    /// cleaned, then unbound. A pair that is not bound is fenced, its leftover state is removed,
    /// and any admitted install for it is discarded.
    pub async fn revoke(
        &self,
        enrollments: &mut EnrollmentManager,
        vault_id: Uuid,
        device_id: Uuid,
    ) -> Result<(), RuntimeError> {
        let mut state = self.state.lock().await;
        let discarded = enrollments
            .discard_installed(|vault, device| !(vault == vault_id && device == device_id));
        self.discard_installs_locked(&mut state, discarded)?;
        self.revoke_locked(&mut state, vault_id, device_id).await
    }

    /// Stops the sync loop and waits for it. A later `start` does nothing.
    pub async fn shutdown(&self) {
        let run = {
            let mut state = self.state.lock().await;
            if let Some(stop) = state.stop.take() {
                stop.cancel();
            }
            state.run.take()
        };
        if let Some(run) = run {
            run.stop.cancel();
            let _ = run.handle.await;
        }
    }

    async fn revoke_locked(
        &self,
        state: &mut RegistryState,
        vault_id: Uuid,
        device_id: Uuid,
    ) -> Result<(), RuntimeError> {
        let fence = RevokedFence {
            vault_id,
            device_id,
        };
        let runtime = match state.bound.clone() {
            Some(runtime)
                if runtime.vault_id().0 == vault_id && runtime.device_id().0 == device_id =>
            {
                runtime
            }
            bound => {
                if !is_fenced_in(&state.record, vault_id, device_id) {
                    let mut next = state.record.clone();
                    next.revoked_fences.push(fence);
                    persist(&self.custody, &next)?;
                    state.record = next;
                }
                if bound.is_none_or(|runtime| runtime.vault_id().0 != vault_id) {
                    VaultRuntime::cleanup_state_dir(&vault_state_dir(
                        &self.config.state_dir,
                        vault_id,
                    ))?;
                }
                return Ok(());
            }
        };
        let mut pending = state.record.clone();
        pending.binding = Some(BoundRecord {
            vault_id,
            device_id,
            cleanup_pending: true,
            sealed: true,
        });
        persist(&self.custody, &pending)?;
        state.record = pending;
        self.stop_run_locked(state).await;
        runtime.revoke(&self.bridge).await?;
        self.bridge.unbind().await;
        let mut done = state.record.clone();
        fence_and_unbind(
            &mut done,
            BoundRecord {
                vault_id,
                device_id,
                cleanup_pending: true,
                sealed: true,
            },
        );
        persist(&self.custody, &done)?;
        state.record = done;
        state.bound = None;
        Ok(())
    }

    /// Fences discarded installs durably, then removes their local state. A fence without
    /// cleanup is retried by a later revoke of the same pair.
    fn discard_installs_locked(
        &self,
        state: &mut RegistryState,
        pairs: Vec<(Uuid, Uuid)>,
    ) -> Result<(), RuntimeError> {
        if pairs.is_empty() {
            return Ok(());
        }
        let mut next = state.record.clone();
        for &(vault_id, device_id) in &pairs {
            let fence = RevokedFence {
                vault_id,
                device_id,
            };
            if !next.revoked_fences.contains(&fence) {
                next.revoked_fences.push(fence);
            }
        }
        persist(&self.custody, &next)?;
        state.record = next;
        for (vault_id, _) in pairs {
            VaultRuntime::cleanup_state_dir(&vault_state_dir(&self.config.state_dir, vault_id))?;
        }
        Ok(())
    }

    /// Spawns the sync loop and binds the sink. Does nothing before `start`, after `shutdown`,
    /// during pending cleanup, without a bound runtime, or while a loop is running.
    async fn start_run_locked(&self, state: &mut RegistryState) {
        if state
            .record
            .binding
            .is_some_and(|binding| binding.cleanup_pending)
        {
            return;
        }
        let (Some(parent), None, Some(runtime)) =
            (state.stop.clone(), state.run.as_ref(), state.bound.clone())
        else {
            return;
        };
        let stop = parent.child_token();
        let sink: Arc<dyn InboundSink> = runtime.clone();
        self.bridge.bind(sink).await;
        let handle = tokio::spawn(runtime.run(self.bridge.clone(), stop.clone()));
        state.run = Some(RunTask { stop, handle });
    }

    async fn stop_run_locked(&self, state: &mut RegistryState) {
        if let Some(run) = state.run.take() {
            run.stop.cancel();
            let _ = run.handle.await;
        }
    }
}

fn fence_and_unbind(record: &mut RegistryRecord, binding: BoundRecord) {
    let fence = RevokedFence {
        vault_id: binding.vault_id,
        device_id: binding.device_id,
    };
    if !record.revoked_fences.contains(&fence) {
        record.revoked_fences.push(fence);
    }
    record.binding = None;
}

fn is_fenced_in(record: &RegistryRecord, vault_id: Uuid, device_id: Uuid) -> bool {
    record.revoked_fences.contains(&RevokedFence {
        vault_id,
        device_id,
    })
}

fn log_discard(result: Result<(), RuntimeError>) {
    if let Err(error) = result {
        tracing::warn!(category = "cleanup", %error, "discarded enrollment cleanup failed");
    }
}

fn open_custody(config: &WorkerConfig) -> Result<Custody, RuntimeError> {
    let custody_root = config.state_dir.join("registry-custody");
    let custody = match fs::symlink_metadata(&config.key_file) {
        Ok(_) => Custody::open_existing(custody_root, &config.key_file),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if has_durable_state(&config.state_dir)? {
                return Err(RuntimeError::Custody(CustodyError::Invalid));
            }
            Custody::bootstrap(custody_root, &config.key_file)
        }
        Err(error) => return Err(RuntimeError::Io(error)),
    };
    custody.map_err(RuntimeError::Custody)
}

fn persist(custody: &Custody, record: &RegistryRecord) -> Result<(), RuntimeError> {
    let bytes =
        serde_json::to_vec(record).map_err(|_| RuntimeError::Custody(CustodyError::Invalid))?;
    custody
        .store(REGISTRY_RECORD, REGISTRY_AAD, &bytes)
        .map_err(RuntimeError::Custody)
}

pub fn vault_state_dir(state_dir: &Path, vault_id: Uuid) -> PathBuf {
    state_dir.join("vaults").join(vault_id.to_string())
}

fn has_durable_state(state_dir: &Path) -> Result<bool, RuntimeError> {
    if !state_dir.exists() {
        return Ok(false);
    }
    Ok(fs::read_dir(state_dir)?
        .flatten()
        .any(|entry| entry.file_name() != "worker.lock"))
}
