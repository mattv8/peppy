//! The one managed plugin host. After unlock it loads the enabled, approved plugins of the active
//! session. Lock, sync lock, sign-out, binding change, revocation and epoch mismatch tear it down
//! at the transition (`Fence::trip`), before the session is reported as ended.
//!
//! Each load epoch owns a fresh broker, whose generation starts at 0, so every call uses
//! generation 0. The host's own `generation` counts teardowns. Every admission captures it with
//! the instance; a result is published only while both are still current, checked after the guest
//! returns and again after the image rewrite.
use super::assets;
use super::broker::{Broker, CallPhase, Identity, InstanceSpec};
use super::commands::check_admission;
use super::data_source::{PluginDataSource, SessionDataSource};
use super::dto::{safe_dialog_text, PluginSafeMessage};
use super::links::{self, LinkClient, LinkError, ResolvedRelease, SigningMetadata, Staged};
use super::permissions::Grants;
use super::phone::{self, PhoneRulesPort, PhoneWriteGates, SessionPhoneRules};
use super::storage::{self, PluginStorage};
use super::updates::{self, Available, UpdateState};
use crate::distribution::Distribution;
use crate::error::{core_error, BridgeError, BridgeResult};
use crate::secure_store::{self, SecretStore};
use crate::session::Session;
use crate::sync::blocking;
use peppy_client_core::KeyProfile;
use peppy_plugin_api::{
    ActionResult, CallContext, HostDispatcher, InstallPreview, Permission, PluginActionResult,
    PluginErrorCode, PluginRenderResult, PluginState, PluginSummary, RenderContext, StopReason,
    SurfaceKind, UiEvent,
};
use peppy_plugin_api::{InstallKind, InstallLink, PluginSource, PluginUpdate};
use peppy_plugin_package::{
    iso_utc, Approval, Clock, GitHubLink, GrantFreshness, InstallSource, InstalledEntry,
    InstalledProvenance, PackageError, PackageFile, PluginLink, PluginStore, RegistryBatch,
    SystemClock,
};
use peppy_plugin_runtime::{PluginSandbox, RuntimeFailure, SandboxSpec};
use sha2::{Digest, Sha256};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::future::Future;
use std::io::Read;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::Emitter;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

/// Every call uses this generation: each broker epoch starts at 0.
const GENERATION: u64 = 0;
/// The only message a renderer receives for a failed plugin call. Plugin and validator text stay
/// on the native side.
const FAILED_MESSAGE: &str = "The plugin could not complete this request.";
/// The event that tells the renderer plugin summaries changed. It has no payload.
pub(crate) const CHANGED_EVENT: &str = "peppy://plugins-changed";
/// Longest request id the renderer may send for a link download.
const MAX_REQUEST_ID_CHARS: usize = 64;
/// Most link requests in flight at once, across every plugin.
const MAX_ACTIVE_DOWNLOADS: usize = 4;
const MAX_PACKAGE_BYTES: u64 = 128 * 1024 * 1024;
/// Cancels remembered for requests that had not reserved their id yet, and how long each lasts.
const EARLY_CANCEL_LIMIT: usize = 16;
const EARLY_CANCEL_MS: u64 = 60_000;

struct ProtectedGrants {
    secrets: Arc<dyn SecretStore>,
    binding: String,
}

impl ProtectedGrants {
    fn account(&self, id: &str) -> String {
        let mut hash = Sha256::new();
        hash.update(b"peppy.plugin.freshness.v1\0");
        hash.update((self.binding.len() as u64).to_be_bytes());
        hash.update(self.binding.as_bytes());
        hash.update(id.as_bytes());
        let digest = hash.finalize();
        let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        format!("plugins.grant.v1.{hex}")
    }
}

impl GrantFreshness for ProtectedGrants {
    fn get(&self, id: &str) -> std::io::Result<Option<Vec<u8>>> {
        self.secrets
            .get(&self.account(id))
            .map(|value| value.map(|bytes| bytes.to_vec()))
            .map_err(|_| std::io::Error::other("protected grant unavailable"))
    }

    fn set(&self, id: &str, value: &[u8]) -> std::io::Result<()> {
        self.secrets
            .set(&self.account(id), value)
            .map_err(|_| std::io::Error::other("protected grant unavailable"))
    }
}

/// What a command needs to bring the host up for one session.
#[derive(Clone)]
pub(crate) struct Activation {
    pub(crate) plugins_root: PathBuf,
    pub(crate) secrets: Arc<dyn SecretStore>,
    pub(crate) session: Arc<Session>,
}

/// Session-side hook. A session transition calls `trip` at the moment it happens, so the bound
/// host tears its plugins down before the transition returns.
#[derive(Default)]
pub(crate) struct Fence {
    host: Mutex<Option<Weak<Host>>>,
}

impl Fence {
    fn bind(&self, host: Weak<Host>) {
        *self.host.lock().unwrap_or_else(PoisonError::into_inner) = Some(host);
    }

    pub(crate) fn trip(&self) {
        let host = self
            .host
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .and_then(Weak::upgrade);
        if let Some(host) = host {
            host.retire();
        }
    }
}

/// The points at which a call can be paused in tests, to race a teardown against it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Point {
    Admitted,
    Guest,
    Rewritten,
    /// A lifecycle path is about to take a plugin's write gate. Tests use it as a latch.
    Settling,
}

type Hook = Arc<dyn Fn(Point) + Send + Sync>;

pub(crate) struct InstallTicket {
    generation: u64,
    preview: InstallPreview,
    /// The installed canonical source when the ticket was made, or `None` for a folder or ZIP or a
    /// new install. The approval shows it, and the commit refuses a different one.
    source_before: Option<String>,
    had_previous: bool,
    /// Whether the source the install records keeps update checks on.
    source_checks: bool,
    signer_before: Option<String>,
    signer: String,
    developer_epoch: Option<u64>,
    downgrade_from: Option<String>,
    downgrade_authority: Option<DowngradeAuthority>,
}

pub(crate) struct AuthorizedInstall(InstallTicket);

#[derive(PartialEq, Eq)]
struct DowngradeAuthority {
    active_epoch: u32,
    vault: Option<crate::session::VaultSummary>,
}

/// Call only while holding the session's read-authority gate.
fn downgrade_authority(session: &Session) -> BridgeResult<DowngradeAuthority> {
    if !is_live(session) {
        return Err(stale_plugin());
    }
    let keys = session.client.key_status().map_err(core_error)?;
    let vault = session
        .status
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .vault
        .clone();
    if !matches!(
        crate::session::encryption_state(session.profile_mismatched(), vault.as_ref(), &keys).0,
        crate::session::EncryptionState::Unlocked { .. }
    ) {
        return Err(stale_plugin());
    }
    Ok(DowngradeAuthority {
        active_epoch: keys.active_epoch.ok_or_else(stale_plugin)?,
        vault,
    })
}

fn read_regular_bounded(path: &Path, limit: u64) -> std::io::Result<Vec<u8>> {
    use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt};
    use cap_std::fs::{Dir, OpenOptions};
    let name = path
        .file_name()
        .ok_or_else(|| std::io::Error::other("invalid file name"))?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let directory = Dir::open_ambient_dir(parent, cap_std::ambient_authority())?;
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        // O_NONBLOCK on the supported Unix desktop targets, to reject FIFOs without waiting.
        #[cfg(target_os = "macos")]
        const NONBLOCK: i32 = 0x0004;
        #[cfg(target_os = "linux")]
        const NONBLOCK: i32 = 0x0800;
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        return Err(std::io::Error::other("unsupported Unix target"));
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        options.custom_flags(NONBLOCK);
    }
    let file = directory.open_with(name, &options)?.into_std();
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > limit {
        return Err(std::io::Error::other("not a bounded regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(std::io::Error::other("hard-linked file"));
        }
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(std::io::Error::other("file exceeds limit"));
    }
    Ok(bytes)
}

fn read_bounded(path: &Path, limit: u64) -> BridgeResult<Vec<u8>> {
    read_regular_bounded(path, limit)
        .map_err(|_| BridgeError::new("plugin-invalid-package", "The plugin package is not valid."))
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn permission_text(permission: &peppy_plugin_api::Permission) -> &'static str {
    use peppy_plugin_api::Permission;
    match permission {
        Permission::ConversationsList => "List conversations",
        Permission::MessagesReadOpen => "Read the open conversation",
        Permission::MessagesReadAll => "Read all conversations",
        Permission::ContactsRead => "Read contacts",
        Permission::MediaRead => "Read media",
        Permission::Storage => "Store plugin data",
        Permission::PhoneRules => "Organize texts your phone receives",
        Permission::PhoneSends => "Hold or refuse texts your phone sends",
    }
}

fn approval_message(preview: &InstallPreview, change: Option<&SourceChange>) -> String {
    let mut access: Vec<String> = preview
        .added
        .permissions
        .iter()
        .map(|p| permission_text(p).to_owned())
        .collect();
    access.extend(
        preview
            .added
            .origins
            .iter()
            .map(|origin| format!("Connect to {}", safe_dialog_text(origin))),
    );
    access.extend(
        preview
            .added
            .contributions
            .iter()
            .map(|item| format!("Add {}", safe_dialog_text(item))),
    );
    let mut total: Vec<String> = preview
        .manifest
        .permissions
        .iter()
        .map(|p| permission_text(p).to_owned())
        .collect();
    total.extend(
        preview
            .manifest
            .origins
            .iter()
            .map(|origin| format!("Connect to {}", safe_dialog_text(origin))),
    );
    let source = change.map(source_change_text).unwrap_or_default();
    format!(
        "{}\nID: {}\nVersion: {}{}\n\nNew access:\n{}\n\nAll data and network access after install:\n{}\n\nThis plugin is not reviewed by Peppy.",
        safe_dialog_text(&preview.manifest.name),
        safe_dialog_text(&preview.manifest.id),
        safe_dialog_text(&preview.manifest.version),
        source,
        if access.is_empty() {
            "None".to_owned()
        } else {
            access.join("\n")
        },
        if total.is_empty() {
            "None".to_owned()
        } else {
            total.join("\n")
        },
    )
}

impl InstallTicket {
    pub(crate) async fn confirm(self, app: &tauri::AppHandle) -> BridgeResult<AuthorizedInstall> {
        if !self.preview.requires_approval {
            return self.resolve_confirmation(true);
        }
        let message = self.confirmation_message();
        let accepted = crate::dialogs::confirm(
            app,
            "Approve plugin access",
            &message,
            self.confirmation_action(),
        )
        .await?;
        self.resolve_confirmation(accepted)
    }

    fn confirmation_action(&self) -> &'static str {
        if self.downgrade_from.is_some() {
            "Use older version"
        } else {
            "Approve"
        }
    }

    fn confirmation_message(&self) -> String {
        if self.developer_epoch.is_some() {
            let source = self
                .source_before
                .as_deref()
                .map_or_else(String::new, |url| {
                    format!(
                    "\n\nThe developer folder removes the update link {} and its update checks.",
                    safe_dialog_text(url)
                )
                });
            return format!(
                "{}\n\nUnsigned developer folder: Peppy cannot verify its publisher.{}",
                approval_message(&self.preview, self.source_change().as_ref()),
                source
            );
        }
        let change = self.source_change();
        let source = if change.is_some() {
            String::new()
        } else {
            let future = |url: &str| {
                if self.source_checks {
                    format!("Future updates will come from {url}.")
                } else {
                    format!("Future updates will come from {url}, but update checks for this plugin stay off.")
                }
            };
            match (&self.preview.link, &self.source_before) {
                (Some(link), _) => {
                    let url = safe_dialog_text(&link.url);
                    let heading = if self.had_previous {
                        "Source (unchanged):"
                    } else {
                        "Source:"
                    };
                    format!("\n\n{heading}\nGitHub link {url}\n{}", future(&url))
                }
                (None, Some(url)) => {
                    let url = safe_dialog_text(url);
                    let replacement = if self.source_checks {
                        " An update from that link replaces these files."
                    } else {
                        ""
                    };
                    format!("\n\nSource:\nZIP file on this computer\nKeeps the update link {url}\n{}{replacement}", future(&url))
                }
                (None, None) => {
                    "\n\nSource:\nZIP file on this computer. No update link.".to_owned()
                }
            }
        };
        let downgrade = self
            .downgrade_from
            .as_deref()
            .map_or_else(String::new, |current| {
                let mut removed: Vec<String> = self.preview.removed.permissions.iter()
                    .map(|permission| permission_text(permission).to_owned())
                    .collect();
                removed.extend(self.preview.removed.origins.iter().map(|origin| {
                    format!("Connect to {}", safe_dialog_text(origin))
                }));
                let removed = if removed.is_empty() { "None".to_owned() } else { removed.join("\n") };
                format!(
                "\n\nVersion: {} → {} (older)\nThis replaces version {} with the older version {}.\n\nRemoved access:\n{}",
                safe_dialog_text(current),
                safe_dialog_text(&self.preview.manifest.version),
                safe_dialog_text(current),
                safe_dialog_text(&self.preview.manifest.version),
                removed,
            )
            });
        format!(
            "{}{}{}\n\nPrevious signer: {}\nNew signer: {}",
            approval_message(&self.preview, change.as_ref()),
            source,
            downgrade,
            self.signer_before.as_deref().unwrap_or("None"),
            self.signer,
        )
    }

    /// The source switch the approval must show: the installed source (or a folder or ZIP) changes
    /// to a different link for an installed plugin.
    fn source_change(&self) -> Option<SourceChange> {
        let link = self.preview.link.as_ref()?;
        if !self.had_previous
            || (self.preview.kind != InstallKind::New
                && self.source_before.as_deref() == Some(link.url.as_str()))
        {
            return None;
        }
        Some(SourceChange {
            from: self.source_before.clone(),
            to: link.url.clone(),
            record_only: self.preview.source_change_only == Some(true),
            checks_on: self.source_checks,
        })
    }

    fn resolve_confirmation(self, accepted: bool) -> BridgeResult<AuthorizedInstall> {
        if !accepted {
            return Err(BridgeError::new(
                "plugin-approval-declined",
                "Plugin approval was cancelled.",
            ));
        }
        Ok(AuthorizedInstall(self))
    }
}

pub(crate) struct Host {
    this: Weak<Host>,
    state: Mutex<HostState>,
    hook: Mutex<Option<Hook>>,
    /// The GitHub client. Absent only when its HTTP client cannot be built.
    links: Mutex<Option<LinkClient>>,
    /// Emits `peppy://plugins-changed`. Bound once the app is set up.
    app: Mutex<Option<tauri::AppHandle>>,
}

#[derive(Default)]
struct HostState {
    /// Test seam: the data source the broker reads from, in place of the live session.
    #[cfg(test)]
    test_data: Option<Arc<dyn PluginDataSource>>,
    /// Test seam: the phone-rules vault, in place of the live session.
    #[cfg(test)]
    test_phone: Option<Arc<dyn PhoneRulesPort>>,
    /// Test seam: the clock the package store judges time with, in place of the system clock.
    #[cfg(test)]
    test_clock: Option<Arc<dyn Clock>>,
    /// The earliest time a registry install's rules are owed a recheck: the end of the grace period
    /// after its status lapsed, or after its recorded expiry. Set by a complete sweep, and read by the
    /// entry points that already reconcile, so no timer is needed.
    phone_recheck_at: Option<u64>,
    /// Counts teardowns. An admission or ticket is valid only for the generation it captured.
    generation: u64,
    developer_folders: bool,
    developer_epoch: u64,
    developer_previews: BTreeMap<String, u64>,
    downgrade_previews: BTreeMap<String, DowngradeAuthority>,
    session: Option<Weak<Session>>,
    keys: Option<Keys>,
    broker: Option<Arc<Broker>>,
    /// Shared by every broker this host builds, so a rebuild keeps each plugin's write gate.
    phone_gates: Arc<PhoneWriteGates>,
    /// The test hook, copied from `Host` so settlement can report its points.
    hook: Option<Hook>,
    /// Set when a host is built and when a settlement fails. Cleared by a reconciliation that
    /// completes without error.
    phone_due: bool,
    /// Whether the last settlement or reconciliation failed. Logged once per transition into failure.
    phone_failed: bool,
    store: Option<PluginStore>,
    reserved_previews: BTreeSet<String>,
    slots: BTreeMap<String, Slot>,
    /// Retained across session teardown and released only when the host is dropped.
    host_lock: Option<(PathBuf, std::fs::File)>,
    /// Update checks of the bound session. `None` while no session is bound.
    updates: Option<UpdateState>,
    /// The link each pending link preview would record, by preview id.
    preview_links: BTreeMap<String, InstallLink>,
    /// Ends the background schedule when the session ends.
    schedule: Option<CancellationToken>,
    /// Link requests in flight, by request id. Ending the session cancels them all.
    downloads: BTreeMap<String, Registration>,
    /// Automatic checks in flight, by plugin id. A source change or opt-out cancels one.
    automatic: BTreeMap<String, Automatic>,
    /// Cancels that arrived before their request reserved its id.
    early_cancels: VecDeque<EarlyCancel>,
    /// Numbers registrations, so an owner removes only its own.
    next_serial: u64,
}

struct Keys {
    plugins_root: PathBuf,
    binding: String,
    root: Zeroizing<[u8; 32]>,
    profile: KeyProfile,
}

#[derive(Clone)]
enum Slot {
    Running(Running),
    Stopped(StopReason),
    Failed,
}

#[derive(Clone)]
struct Running {
    instance: u64,
    developer: bool,
    identity: Identity,
    sandbox: Arc<PluginSandbox>,
    files: Arc<Vec<PackageFile>>,
    /// Held for each sandbox call, so the broker's call phase belongs to one call at a time.
    turn: Arc<Mutex<()>>,
}

/// Runs one sandbox call of `running` in `phase`. Calls to one plugin run one at a time, so the
/// phase the broker reads is this call's. The phase returns to `Render` even if the call unwinds.
fn run_turn<T>(
    broker: &Broker,
    running: &Running,
    phase: CallPhase,
    call: impl FnOnce() -> T,
) -> T {
    let _turn = running.turn.lock().unwrap_or_else(PoisonError::into_inner);
    broker.set_phase(running.instance, phase);
    let _render_again = RenderAgain { broker, running };
    call()
}

/// Returns a running instance's call phase to `Render` when it is dropped.
struct RenderAgain<'a> {
    broker: &'a Broker,
    running: &'a Running,
}

impl Drop for RenderAgain<'_> {
    fn drop(&mut self) {
        self.broker
            .set_phase(self.running.instance, CallPhase::Render);
    }
}

/// How long a registry install keeps its phone rules after its recorded status expiry, after which the
/// host treats it as having no authority and withdraws them. The plugin can set them again once it runs.
const REGISTRY_STATUS_GRACE_SECS: u64 = 7 * 24 * 60 * 60;

/// Test-only wrapper that lets the test seam's shared clock stand in for the store's boxed clock.
#[cfg(test)]
struct SharedClock(Arc<dyn Clock>);

#[cfg(test)]
impl Clock for SharedClock {
    fn now_millis(&self) -> u64 {
        self.0.now_millis()
    }
}

/// When the rules a registry install keeps are owed a recheck: the end of its grace period after the
/// recorded status expiry. Only registry installs have one.
fn rules_deadline(answer: &Result<Approval, PackageError>) -> Option<u64> {
    match answer {
        Ok(Approval::Approved {
            status_expires_at, ..
        }) => status_expires_at
            .map(|expires_at| expires_at.saturating_add(REGISTRY_STATUS_GRACE_SECS)),
        Ok(Approval::Lapsed { expired_at, .. }) => {
            Some(expired_at.saturating_add(REGISTRY_STATUS_GRACE_SECS))
        }
        Ok(Approval::NotInstalled | Approval::NotApproved) | Err(_) => None,
    }
}

/// The phone-rules authority a store answer gives at time `now` (Unix seconds). Every answer is matched
/// without a wildcard, so a new answer is a compile error here.
fn authority_at(
    answer: Result<Approval, PackageError>,
    developer_folders: bool,
    now: u64,
) -> Result<Option<Grants>, ()> {
    match answer {
        Ok(Approval::Approved {
            manifest,
            provenance,
            ..
        }) => {
            if provenance == InstalledProvenance::DeveloperFolder && !developer_folders {
                Ok(None)
            } else {
                Ok(Some(manifest.permissions))
            }
        }
        Ok(Approval::Lapsed {
            manifest,
            expired_at,
        }) => {
            if now < expired_at.saturating_add(REGISTRY_STATUS_GRACE_SECS) {
                Ok(Some(manifest.permissions))
            } else {
                Ok(None)
            }
        }
        Ok(Approval::NotInstalled | Approval::NotApproved) => Ok(None),
        Err(_) => Err(()),
    }
}

/// Each installed plugin's phones that hold a live set, with the gateway list read once for all.
fn read_phone_rules(
    port: &dyn PhoneRulesPort,
    ids: &[String],
) -> BridgeResult<Vec<phone::PluginPhoneRules>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let gateways = port.gateways().map_err(|_| unavailable())?;
    let mut summaries = Vec::new();
    for plugin_id in ids {
        let phones = phone::phones_of(port, &gateways, plugin_id).map_err(|_| unavailable())?;
        if !phones.is_empty() {
            summaries.push(phone::PluginPhoneRules {
                plugin_id: plugin_id.clone(),
                phones,
            });
        }
    }
    Ok(summaries)
}

/// The refusal for a mutation that would give a plugin authority while its old phone rules are
/// still not withdrawn. The user retries, and nothing has changed.
fn phone_rules_pending() -> BridgeError {
    BridgeError::new(
        "plugin-phone-rules-pending",
        "Peppy couldn't finish removing this plugin's phone rules. Try again in a moment.",
    )
}

/// A call admitted under one generation, for one running instance of one broker. Instance ids
/// restart with each broker, so the broker's identity is part of the admission too.
struct Admission {
    generation: u64,
    broker: Arc<Broker>,
    running: Running,
}

/// Why a plugin cannot take a call.
enum Refusal {
    Stopped(StopReason),
    Unavailable,
}

enum StartFailure {
    Stopped(StopReason),
    Failed,
}

/// Maps a package failure to a stable bridge code. Validator and I/O text never reaches the
/// renderer; each code carries a fixed message.
pub(crate) fn package_error(error: PackageError) -> BridgeError {
    match error {
        PackageError::Invalid(_)
        | PackageError::TreeHashMismatch
        | PackageError::NotApproved
        | PackageError::CorruptRegistry(_) => {
            BridgeError::new("plugin-invalid-package", "The plugin package is not valid.")
        }
        PackageError::Limit(_) => {
            BridgeError::new("plugin-limit", "The plugin package is too large.")
        }
        PackageError::NotFound => {
            BridgeError::new("plugin-not-found", "The plugin is not installed.")
        }
        PackageError::PreviewExpired => BridgeError::new(
            "plugin-preview-expired",
            "That install preview has expired. Choose the plugin again.",
        ),
        PackageError::Downgrade { .. } => BridgeError::new(
            "plugin-downgrade",
            "This plugin version is older than the installed one.",
        ),
        PackageError::Storage(_) => {
            BridgeError::new("plugin-storage", "Plugin storage is unavailable.")
        }
    }
}

fn unavailable() -> BridgeError {
    BridgeError::new("plugin-storage", "Plugins are not available right now.")
}

/// A result that was computed for a session or instance that has since ended.
fn stale_plugin() -> BridgeError {
    BridgeError::new("plugin-stale", "Plugins changed while this was working.")
}

fn stale_render() -> PluginRenderResult {
    PluginRenderResult::Error {
        code: PluginErrorCode::Unavailable,
        message: FAILED_MESSAGE.to_owned(),
    }
}

fn stale_action() -> PluginActionResult {
    PluginActionResult::Error {
        code: PluginErrorCode::Unavailable,
        message: FAILED_MESSAGE.to_owned(),
    }
}

/// A link request that holds a download slot. Dropping it frees the slot, but only the
/// registration it made: a later request that reused the id is not disturbed.
pub(crate) struct Download {
    host: Arc<Host>,
    request_id: String,
    serial: u64,
    /// The generation the reservation was made under. Every ticket of the request uses it.
    generation: u64,
    token: CancellationToken,
}

impl Drop for Download {
    fn drop(&mut self) {
        let mut state = self.host.lock();
        let owned = state
            .downloads
            .get(&self.request_id)
            .is_some_and(|registration| registration.serial == self.serial);
        if owned {
            state.downloads.remove(&self.request_id);
        }
    }
}

/// The download registry's entry for one reserved id.
struct Registration {
    serial: u64,
    token: CancellationToken,
}

/// An automatic check in flight. Its token is a child of the session's schedule token.
struct Automatic {
    serial: u64,
    token: CancellationToken,
}

/// A cancel that arrived before its request reserved its id.
struct EarlyCancel {
    id: String,
    generation: u64,
    at_ms: u64,
}

impl HostState {
    /// Cancels the automatic check of `plugin_id`, if one is in flight.
    fn cancel_automatic(&mut self, plugin_id: &str) {
        if let Some(automatic) = self.automatic.remove(plugin_id) {
            automatic.token.cancel();
        }
    }

    /// Remembers a cancel for a request that has not reserved its id. The list is bounded and
    /// expires: the oldest entry goes first.
    fn remember_early_cancel(&mut self, request_id: &str, generation: u64, now_ms: u64) {
        self.early_cancels.retain(|cancel| {
            now_ms.saturating_sub(cancel.at_ms) < EARLY_CANCEL_MS
                && !(cancel.id == request_id && cancel.generation == generation)
        });
        self.early_cancels.push_back(EarlyCancel {
            id: request_id.to_owned(),
            generation,
            at_ms: now_ms,
        });
        while self.early_cancels.len() > EARLY_CANCEL_LIMIT {
            self.early_cancels.pop_front();
        }
    }

    /// Takes a remembered cancel for `request_id` in `generation`, when it has not expired.
    fn take_early_cancel(&mut self, request_id: &str, generation: u64, now_ms: u64) -> bool {
        self.early_cancels
            .retain(|cancel| now_ms.saturating_sub(cancel.at_ms) < EARLY_CANCEL_MS);
        match self
            .early_cancels
            .iter()
            .position(|cancel| cancel.id == request_id && cancel.generation == generation)
        {
            Some(index) => {
                self.early_cancels.remove(index);
                true
            }
            None => false,
        }
    }
}

/// A resolved release on its way to a preview.
struct Resolved {
    ticket: u64,
    release: ResolvedRelease,
    link: GitHubLink,
    /// The installed plugin an update is for; `None` for a new install.
    update_of: Option<String>,
    /// For an update, the installed plugin's canonical source when the update started.
    expected_source: Option<String>,
    token: CancellationToken,
}

/// An installed link plugin, read under one ticket.
#[derive(Clone)]
struct LinkTarget {
    id: String,
    url: String,
    link: GitHubLink,
    /// The newer release the cache offers, when checks are on.
    offered: Option<PluginUpdate>,
}

/// A source switch that the native approval shows. `from` is the installed canonical source, or
/// `None` for a folder or ZIP.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SourceChange {
    from: Option<String>,
    to: String,
    /// The installed files stay the same; only the recorded source changes.
    record_only: bool,
    /// The source keeps update checks on, so the approval may promise them.
    checks_on: bool,
}

/// Completes `work` unless `token` is cancelled first. `None` means cancelled.
async fn cancellable<T>(token: &CancellationToken, work: impl Future<Output = T>) -> Option<T> {
    tokio::select! {
        biased;
        () = token.cancelled() => None,
        value = work => Some(value),
    }
}

/// Attaches a link to a preview. A different link, or a folder or ZIP source, for an installed id
/// is a source switch: it is an update that needs approval, so the approval shows the switch.
fn mark_link(
    store: &PluginStore,
    preview: &mut InstallPreview,
    link: InstallLink,
) -> BridgeResult<()> {
    let previous = store
        .pending_previous_identity(&preview.preview_id)
        .map_err(package_error)?;
    let previous_url = previous
        .as_ref()
        .and_then(|(_, source)| source.as_ref())
        .map(|source| source.url.as_str());
    let switches = previous.is_some() && previous_url != Some(link.url.as_str());
    // The store reports `same` only for an identical tree, so a switch from `same` changes nothing
    // but the recorded source.
    let record_only = switches && preview.kind == InstallKind::Same;
    if switches {
        if preview.kind != InstallKind::New {
            preview.kind = InstallKind::Update;
        }
        preview.requires_approval = true;
    }
    preview.source_change_only = record_only.then_some(true);
    preview.link = Some(link);
    Ok(())
}

/// The newer release a cached check offers for a link, while its checks are on and the check was
/// made against this source. The offer must name this link's package and be newer than what is
/// installed.
fn offered_update(
    cache: Option<&UpdateState>,
    plugin_id: &str,
    installed: &str,
    link: &PluginLink,
) -> Option<PluginUpdate> {
    if !link.check_updates {
        return None;
    }
    let available = cache?.check_for(plugin_id, &link.url)?.available.as_ref()?;
    let package = links::parse(&link.url).ok()?.package;
    let matches_link = available.tag == format!("{package}-v{}", available.version);
    (matches_link && updates::is_newer(&available.version, installed)).then(|| PluginUpdate {
        version: available.version.clone(),
        tag: available.tag.clone(),
    })
}

/// The source an install records. A link is recorded with the check setting it replaces (on by
/// default); a folder or ZIP keeps an existing link and records a file source for a new plugin.
fn install_source(preview: &InstallPreview, previous: Option<&PluginLink>) -> InstallSource {
    match (&preview.link, previous) {
        (Some(link), previous) => InstallSource::Link(PluginLink {
            url: link.url.clone(),
            check_updates: previous.is_none_or(|previous| previous.check_updates),
        }),
        (None, _) => InstallSource::Keep,
    }
}

/// The approval text for a source switch.
fn source_change_text(change: &SourceChange) -> String {
    let to = safe_dialog_text(&change.to);
    let from = match &change.from {
        Some(url) => safe_dialog_text(url),
        None => "a folder or ZIP file".to_owned(),
    };
    let effect = if change.record_only {
        "The installed files stay the same."
    } else {
        "This replaces the installed files with the release's files."
    };
    // Promise checks only when they stay on.
    let future = if change.checks_on {
        format!("Future updates will come from {to}.")
    } else {
        format!("Future updates will come from {to}, but update checks for this plugin stay off.")
    };
    format!("\n\nSource change:\nFrom {from}\nTo {to}\n{effect} {future}")
}

fn validate_request_id(request_id: &str) -> BridgeResult<()> {
    if request_id.is_empty() || request_id.chars().count() > MAX_REQUEST_ID_CHARS {
        Err(invalid_request())
    } else {
        Ok(())
    }
}

fn invalid_request() -> BridgeError {
    BridgeError::new("invalid-request", "The plugin request is invalid.")
}

fn not_link() -> BridgeError {
    BridgeError::new(
        "plugin-not-link",
        "This plugin was not added from a GitHub link.",
    )
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

/// Background checks run only in builds that have plugins: never in App Store builds. Tests
/// drive the checks directly, so they never start the schedule.
fn background_checks_allowed() -> bool {
    !cfg!(test) && check_admission(false, Distribution::detect()).is_ok()
}

/// Checks the due link plugins now, then every `CHECK_INTERVAL_MS`, until the session ends.
fn start_schedule(host: Weak<Host>, generation: u64, cancel: CancellationToken) {
    tauri::async_runtime::spawn(async move {
        loop {
            let Some(host) = host.upgrade() else {
                return;
            };
            if cancel.is_cancelled() {
                return;
            }
            host.run_background_checks(generation).await;
            drop(host);
            tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(Duration::from_millis(updates::CHECK_INTERVAL_MS)) => {}
            }
        }
    });
}

fn binding_key(session: &Session) -> String {
    format!("{}.{}", session.binding.vault_id, session.binding.device_id)
}

/// A session that was cancelled, revoked, or no longer matches its profile is never rebuilt.
fn is_live(session: &Session) -> bool {
    !session.cancel.is_cancelled() && !session.is_revoked() && !session.profile_mismatched()
}

/// The refusal for a call with the wrong shape: a message action needs its message, and every
/// other surface needs an event.
fn shape_refusal(kind: SurfaceKind, has_message: bool, has_event: bool) -> Option<PluginErrorCode> {
    let missing = if kind == SurfaceKind::MessageAction {
        !has_message
    } else {
        !has_event
    };
    missing.then_some(PluginErrorCode::InvalidRequest)
}

/// `current`, evaluated under a lock the caller already holds, so a check and the transition it
/// guards happen atomically.
fn current_in(state: &HostState, plugin_id: &str, admission: &Admission) -> bool {
    if state.generation != admission.generation || !state.session_is_live() {
        return false;
    }
    let Some(Slot::Running(running)) = state.slots.get(plugin_id) else {
        return false;
    };
    if running.instance != admission.running.instance {
        return false;
    }
    let Some(broker) = &state.broker else {
        return false;
    };
    if !Arc::ptr_eq(broker, &admission.broker) {
        return false;
    }
    let ctx = CallContext {
        plugin_id: plugin_id.to_owned(),
        instance: running.instance,
        generation: GENERATION,
        surface: None,
        conversation_id: None,
        message_id: None,
    };
    broker.verify(&ctx, &running.identity).is_ok()
}

impl Refusal {
    fn render(self) -> PluginRenderResult {
        match self {
            Self::Stopped(reason) => PluginRenderResult::Stopped { reason },
            Self::Unavailable => PluginRenderResult::Error {
                code: PluginErrorCode::NotEnabled,
                message: FAILED_MESSAGE.to_owned(),
            },
        }
    }

    fn action(self) -> PluginActionResult {
        match self {
            Self::Stopped(reason) => PluginActionResult::Stopped { reason },
            Self::Unavailable => PluginActionResult::Error {
                code: PluginErrorCode::NotEnabled,
                message: FAILED_MESSAGE.to_owned(),
            },
        }
    }
}

impl Host {
    pub(crate) fn new(this: &Weak<Host>) -> Self {
        Self {
            this: this.clone(),
            state: Mutex::new(HostState::default()),
            hook: Mutex::new(None),
            links: Mutex::new(LinkClient::new().ok()),
            app: Mutex::new(None),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HostState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn pause(&self, point: Point) {
        let hook = self
            .hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(hook) = hook {
            hook(point);
        }
    }

    #[cfg(test)]
    pub(crate) fn set_hook(&self, hook: Option<Hook>) {
        self.lock().hook = hook.clone();
        *self.hook.lock().unwrap_or_else(PoisonError::into_inner) = hook;
    }

    #[cfg(test)]
    pub(crate) fn set_test_data(&self, data: Arc<dyn PluginDataSource>) {
        self.lock().test_data = Some(data);
    }

    #[cfg(test)]
    pub(crate) fn set_test_phone(&self, port: Arc<dyn PhoneRulesPort>) {
        self.lock().test_phone = Some(port);
    }

    /// Test seam: the clock the package store opens with. Set it before the host first opens its store.
    #[cfg(test)]
    pub(crate) fn set_test_clock(&self, clock: Arc<dyn Clock>) {
        self.lock().test_clock = Some(clock);
    }

    #[cfg(test)]
    pub(crate) fn loaded_count(&self) -> usize {
        self.lock()
            .slots
            .values()
            .filter(|slot| matches!(slot, Slot::Running(_)))
            .count()
    }

    /// Tears everything down. Lock, sync lock, sign-out, binding change, revocation and epoch
    /// mismatch reach this through `Fence::trip`.
    pub(crate) fn retire(&self) {
        self.lock().teardown();
    }

    /// Brings the host up for `activation`'s session and runs `op` under the same lock. Reconciles
    /// due phone sets first. Plugin admission does not come through here.
    fn with_host<T>(
        &self,
        activation: &Activation,
        op: impl FnOnce(&mut HostState) -> BridgeResult<T>,
    ) -> BridgeResult<T> {
        let mut state = self.lock();
        state.ensure(activation, &self.this)?;
        state.reconcile_phone();
        op(&mut state)
    }

    /// Captures the generation and the running instance for one call.
    fn admit(
        &self,
        activation: &Activation,
        plugin_id: &str,
    ) -> BridgeResult<Result<Admission, Refusal>> {
        let mut state = self.lock();
        state.ensure(activation, &self.this)?;
        let generation = state.generation;
        let Some(broker) = state.broker.clone() else {
            return Err(unavailable());
        };
        Ok(match state.slots.get(plugin_id) {
            Some(Slot::Running(running)) => Ok(Admission {
                generation,
                broker,
                running: running.clone(),
            }),
            Some(Slot::Stopped(reason)) => Err(Refusal::Stopped(*reason)),
            _ => Err(Refusal::Unavailable),
        })
    }

    fn current(&self, plugin_id: &str, admission: &Admission) -> bool {
        current_in(&self.lock(), plugin_id, admission)
    }

    /// Records the stop only if the admission is still current, in one step: the first `Stopped`
    /// reaches the caller, and a stale admission changes nothing.
    fn stop_if_current(&self, plugin_id: &str, admission: &Admission, reason: StopReason) -> bool {
        let mut state = self.lock();
        if !current_in(&state, plugin_id, admission) {
            return false;
        }
        state.stop(plugin_id);
        state
            .slots
            .insert(plugin_id.to_owned(), Slot::Stopped(reason));
        true
    }

    /// Writes a disclosure only into the broker the admission was made under. After a rebuild the
    /// current broker may reuse the instance id, so identity is checked, not the id alone.
    fn disclose(&self, admission: &Admission, conversation_id: &str) {
        let state = self.lock();
        if let Some(broker) = state
            .broker
            .as_ref()
            .filter(|broker| Arc::ptr_eq(broker, &admission.broker))
        {
            broker.disclose(admission.running.instance, conversation_id);
        }
    }

    fn discloses(&self, admission: &Admission, conversation_id: &str) -> bool {
        let state = self.lock();
        state
            .broker
            .as_ref()
            .filter(|broker| Arc::ptr_eq(broker, &admission.broker))
            .is_some_and(|broker| broker.discloses(admission.running.instance, conversation_id))
    }

    #[cfg(test)]
    pub(crate) fn current_broker_discloses(&self, instance: u64, conversation_id: &str) -> bool {
        self.lock()
            .broker
            .as_ref()
            .is_some_and(|broker| broker.discloses(instance, conversation_id))
    }

    /// The rule sets this desktop wrote, per installed plugin, for plugins with at least one phone.
    /// The vault is read after the host lock is released. The result, success or error, is held
    /// until one final check of the generation and the session's liveness. A failed check returns
    /// the stale error whatever the read returned.
    pub(crate) fn phone_rules(
        &self,
        activation: &Activation,
    ) -> BridgeResult<Vec<phone::PluginPhoneRules>> {
        let (generation, port, ids) = self.with_host(activation, |state| {
            let ids: Vec<String> = state
                .store_ref()?
                .list()
                .map_err(package_error)?
                .into_iter()
                .map(|entry| entry.manifest.id)
                .collect();
            Ok((state.generation, state.phone_port(&activation.session), ids))
        })?;
        let read = read_phone_rules(port.as_ref(), &ids);
        let current = self.lock().generation == generation && is_live(&activation.session);
        if !current {
            return Err(stale_plugin());
        }
        read
    }

    pub(crate) fn list(&self, activation: &Activation) -> BridgeResult<Vec<PluginSummary>> {
        self.with_host(activation, |state| {
            let entries = state.store_ref()?.list().map_err(package_error)?;
            Ok(entries.iter().map(|entry| state.summary(entry)).collect())
        })
    }

    /// The generation a picker or install is checked against. Take it before the native dialog
    /// opens, so a teardown while the dialog is up refuses the result.
    pub(crate) fn picker_ticket(&self, activation: &Activation) -> BridgeResult<u64> {
        self.with_host(activation, |state| Ok(state.generation))
    }

    pub(crate) fn developer_folders_status(&self, activation: &Activation) -> BridgeResult<bool> {
        self.with_host(activation, |state| Ok(state.developer_folders))
    }

    pub(crate) fn developer_setting_ticket(
        &self,
        activation: &Activation,
    ) -> BridgeResult<(u64, u64)> {
        self.with_host(activation, |state| {
            Ok((state.generation, state.developer_epoch))
        })
    }

    pub(crate) fn developer_picker_ticket(
        &self,
        activation: &Activation,
    ) -> BridgeResult<(u64, u64)> {
        self.with_host(activation, |state| {
            if !state.developer_folders {
                return Err(stale_plugin());
            }
            Ok((state.generation, state.developer_epoch))
        })
    }

    pub(crate) fn finish_developer_enable(
        &self,
        ticket: (u64, u64),
        accepted: bool,
    ) -> BridgeResult<bool> {
        let enabled = self.guarded(ticket.0, |state| {
            if state.developer_epoch != ticket.1 {
                return Err(stale_plugin());
            }
            if !accepted {
                return Ok(state.developer_folders);
            }
            // Every check runs against the switch still off. A row a developer plugin holds now is a debt
            // of that state, so a known debt is withdrawn first; a withdrawal that fails refuses.
            let enabled = state.developer_regrant_preflight()?;
            // The flag is published only after the preflight succeeded. Loading and starting the plugins
            // afterwards cannot refuse the switch.
            state.developer_folders = true;
            for id in enabled {
                let loads = state
                    .store_ref()
                    .map(|store| store.load_developer_folder(&id).is_ok())
                    .unwrap_or(false);
                if !matches!(state.slots.get(&id), Some(Slot::Running(_))) && loads {
                    state.start(&id);
                }
            }
            Ok(state.developer_folders)
        })?;
        if accepted {
            self.notify_changed();
        }
        Ok(enabled)
    }

    pub(crate) fn disable_developer_folders(&self, activation: &Activation) -> BridgeResult<bool> {
        {
            let mut state = self.lock();
            state.ensure(activation, &self.this)?;
            state.developer_epoch = state
                .developer_epoch
                .checked_add(1)
                .ok_or_else(unavailable)?;
            state.developer_folders = false;
            state.developer_previews.clear();
            let running: Vec<String> = state
                .slots
                .iter()
                .filter_map(|(id, slot)| {
                    matches!(slot, Slot::Running(running) if running.developer)
                        .then_some(id.clone())
                })
                .collect();
            state.phone_due = true;
            for id in &running {
                state.stop(id);
            }
            // An already admitted write can still land after retirement. Wait before taking the
            // vault snapshot, including writes whose instances stopped before this switch.
            state.pause(Point::Settling);
            state.phone_gates.drain();
            state.reconcile_phone();
        }
        self.notify_changed();
        Ok(false)
    }

    pub(crate) fn preview_developer_folder(
        &self,
        activation: &Activation,
        ticket: (u64, u64),
        path: &Path,
    ) -> BridgeResult<InstallPreview> {
        self.with_host(activation, |_| Ok(()))?;
        self.guarded(ticket.0, |state| {
            if !state.developer_folders || state.developer_epoch != ticket.1 {
                return Err(stale_plugin());
            }
            let store = state.store.as_mut().ok_or_else(unavailable)?;
            let preview = store
                .preview_developer_folder(path)
                .map_err(package_error)?;
            state
                .developer_previews
                .retain(|id, _| store.pending_preview(id).is_ok());
            state
                .developer_previews
                .insert(preview.preview_id.clone(), ticket.1);
            Ok(preview)
        })
    }

    /// Runs `op` only while `ticket` is current, and re-checks it before the result leaves the
    /// lock. Nothing is published across a teardown or rebuild.
    fn guarded<T>(
        &self,
        ticket: u64,
        op: impl FnOnce(&mut HostState) -> BridgeResult<T>,
    ) -> BridgeResult<T> {
        self.pause(Point::Admitted);
        let mut state = self.lock();
        if state.generation != ticket || !state.session_is_live() {
            return Err(stale_plugin());
        }
        state.reconcile_phone();
        let value = op(&mut state)?;
        if state.generation != ticket {
            return Err(stale_plugin());
        }
        Ok(value)
    }

    /// Runs a mutation against the current host, guarded by the generation it starts under.
    fn mutate<T>(
        &self,
        activation: &Activation,
        op: impl FnOnce(&mut HostState) -> BridgeResult<T>,
    ) -> BridgeResult<T> {
        let ticket = self.picker_ticket(activation)?;
        self.guarded(ticket, op)
    }

    /// Stores a picked package for preview. `ticket` comes from `picker_ticket`, taken before the
    /// dialog opened; a teardown since then makes this refuse.
    pub(crate) fn preview(
        &self,
        activation: &Activation,
        ticket: u64,
        path: &Path,
        zip: bool,
    ) -> BridgeResult<InstallPreview> {
        // Re-ensure, so a session that ended during the dialog is refused rather than rebuilt.
        self.with_host(activation, |_| Ok(()))?;
        self.guarded(ticket, |_| Ok(()))?;
        if !zip {
            return Err(BridgeError::new(
                "plugin-invalid-package",
                "The plugin package is not valid.",
            ));
        }
        let bytes = read_bounded(path, MAX_PACKAGE_BYTES)?;
        let signature = read_bounded(&sidecar(path, ".sig"), 128)?;
        let signature = std::str::from_utf8(&signature).map_err(|_| {
            BridgeError::new("plugin-invalid-package", "The plugin package is not valid.")
        })?;
        let key = match read_regular_bounded(&sidecar(path, ".pub"), 4096) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => {
                return Err(BridgeError::new(
                    "plugin-invalid-package",
                    "The plugin package is not valid.",
                ))
            }
        };
        let key = match key.as_deref() {
            Some(bytes) => std::str::from_utf8(bytes).map_err(|_| {
                BridgeError::new("plugin-invalid-package", "The plugin package is not valid.")
            })?,
            None => peppy_plugin_signature::PEPPY_PUBLISHER_KEY_PEM,
        };
        self.guarded(ticket, |state| {
            let (preview, downgrade) = {
                let store = state.store_mut()?;
                let preview = store
                    .preview_signed_local_zip(&bytes, key, signature)
                    .map_err(package_error)?;
                let downgrade = store
                    .pending_downgrade_from(&preview.preview_id)
                    .map_err(package_error)?
                    .is_some();
                (preview, downgrade)
            };
            if downgrade {
                let session = state
                    .session
                    .as_ref()
                    .and_then(Weak::upgrade)
                    .ok_or_else(stale_plugin)?;
                let _gate = session
                    .try_lock_read_authority()
                    .map_err(|_| stale_plugin())?;
                let authority = downgrade_authority(&session)?;
                let store = state.store.as_ref().ok_or_else(unavailable)?;
                state
                    .downgrade_previews
                    .retain(|id, _| store.pending_preview(id).is_ok());
                state
                    .downgrade_previews
                    .insert(preview.preview_id.clone(), authority);
            }
            Ok(preview)
        })
    }

    pub(crate) fn prepare_install(
        &self,
        activation: &Activation,
        preview_id: &str,
    ) -> BridgeResult<InstallTicket> {
        self.with_host(activation, |state| {
            let mut preview = state
                .store_ref()?
                .pending_preview(preview_id)
                .map_err(package_error)?;
            if let Some(link) = state.preview_links.get(preview_id).cloned() {
                mark_link(state.store_ref()?, &mut preview, link)?;
            }
            let previous_identity = state
                .store_ref()?
                .pending_previous_identity(preview_id)
                .map_err(package_error)?;
            let had_previous = previous_identity.is_some();
            let (signer_before, previous) = previous_identity.unwrap_or_default();
            let source_checks = previous.as_ref().is_none_or(|link| link.check_updates);
            let source_before = previous.map(|link| link.url);
            let signer = state
                .store_ref()?
                .pending_signer(preview_id)
                .map_err(package_error)?;
            let downgrade_from = state
                .store_ref()?
                .pending_downgrade_from(preview_id)
                .map_err(package_error)?;
            let downgrade_authority = if downgrade_from.is_some() {
                let session = state
                    .session
                    .as_ref()
                    .and_then(Weak::upgrade)
                    .ok_or_else(stale_plugin)?;
                let _gate = session
                    .try_lock_read_authority()
                    .map_err(|_| stale_plugin())?;
                let current = downgrade_authority(&session)?;
                let issued = state
                    .downgrade_previews
                    .remove(preview_id)
                    .ok_or_else(stale_plugin)?;
                if current != issued {
                    return Err(stale_plugin());
                }
                Some(issued)
            } else {
                None
            };
            let developer_epoch = if signer.is_none() {
                let epoch = state.developer_previews.get(preview_id).copied();
                if !state.developer_folders || epoch != Some(state.developer_epoch) {
                    return Err(package_error(PackageError::PreviewExpired));
                }
                epoch
            } else {
                None
            };
            if downgrade_from.is_some()
                || developer_epoch.is_some()
                || signer_before.as_deref() != signer.as_deref()
            {
                preview.requires_approval = true;
            }
            let signer = signer.unwrap_or_default();
            let store = state.store.as_ref().ok_or_else(unavailable)?;
            state
                .reserved_previews
                .retain(|id| store.pending_preview(id).is_ok());
            if !state.reserved_previews.insert(preview_id.to_owned()) {
                return Err(package_error(PackageError::PreviewExpired));
            }
            Ok(InstallTicket {
                generation: state.generation,
                preview,
                source_before,
                had_previous,
                source_checks,
                signer_before,
                signer,
                developer_epoch,
                downgrade_from,
                downgrade_authority,
            })
        })
    }

    pub(crate) fn commit_install(
        &self,
        approval: AuthorizedInstall,
    ) -> BridgeResult<PluginSummary> {
        let ticket = approval.0;
        self.guarded(ticket.generation, |state| {
            if let Some(epoch) = ticket.developer_epoch {
                if !state.developer_folders
                    || state.developer_epoch != epoch
                    || state.developer_previews.remove(&ticket.preview.preview_id) != Some(epoch)
                {
                    return Err(stale_plugin());
                }
            }
            let session = state
                .session
                .as_ref()
                .and_then(Weak::upgrade)
                .ok_or_else(stale_plugin)?;
            let _authority = session
                .try_lock_read_authority()
                .map_err(|_| stale_plugin())?;
            if !is_live(&session) {
                return Err(stale_plugin());
            }
            if let Some(expected) = &ticket.downgrade_authority {
                if &downgrade_authority(&session)? != expected {
                    return Err(stale_plugin());
                }
            }
            let id = &ticket.preview.manifest.id;
            // Any install gives the plugin authority again, so the regrant check runs first.
            state.clear_before_regrant(id)?;
            // The source the approval named. The store's transaction refuses a change to the
            // authenticated preview baseline, so the record's own link is not read here: a damaged
            // installed plugin has no readable link, and its repair must still be able to commit.
            let previous = ticket.source_before.as_ref().map(|url| PluginLink {
                url: url.clone(),
                check_updates: ticket.source_checks,
            });
            let source = install_source(&ticket.preview, previous.as_ref());
            // Both install forms retire the running instance through the shared mutation wrapper.
            let (entry, retired) = state.registry_mutation(id, |store, retire| {
                if ticket.downgrade_from.is_some() {
                    store.install_approved_local_downgrade(&ticket.preview.preview_id, retire)
                } else {
                    store.install_with_source(&ticket.preview.preview_id, source, retire)
                }
            })?;
            if previous.as_ref().map(|link| &link.url) != entry.link.as_ref().map(|link| &link.url)
            {
                state.cancel_automatic(id);
                // The cache of the previous source is never used again.
                if let Some(cache) = state.updates.as_mut() {
                    cache.forget(id);
                    let _ = cache.save();
                }
            }
            if retired && entry.enabled && entry.approved {
                state.start(&entry.manifest.id);
            }
            Ok(state.summary(&entry))
        })
    }

    #[cfg(test)]
    pub(crate) fn install(
        &self,
        activation: &Activation,
        preview_id: &str,
    ) -> BridgeResult<PluginSummary> {
        let ticket = self.prepare_install(activation, preview_id)?;
        self.commit_install(ticket.resolve_confirmation(true)?)
    }

    pub(crate) fn set_enabled(
        &self,
        activation: &Activation,
        plugin_id: &str,
        enabled: bool,
    ) -> BridgeResult<PluginSummary> {
        self.mutate(activation, |state| {
            if enabled {
                state.clear_before_regrant(plugin_id)?;
            }
            state.registry_mutation(plugin_id, |store, retire| {
                store.set_enabled_with(plugin_id, enabled, retire)
            })?;
            let entry = state.entry(plugin_id)?;
            if entry.enabled && entry.approved {
                state.start(plugin_id);
            }
            Ok(state.summary(&entry))
        })
    }

    pub(crate) fn reload(
        &self,
        activation: &Activation,
        plugin_id: &str,
    ) -> BridgeResult<PluginSummary> {
        self.mutate(activation, |state| {
            let entry = state.entry(plugin_id)?;
            // The running instance is retired without any registry change. It still goes through the
            // shared wrapper, so reconciliation is armed and the plugin's sets settle under its gate.
            state.registry_mutation(plugin_id, |_store, retire| {
                retire();
                Ok::<(), PackageError>(())
            })?;
            if entry.enabled && entry.approved {
                state.start(plugin_id);
            }
            Ok(state.summary(&entry))
        })
    }

    pub(crate) fn remove(&self, activation: &Activation, plugin_id: &str) -> BridgeResult<()> {
        self.mutate(activation, |state| {
            state.entry(plugin_id)?;
            state.cancel_automatic(plugin_id);
            state.registry_mutation(plugin_id, |store, retire| {
                store.remove_with(plugin_id, retire)
            })?;
            if let Some(updates) = state.updates.as_mut() {
                updates.forget(plugin_id);
                let _ = updates.save();
            }
            let plugin_dir = state.plugin_dir(plugin_id)?;
            storage::delete_plugin_folder(&plugin_dir)
                .map_err(|_| BridgeError::new("plugin-storage", "Plugin storage is unavailable."))
        })
    }

    pub(crate) fn bind_app(&self, app: tauri::AppHandle) {
        *self.app.lock().unwrap_or_else(PoisonError::into_inner) = Some(app);
    }

    /// Tells the renderer that plugin summaries changed. Never called with the state lock held.
    fn notify_changed(&self) {
        let app = self
            .app
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(app) = app {
            let _ = app.emit_to(crate::tray::MAIN, CHANGED_EVENT, ());
        }
    }

    #[cfg(test)]
    pub(crate) fn set_link_client(&self, client: LinkClient) {
        *self.links.lock().unwrap_or_else(PoisonError::into_inner) = Some(client);
    }

    fn link_client(&self) -> BridgeResult<LinkClient> {
        self.links
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(|| LinkError::DownloadFailed.into())
    }

    /// Runs `op` on a blocking thread with its own handle to the host, as the commands do.
    async fn off_thread<T: Send + 'static>(
        &self,
        op: impl FnOnce(&Host) -> BridgeResult<T> + Send + 'static,
    ) -> BridgeResult<T> {
        let host = self.this.upgrade().ok_or_else(unavailable)?;
        blocking(move || op(&host)).await
    }

    /// Binds the session and reserves `request_id` for its generation in one step. A duplicate
    /// active id, a full host and an invalid id are refused. A cancel that arrived first cancels
    /// the reservation before any request starts.
    fn reserve_download(
        &self,
        activation: &Activation,
        request_id: &str,
    ) -> BridgeResult<Download> {
        validate_request_id(request_id)?;
        let host = self.this.upgrade().ok_or_else(unavailable)?;
        let request_id = request_id.to_owned();
        self.with_host(activation, |state| {
            if state.downloads.contains_key(&request_id) {
                return Err(invalid_request());
            }
            if state.downloads.len() >= MAX_ACTIVE_DOWNLOADS {
                return Err(BridgeError::new(
                    "plugin-busy",
                    "Peppy is already getting several plugins. Try again in a moment.",
                ));
            }
            let generation = state.generation;
            let token = CancellationToken::new();
            if state.take_early_cancel(&request_id, generation, now_ms()) {
                token.cancel();
            }
            state.next_serial += 1;
            let serial = state.next_serial;
            state.downloads.insert(
                request_id.clone(),
                Registration {
                    serial,
                    token: token.clone(),
                },
            );
            Ok(Download {
                host,
                request_id,
                serial,
                generation,
                token,
            })
        })
    }

    async fn reserve_on_thread(
        &self,
        activation: &Activation,
        request_id: &str,
    ) -> BridgeResult<Download> {
        let (act, id) = (activation.clone(), request_id.to_owned());
        self.off_thread(move |host| host.reserve_download(&act, &id))
            .await
    }

    /// Cancels a link request. A request that has not reserved its id yet is remembered briefly,
    /// so an immediate Cancel still stops it. Unknown and invalid ids are ignored.
    pub(crate) fn cancel_download(
        &self,
        activation: &Activation,
        request_id: &str,
    ) -> BridgeResult<()> {
        self.with_host(activation, |state| {
            if validate_request_id(request_id).is_err() {
                return Ok(());
            }
            if let Some(registration) = state.downloads.get(request_id) {
                registration.token.cancel();
                return Ok(());
            }
            let generation = state.generation;
            state.remember_early_cancel(request_id, generation, now_ms());
            Ok(())
        })
    }

    /// The folder link downloads are staged in: the bound binding's folder.
    fn download_dir(&self, activation: &Activation) -> BridgeResult<PathBuf> {
        self.with_host(activation, |state| {
            let dir = state.binding_dir()?;
            std::fs::create_dir_all(&dir).map_err(|_| unavailable())?;
            Ok(dir)
        })
    }

    async fn dir_on_thread(&self, activation: &Activation) -> BridgeResult<PathBuf> {
        let act = activation.clone();
        self.off_thread(move |host| host.download_dir(&act)).await
    }

    /// The session's ticket and the link target of an installed plugin, read on a blocking thread.
    async fn link_ticket(
        &self,
        activation: &Activation,
        plugin_id: &str,
    ) -> BridgeResult<(u64, LinkTarget)> {
        let (act, id) = (activation.clone(), plugin_id.to_owned());
        self.off_thread(move |host| {
            let ticket = host.picker_ticket(&act)?;
            let target = host.link_target(ticket, &id)?;
            Ok((ticket, target))
        })
        .await
    }

    /// Resolves a GitHub link to its newest release and previews it. `None` when cancelled.
    pub(crate) async fn resolve_link(
        &self,
        activation: &Activation,
        url: &str,
        request_id: &str,
    ) -> BridgeResult<Option<InstallPreview>> {
        let link = links::parse(url)?;
        let client = self.link_client()?;
        let download = self.reserve_on_thread(activation, request_id).await?;
        let dir = self.dir_on_thread(activation).await?;
        let Some(release) = cancellable(&download.token, client.resolve(&link, None))
            .await
            .transpose()?
        else {
            return Ok(None);
        };
        let resolved = Resolved {
            ticket: download.generation,
            release,
            link,
            update_of: None,
            expected_source: None,
            token: download.token.clone(),
        };
        self.preview_release(&download, &client, &dir, resolved)
            .await
    }

    /// Downloads an installed link plugin's offered release, or its newest one, as an update.
    /// The installed source is fenced: a switch while downloading refuses the preview. `None` when
    /// cancelled.
    pub(crate) async fn fetch_update(
        &self,
        activation: &Activation,
        plugin_id: &str,
        request_id: &str,
    ) -> BridgeResult<Option<InstallPreview>> {
        let client = self.link_client()?;
        let download = self.reserve_on_thread(activation, request_id).await?;
        let ticket = download.generation;
        let id = plugin_id.to_owned();
        let target = self
            .off_thread(move |host| host.link_target(ticket, &id))
            .await?;
        let dir = self.dir_on_thread(activation).await?;
        let pinned = target.offered.as_ref().map(|offer| offer.version.clone());
        let Some(release) = cancellable(
            &download.token,
            client.resolve(&target.link, pinned.as_deref()),
        )
        .await
        .transpose()?
        else {
            return Ok(None);
        };
        let resolved = Resolved {
            ticket,
            release,
            link: target.link,
            update_of: Some(plugin_id.to_owned()),
            expected_source: Some(target.url),
            token: download.token.clone(),
        };
        self.preview_release(&download, &client, &dir, resolved)
            .await
    }

    /// **Check now**: asks GitHub for the newest release and returns any error to the caller.
    pub(crate) async fn check_updates(
        &self,
        activation: &Activation,
        plugin_id: &str,
    ) -> BridgeResult<PluginSummary> {
        let (ticket, target) = self.link_ticket(activation, plugin_id).await?;
        let cancel = self
            .off_thread(move |host| host.schedule_token(ticket))
            .await?;
        let Some((summary, changed)) = self.check_link(ticket, &target, &cancel, false).await?
        else {
            return Err(stale_plugin());
        };
        if changed {
            self.notify_changed();
        }
        Ok(summary)
    }

    /// Turns a link's update checks on or off. Off clears the offer. On starts one background check
    /// that the session's teardown also cancels.
    pub(crate) fn set_update_checks(
        &self,
        activation: &Activation,
        plugin_id: &str,
        enabled: bool,
    ) -> BridgeResult<PluginSummary> {
        let ticket = self.picker_ticket(activation)?;
        let summary = self.guarded(ticket, |state| {
            let entry = state.entry(plugin_id)?;
            if entry.link.is_none() {
                return Err(not_link());
            }
            state
                .store_mut()?
                .set_check_updates(plugin_id, enabled)
                .map_err(package_error)?;
            if !enabled {
                state.cancel_automatic(plugin_id);
                if let Some(cache) = state.updates.as_mut() {
                    if cache.clear_available(plugin_id) {
                        let _ = cache.save();
                    }
                }
            }
            let entry = state.entry(plugin_id)?;
            Ok(state.summary(&entry))
        })?;
        if enabled {
            self.spawn_check(ticket, plugin_id.to_owned());
        }
        Ok(summary)
    }

    /// Runs one check of a link plugin that the person just turned on, in the background.
    fn spawn_check(&self, ticket: u64, plugin_id: String) {
        let Some(host) = self.this.upgrade() else {
            return;
        };
        tauri::async_runtime::spawn(async move {
            if host.run_toggled_check(ticket, plugin_id).await {
                host.notify_changed();
            }
        });
    }

    /// The toggle-on check. It reads the target under `ticket`, then runs one automatic check that
    /// re-validates the opt-in and the source before any request. Returns whether the cache changed.
    async fn run_toggled_check(&self, ticket: u64, plugin_id: String) -> bool {
        let Ok(target) = self
            .off_thread(move |host| host.link_target(ticket, &plugin_id))
            .await
        else {
            return false;
        };
        Self::log_automatic(&self.automatic_check(ticket, &target).await)
    }

    /// Logs a failed automatic check by its code. Routine outcomes (cancellation, stale results)
    /// are silent. Returns whether the cache changed.
    fn log_automatic(result: &BridgeResult<Option<(PluginSummary, bool)>>) -> bool {
        match result {
            Ok(Some((_, changed))) => *changed,
            Ok(None) => false,
            Err(error) if error.code == "plugin-stale" => false,
            Err(error) => {
                eprintln!("peppy: plugin update check failed: {}", error.code);
                false
            }
        }
    }

    /// One automatic check of `target`, for the session `generation` names. The check runs under
    /// its own token, a child of the session's schedule token. Turning the opt-in off, changing the
    /// source, or ending the session cancels it. The opt-in and the source are re-read from the
    /// sealed record immediately before the request.
    async fn automatic_check(
        &self,
        generation: u64,
        target: &LinkTarget,
    ) -> BridgeResult<Option<(PluginSummary, bool)>> {
        let id = target.id.clone();
        let Ok(Some((serial, cancel))) = self
            .off_thread(move |host| Ok(host.begin_automatic(generation, &id)))
            .await
        else {
            return Ok(None);
        };
        let (id, url) = (target.id.clone(), target.url.clone());
        let allowed = self
            .off_thread(move |host| Ok(host.automatic_allowed(generation, &id, &url)))
            .await
            .unwrap_or(false);
        let result = if allowed {
            self.check_link(generation, target, &cancel, true).await
        } else {
            Ok(None)
        };
        let id = target.id.clone();
        let _ = self
            .off_thread(move |host| {
                host.end_automatic(&id, serial);
                Ok(())
            })
            .await;
        result
    }

    /// Registers an automatic check under a child of the session's schedule token. `None` when the
    /// session is not the bound one or has no schedule.
    fn begin_automatic(
        &self,
        generation: u64,
        plugin_id: &str,
    ) -> Option<(u64, CancellationToken)> {
        let mut state = self.lock();
        if state.generation != generation || !state.session_is_live() {
            return None;
        }
        let token = state.schedule.as_ref()?.child_token();
        state.next_serial += 1;
        let serial = state.next_serial;
        if let Some(previous) = state.automatic.insert(
            plugin_id.to_owned(),
            Automatic {
                serial,
                token: token.clone(),
            },
        ) {
            previous.token.cancel();
        }
        Some((serial, token))
    }

    /// Forgets an automatic check's registration, if it is still the registered one.
    fn end_automatic(&self, plugin_id: &str, serial: u64) {
        let mut state = self.lock();
        if state
            .automatic
            .get(plugin_id)
            .is_some_and(|automatic| automatic.serial == serial)
        {
            state.automatic.remove(plugin_id);
        }
    }

    /// Whether `plugin_id` still has automatic checks on, from `url`, in `generation`. Read from the
    /// sealed record, immediately before any request.
    fn automatic_allowed(&self, generation: u64, plugin_id: &str, url: &str) -> bool {
        let state = self.lock();
        state.generation == generation
            && state.session_is_live()
            && state
                .store
                .as_ref()
                .and_then(|store| store.link(plugin_id).ok().flatten())
                .is_some_and(|link| link.check_updates && link.url == url)
    }

    /// One scheduled pass: checks every due link plugin, unless teardown stops it first. Each
    /// target is re-validated before its request. Failures only log.
    async fn run_background_checks(&self, generation: u64) {
        let Ok(Some(cancel)) = self
            .off_thread(move |host| Ok(host.schedule_token_for(generation)))
            .await
        else {
            return;
        };
        let now = now_ms();
        let targets = self
            .off_thread(move |host| Ok(host.due_checks(generation, now)))
            .await
            .unwrap_or_default();
        let mut changed = false;
        for target in &targets {
            if cancel.is_cancelled() {
                break;
            }
            changed |= Self::log_automatic(&self.automatic_check(generation, target).await);
        }
        if changed {
            self.notify_changed();
        }
    }

    /// Downloads a resolved release into a staged file, previews it, and removes the file. `None`
    /// when the request is cancelled.
    async fn preview_release(
        &self,
        download: &Download,
        client: &LinkClient,
        dir: &Path,
        resolved: Resolved,
    ) -> BridgeResult<Option<InstallPreview>> {
        let metadata = match client
            .signing_metadata(&resolved.link, &resolved.release, true, &download.token)
            .await
        {
            Ok(metadata) => metadata,
            Err(_) => {
                client
                    .signing_metadata(&resolved.link, &resolved.release, false, &download.token)
                    .await?
            }
        };
        let Some(metadata) = metadata else {
            return Ok(None);
        };
        let staged = Staged::new(dir);
        if !client
            .download(&resolved.release, staged.path(), &download.token)
            .await?
        {
            return Ok(None);
        }
        let path = staged.path().to_path_buf();
        let host = self.this.upgrade().ok_or_else(unavailable)?;
        blocking(move || host.link_preview(resolved, &path, metadata)).await
    }

    /// Previews a staged release and attaches its link. It never writes the sealed record: a source
    /// change is marked for native approval and recorded by the commit. The request token is checked
    /// before the preview is staged, so a cancelled request stages nothing. For an update, the id and
    /// version must match the installed plugin, and its source must still be the one the update
    /// started from.
    fn link_preview(
        &self,
        resolved: Resolved,
        path: &Path,
        metadata: SigningMetadata,
    ) -> BridgeResult<Option<InstallPreview>> {
        let Resolved {
            ticket,
            release,
            link,
            update_of,
            expected_source,
            token,
        } = resolved;
        self.guarded(ticket, |state| {
            let store = state.store.as_mut().ok_or_else(unavailable)?;
            if let (Some(id), Some(expected)) = (&update_of, &expected_source) {
                let current = store.link(id).ok().flatten().map(|link| link.url);
                if current.as_deref() != Some(expected.as_str()) {
                    return Err(stale_plugin());
                }
            }
            if token.is_cancelled() {
                return Ok(None);
            }
            let bytes = read_bounded(path, MAX_PACKAGE_BYTES)?;
            let key = metadata
                .publisher_pem
                .as_deref()
                .unwrap_or(peppy_plugin_signature::PEPPY_PUBLISHER_KEY_PEM);
            let mut preview = store
                .preview_signed_zip(&bytes, key, &metadata.signature)
                .map_err(package_error)?;
            let id = preview.manifest.id.clone();
            if update_of.as_ref().is_some_and(|expected| *expected != id) {
                return Err(BridgeError::new(
                    "plugin-id-mismatch",
                    "The newest release is for a different plugin.",
                ));
            }
            if preview.manifest.version != release.version {
                return Err(match update_of {
                    Some(_) => BridgeError::new(
                        "plugin-version-mismatch",
                        "The release's version does not match its tag.",
                    ),
                    None => BridgeError::new(
                        "plugin-invalid-package",
                        "The plugin package is not valid.",
                    ),
                });
            }
            let install = InstallLink {
                url: link.canonical(),
                tag: release.tag.clone(),
            };
            // A preview never writes the sealed record. A source change, including a same-tree
            // file-to-link change, is marked for native approval and recorded by the commit.
            mark_link(store, &mut preview, install.clone())?;
            state
                .preview_links
                .retain(|pending, _| store.pending_preview(pending).is_ok());
            state
                .preview_links
                .insert(preview.preview_id.clone(), install);
            if update_of.is_some() && preview.kind == InstallKind::Same {
                if let Some(cache) = state.updates.as_mut() {
                    if cache.clear_available(&id) {
                        let _ = cache.save();
                    }
                }
            }
            Ok(Some(preview))
        })
    }

    /// The installed link plugin's target. Refuses a plugin that was not added from a link.
    fn link_target(&self, ticket: u64, plugin_id: &str) -> BridgeResult<LinkTarget> {
        self.guarded(ticket, |state| {
            let entry = state.entry(plugin_id)?;
            let Some(link) = entry.link.clone() else {
                return Err(not_link());
            };
            let parsed = links::parse(&link.url)?;
            let offered = offered_update(
                state.updates.as_ref(),
                plugin_id,
                &entry.manifest.version,
                &link,
            );
            Ok(LinkTarget {
                id: plugin_id.to_owned(),
                url: link.url,
                link: parsed,
                offered,
            })
        })
    }

    /// The session's schedule token, for the bound session.
    fn schedule_token(&self, ticket: u64) -> BridgeResult<CancellationToken> {
        self.guarded(ticket, |state| {
            state.schedule.clone().ok_or_else(unavailable)
        })
    }

    /// Asks GitHub for the newest release of a link plugin and records the result. Returns `None`
    /// when `cancel` ends first, so nothing is recorded or requested after teardown. A failed
    /// check leaves the cache alone. Returns the summary and whether the cache changed.
    async fn check_link(
        &self,
        ticket: u64,
        target: &LinkTarget,
        cancel: &CancellationToken,
        automatic: bool,
    ) -> BridgeResult<Option<(PluginSummary, bool)>> {
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let client = self.link_client()?;
        let Some(release) = cancellable(cancel, client.resolve(&target.link, None)).await else {
            return Ok(None);
        };
        let host = self.this.upgrade().ok_or_else(unavailable)?;
        let (target, cancel, now) = (target.clone(), cancel.clone(), now_ms());
        blocking(move || host.record_check(ticket, &target, release, now, &cancel, automatic)).await
    }

    fn record_check(
        &self,
        ticket: u64,
        target: &LinkTarget,
        release: Result<ResolvedRelease, LinkError>,
        now_ms: u64,
        cancel: &CancellationToken,
        automatic: bool,
    ) -> BridgeResult<Option<(PluginSummary, bool)>> {
        self.guarded(ticket, |state| {
            let release = release?;
            if cancel.is_cancelled() {
                return Ok(None);
            }
            let entry = state.entry(&target.id)?;
            if entry.link.as_ref().map(|link| link.url.as_str()) != Some(target.url.as_str()) {
                return Err(stale_plugin());
            }
            if automatic && !entry.link.as_ref().is_some_and(|link| link.check_updates) {
                return Ok(None);
            }
            let available =
                updates::is_newer(&release.version, &entry.manifest.version).then(|| Available {
                    version: release.version.clone(),
                    tag: release.tag.clone(),
                });
            let cache = state.updates.as_mut().ok_or_else(unavailable)?;
            let before = cache.check_for(&target.id, &target.url).cloned();
            cache.record(&target.id, &target.url, iso_utc(now_ms), available);
            let changed = cache.check_for(&target.id, &target.url) != before.as_ref();
            let _ = cache.save();
            Ok(Some((state.summary(&entry), changed)))
        })
    }

    /// The link plugins whose check is due at `now_ms`, for the session `generation` names. Each
    /// check is read against the source the plugin's sealed link names.
    fn due_checks(&self, generation: u64, now_ms: u64) -> Vec<LinkTarget> {
        let state = self.lock();
        if state.generation != generation || !state.session_is_live() {
            return Vec::new();
        }
        let (Some(store), Some(cache)) = (state.store.as_ref(), state.updates.as_ref()) else {
            return Vec::new();
        };
        let Ok(entries) = store.list() else {
            return Vec::new();
        };
        entries
            .into_iter()
            .filter_map(|entry| {
                let link = entry.link?;
                if !link.check_updates {
                    return None;
                }
                let id = entry.manifest.id;
                let last = cache
                    .check_for(&id, &link.url)
                    .and_then(|check| updates::parse_timestamp(&check.last_checked_at));
                if !updates::is_due(last, now_ms) {
                    return None;
                }
                let parsed = links::parse(&link.url).ok()?;
                Some(LinkTarget {
                    id,
                    url: link.url,
                    link: parsed,
                    offered: None,
                })
            })
            .collect()
    }

    /// The schedule token of `generation`, while that session is bound.
    fn schedule_token_for(&self, generation: u64) -> Option<CancellationToken> {
        let state = self.lock();
        if state.generation != generation || !state.session_is_live() {
            return None;
        }
        state.schedule.clone()
    }

    /// Runs `render` for one call. Nothing is published unless the admission is still current
    /// after the guest returns and after the image rewrite.
    pub(crate) fn render(
        &self,
        activation: &Activation,
        plugin_id: &str,
        context: RenderContext,
    ) -> BridgeResult<PluginRenderResult> {
        let admission = match self.admit(activation, plugin_id)? {
            Ok(admission) => admission,
            Err(refusal) => return Ok(refusal.render()),
        };
        self.pause(Point::Admitted);
        if let Some(conversation) = &context.conversation_id {
            self.disclose(&admission, conversation);
        }
        let sandbox = Arc::clone(&admission.running.sandbox);
        let result = run_turn(
            &admission.broker,
            &admission.running,
            CallPhase::Render,
            || sandbox.render(GENERATION, context),
        );
        self.pause(Point::Guest);
        if let PluginRenderResult::Stopped { reason } = result {
            return Ok(if self.stop_if_current(plugin_id, &admission, reason) {
                PluginRenderResult::Stopped { reason }
            } else {
                stale_render()
            });
        }
        if !self.current(plugin_id, &admission) {
            return Ok(stale_render());
        }
        let published = match result {
            PluginRenderResult::Ok { mut tree } => {
                match assets::rewrite_image_sources(&mut tree, &admission.running.files) {
                    Ok(()) => {
                        self.pause(Point::Rewritten);
                        PluginRenderResult::Ok { tree }
                    }
                    Err(_) => PluginRenderResult::Error {
                        code: PluginErrorCode::InvalidOutput,
                        message: FAILED_MESSAGE.to_owned(),
                    },
                }
            }
            PluginRenderResult::Error { code, .. } => PluginRenderResult::Error {
                code,
                message: FAILED_MESSAGE.to_owned(),
            },
            PluginRenderResult::Stopped { reason } => PluginRenderResult::Stopped { reason },
        };
        Ok(if self.current(plugin_id, &admission) {
            published
        } else {
            stale_render()
        })
    }

    /// Runs one action. A panel event (any event) goes to `action`; an eventless message action
    /// goes to `run`. A message action carries its scoped message, which only the host places on
    /// the RenderContext, from a `PluginSafeMessage`.
    pub(crate) fn action(
        &self,
        activation: &Activation,
        plugin_id: &str,
        mut context: RenderContext,
        message: Option<PluginSafeMessage>,
        event: Option<UiEvent>,
    ) -> BridgeResult<PluginActionResult> {
        let failed = |code| PluginActionResult::Error {
            code,
            message: FAILED_MESSAGE.to_owned(),
        };
        if let Some(code) = shape_refusal(context.surface.kind, message.is_some(), event.is_some())
        {
            return Ok(failed(code));
        }
        context.message = message.map(PluginSafeMessage::into_plugin);
        let composer = context.surface.kind == SurfaceKind::ComposerAction;
        let admission = match self.admit(activation, plugin_id)? {
            Ok(admission) => admission,
            Err(refusal) => return Ok(refusal.action()),
        };
        self.pause(Point::Admitted);
        if let Some(conversation) = &context.conversation_id {
            self.disclose(&admission, conversation);
        }
        let sandbox = Arc::clone(&admission.running.sandbox);
        let result = run_turn(
            &admission.broker,
            &admission.running,
            CallPhase::Action,
            || match event {
                Some(event) => sandbox.action(GENERATION, context, event),
                None => sandbox.run(GENERATION, context),
            },
        );
        self.pause(Point::Guest);
        if let PluginActionResult::Stopped { reason } = result {
            return Ok(if self.stop_if_current(plugin_id, &admission, reason) {
                PluginActionResult::Stopped { reason }
            } else {
                stale_action()
            });
        }
        if !self.current(plugin_id, &admission) {
            return Ok(stale_action());
        }
        let published = match result {
            PluginActionResult::Ok { result } => {
                let allowed = match &result {
                    ActionResult::Insert { .. } | ActionResult::Attach { .. } => composer,
                    ActionResult::Open { conversation_id } => {
                        self.discloses(&admission, conversation_id)
                    }
                    _ => true,
                };
                if !allowed {
                    failed(PluginErrorCode::InvalidOutput)
                } else {
                    let mut result = result;
                    let rewritten = match &mut result {
                        ActionResult::Render { tree } => {
                            assets::rewrite_image_sources(tree, &admission.running.files).is_ok()
                        }
                        _ => true,
                    };
                    if rewritten {
                        self.pause(Point::Rewritten);
                        PluginActionResult::Ok { result }
                    } else {
                        failed(PluginErrorCode::InvalidOutput)
                    }
                }
            }
            PluginActionResult::Error { code, .. } => failed(code),
            PluginActionResult::Stopped { reason } => PluginActionResult::Stopped { reason },
        };
        Ok(if self.current(plugin_id, &admission) {
            published
        } else {
            stale_action()
        })
    }
}

impl HostState {
    fn session_is_live(&self) -> bool {
        self.session
            .as_ref()
            .and_then(Weak::upgrade)
            .is_some_and(|session| is_live(&session))
    }

    /// The live session's data, or the test seam when a test installed one.
    fn data_source(&self, activation: &Activation) -> Arc<dyn PluginDataSource> {
        #[cfg(test)]
        {
            if let Some(data) = &self.test_data {
                return Arc::clone(data);
            }
        }
        Arc::new(SessionDataSource::new(Arc::clone(&activation.session)))
    }

    fn is_for(&self, session: &Arc<Session>) -> bool {
        self.session
            .as_ref()
            .is_some_and(|current| current.ptr_eq(&Arc::downgrade(session)))
    }

    fn ensure(&mut self, activation: &Activation, this: &Weak<Host>) -> BridgeResult<()> {
        // A cancelled or revoked session ends its plugins for good; it is never rebuilt.
        if !is_live(&activation.session) {
            return Err(BridgeError::no_session());
        }
        let lock_path =
            storage::host_lock_path(&activation.plugins_root).map_err(|_| unavailable())?;
        match &self.host_lock {
            Some((held_path, _)) if *held_path != lock_path => return Err(unavailable()),
            Some(_) => {}
            None => {
                let file = storage::acquire_host_lock(&lock_path).map_err(|_| unavailable())?;
                self.host_lock = Some((lock_path, file));
            }
        }
        if self.is_for(&activation.session) {
            return Ok(());
        }
        self.teardown();
        // Old leases are cancelled. Wait for writes that already passed their lease check so
        // the new host's first sweep sees their rows.
        self.pause(Point::Settling);
        self.phone_gates.drain();
        activation.session.plugin_fence.bind(this.clone());
        let binding = binding_key(&activation.session);
        let root = secure_store::plugin_storage_root(&*activation.secrets)?;
        let profile = activation
            .session
            .client
            .active_key_profile()
            .map_err(core_error)?;
        let grant = *storage::derive_grant_key(&root, &binding);
        let freshness = ProtectedGrants {
            secrets: Arc::clone(&activation.secrets),
            binding: binding.clone(),
        };
        let store = PluginStore::open_protected_with_clock(
            &activation.plugins_root,
            &binding,
            grant,
            Box::new(freshness),
            self.store_clock(),
        )
        .map_err(package_error)?;
        self.session = Some(Arc::downgrade(&activation.session));
        self.broker = Some(Arc::new(
            Broker::new(self.data_source(activation)).with_phone(
                self.phone_port(&activation.session),
                Arc::clone(&self.phone_gates),
            ),
        ));
        self.phone_due = true;
        self.keys = Some(Keys {
            plugins_root: activation.plugins_root.clone(),
            binding,
            root,
            profile,
        });
        let installed: BTreeMap<String, String> = store
            .list()
            .map(|entries| {
                entries
                    .into_iter()
                    .filter_map(|entry| Some((entry.manifest.id, entry.link?.url)))
                    .collect()
            })
            .unwrap_or_default();
        self.store = Some(store);
        self.updates = Some(UpdateState::load(
            self.binding_dir()?.join(updates::FILE_NAME),
            &installed,
        ));
        let cancel = CancellationToken::new();
        if background_checks_allowed() {
            start_schedule(this.clone(), self.generation, cancel.clone());
        }
        self.schedule = Some(cancel);
        for plugin_id in self.enabled_ids()? {
            self.start(&plugin_id);
        }
        Ok(())
    }

    /// The vault behind phone rules: the test seam, or the session's client.
    fn phone_port(&self, session: &Arc<Session>) -> Arc<dyn PhoneRulesPort> {
        #[cfg(test)]
        {
            if let Some(port) = &self.test_phone {
                return Arc::clone(port);
            }
        }
        Arc::new(SessionPhoneRules::new(Arc::clone(session)))
    }

    /// Reports a settlement point to the test hook. Does nothing in production.
    fn pause(&self, point: Point) {
        if let Some(hook) = &self.hook {
            hook(point);
        }
    }

    /// The one wrapper for a registry mutation that may retire the plugin's instance. Reconciliation
    /// is armed before the mutation. Once the retirement may have run, the plugin is settled under its
    /// gate before control leaves this function: whether the mutation returns, returns an error, or
    /// unwinds. A settlement that itself unwinds is discarded, so the mutation's own result, or its own
    /// unwind, is what the caller sees. Returns the result and whether the instance was retired.
    fn registry_mutation<T>(
        &mut self,
        plugin_id: &str,
        mutation: impl FnOnce(&mut PluginStore, &mut dyn FnMut()) -> Result<T, PackageError>,
    ) -> BridgeResult<(T, bool)> {
        self.phone_due = true;
        let store = self.store.as_mut().ok_or_else(unavailable)?;
        let retired = Cell::new(false);
        let slots = &mut self.slots;
        let broker = &self.broker;
        let mut retire = || {
            retired.set(true);
            if let Some(Slot::Running(running)) = slots.remove(plugin_id) {
                if let Some(broker) = broker {
                    broker.retire(running.instance);
                }
            }
        };
        let outcome = catch_unwind(AssertUnwindSafe(|| mutation(store, &mut retire)));
        let retired = retired.get();
        if retired && catch_unwind(AssertUnwindSafe(|| self.settle_current(plugin_id))).is_err() {
            // The caught panic keeps the store outcome. It is still a failed cleanup: log it once.
            self.record_phone_failure();
        }
        match outcome {
            Ok(result) => Ok((result.map_err(package_error)?, retired)),
            Err(payload) => resume_unwind(payload),
        }
    }

    /// Records a failed settlement, scan or refusal. Returns `true` only on the transition into
    /// failure, the one time it is logged, as a fixed code with nothing about the plugin. The latch
    /// is cleared only by a complete reconciliation pass (`phone_sweep_completed`). The log write
    /// cannot panic, so logging never replaces the outcome in hand.
    fn record_phone_failure(&mut self) -> bool {
        let entered = !self.phone_failed;
        self.phone_failed = true;
        if entered {
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr(),
                "peppy: plugin phone rules cleanup failed: plugin-phone-rules-pending"
            );
        }
        entered
    }

    /// Clears the failure latch after a reconciliation pass completes without error.
    fn phone_sweep_completed(&mut self) {
        self.phone_failed = false;
    }

    /// The grants a plugin keeps phone rules under, read from the registry now. `Ok(None)` means the
    /// registry says it is not installed or not approved. `Err` means it could not say.
    fn authority(&self, plugin_id: &str) -> Result<Option<Grants>, ()> {
        let answer = self.store_ref().map_err(|_| ())?.approval(plugin_id);
        self.grants_for(answer)
    }

    /// The grants a plugin keeps phone rules under, from one registry answer, which carries the
    /// provenance of the record it was verified from. Switching developer folders off
    /// de-authorizes every developer-folder plugin, whatever the registry says.
    fn grants_for(&self, answer: Result<Approval, PackageError>) -> Result<Option<Grants>, ()> {
        let now = self.store_ref().map_err(|_| ())?.now_secs();
        authority_at(answer, self.developer_folders, now)
    }

    /// The clock the package store judges time with: the system clock, or the test seam.
    #[cfg(test)]
    fn store_clock(&self) -> Box<dyn Clock> {
        match &self.test_clock {
            Some(clock) => Box::new(SharedClock(Arc::clone(clock))),
            None => Box::new(SystemClock),
        }
    }

    #[cfg(not(test))]
    fn store_clock(&self) -> Box<dyn Clock> {
        Box::new(SystemClock)
    }

    /// Settles `plugin_id` against the registry's current state, under its gate. A failure is recorded.
    fn settle_current(&mut self, plugin_id: &str) -> Result<(), ()> {
        let Some(session) = self.session.as_ref().and_then(Weak::upgrade) else {
            self.record_phone_failure();
            return Err(());
        };
        let port = self.phone_port(&session);
        self.pause(Point::Settling);
        let gates = Arc::clone(&self.phone_gates);
        let settled = gates.serialize(plugin_id, || {
            let granted = self.authority(plugin_id)?;
            phone::settle(port.as_ref(), plugin_id, granted.as_ref()).map_err(|_| ())
        });
        if settled.is_err() {
            self.record_phone_failure();
        }
        settled
    }

    /// The checks that decide whether developer folders may come on. They run while the switch is still
    /// off, so every developer-folder row is decided against the state it was written under: a known debt
    /// is withdrawn, and a withdrawal that fails refuses. Changes no flag. Returns the enabled plugins to
    /// start once the flag is published.
    fn developer_regrant_preflight(&mut self) -> BridgeResult<Vec<String>> {
        let enabled = self.enabled_ids()?;
        let session = self
            .session
            .as_ref()
            .and_then(Weak::upgrade)
            .ok_or_else(stale_plugin)?;
        let port = self.phone_port(&session);
        let rows = port.written().map_err(|_| phone_rules_pending())?;
        let owners: BTreeSet<String> = rows.into_iter().map(|(_, owner)| owner).collect();
        let owner_refs: Vec<&str> = owners.iter().map(String::as_str).collect();
        let answers = self
            .store_ref()?
            .approvals(&owner_refs)
            .map_err(|_| unavailable())?;
        for (plugin_id, answer) in owners.iter().zip(answers) {
            if matches!(
                answer,
                Ok(Approval::Approved {
                    provenance: InstalledProvenance::DeveloperFolder,
                    ..
                })
            ) {
                self.clear_before_regrant(plugin_id)?;
            }
        }
        Ok(enabled)
    }

    /// Before a mutation that gives `plugin_id` authority again (enable, install, update), decides
    /// under the plugin's gate what its live sets owe. A refusal, or a withdrawal that fails, arms
    /// reconciliation and refuses the mutation, which has then changed nothing.
    fn clear_before_regrant(&mut self, plugin_id: &str) -> BridgeResult<()> {
        let Some(session) = self.session.as_ref().and_then(Weak::upgrade) else {
            return Ok(());
        };
        let port = self.phone_port(&session);
        self.pause(Point::Settling);
        let gates = Arc::clone(&self.phone_gates);
        let decision = gates.serialize(plugin_id, || {
            self.regrant_decision(port.as_ref(), plugin_id)
        });
        match decision {
            Ok(()) => Ok(()),
            Err(()) => {
                self.phone_due = true;
                self.record_phone_failure();
                Err(phone_rules_pending())
            }
        }
    }

    /// One decision for a regrant of `plugin_id`, made under its gate from one scan of this desktop's
    /// written sets. A live row for a plugin the registry positively does not authorize is withdrawn
    /// directly, without reading gateways or bodies. Otherwise each row is kept or withdrawn against
    /// the approved grants. `Err` refuses the regrant.
    fn regrant_decision(&self, port: &dyn PhoneRulesPort, plugin_id: &str) -> Result<(), ()> {
        let Ok(written) = port.written() else {
            return self.scan_failure();
        };
        let rows: Vec<String> = written
            .into_iter()
            .filter(|(_, owner)| owner == plugin_id)
            .map(|(gateway, _)| gateway)
            .collect();
        if rows.is_empty() {
            return Ok(());
        }
        let granted = match self.authority(plugin_id) {
            Ok(granted) => granted,
            // An unknown approval is no known debt. The settlement after the mutation decides.
            Err(()) => return Ok(()),
        };
        // A grant without phone:rules authorizes none of the rows, so they are withdrawn directly.
        let granted = granted.filter(|grants| grants.contains(&Permission::PhoneRules));
        let Some(granted) = granted else {
            for gateway in rows {
                port.withdraw(&gateway, plugin_id).map_err(|_| ())?;
            }
            return Ok(());
        };
        let Ok(gateways) = port.gateways() else {
            return Err(());
        };
        for gateway in rows {
            let known = gateways.iter().any(|known| known.id == gateway);
            let Ok(stored) = port.stored(&gateway, plugin_id) else {
                return Err(());
            };
            if !phone::keeps_set(known, stored.as_ref(), Some(&granted)) {
                port.withdraw(&gateway, plugin_id).map_err(|_| ())?;
            }
        }
        Ok(())
    }

    /// The outcome of a regrant whose initial scan could not be read: refused only while cleanup is owed.
    fn scan_failure(&self) -> Result<(), ()> {
        if self.phone_due {
            Err(())
        } else {
            Ok(())
        }
    }

    /// Withdraws every live set this desktop wrote that its plugin no longer authorizes. It runs only
    /// from host entry points that are not plugin admission, and it never fails its caller. The flag is
    /// cleared only when a whole pass completes without error, so a failure, or a panic midway, leaves
    /// reconciliation due.
    fn reconcile_phone(&mut self) {
        if !self.phone_due && !self.recheck_is_due() {
            return;
        }
        // A deadline-triggered attempt owes a settlement before its first fallible read.
        self.phone_due = true;
        let Some(session) = self.session.as_ref().and_then(Weak::upgrade) else {
            return;
        };
        let port = self.phone_port(&session);
        let rows = match port.written() {
            Ok(rows) => rows,
            Err(_) => {
                self.record_phone_failure();
                return;
            }
        };
        let owners: BTreeSet<String> = rows.into_iter().map(|(_, owner)| owner).collect();
        let owner_refs: Vec<&str> = owners.iter().map(String::as_str).collect();
        // The single registry read of the pass.
        let Ok(batch) = self.registry_batch(&owner_refs) else {
            self.record_phone_failure();
            return;
        };
        let now = self.store_ref().map(|store| store.now_secs()).unwrap_or(0);
        let mut settled = true;
        let mut recheck: Option<u64> = None;
        // The owners, each against its strict answer. The earliest recheck among the installs this sweep
        // keeps rules for.
        for (plugin_id, answer) in owners.iter().zip(batch.answers) {
            let deadline = rules_deadline(&answer);
            let granted = self.grants_for(answer);
            if matches!(granted, Ok(Some(_))) {
                if let Some(deadline) = deadline {
                    recheck = Some(recheck.map_or(deadline, |at| at.min(deadline)));
                }
            }
            settled &= self
                .settle_granted(port.as_ref(), plugin_id, granted)
                .is_ok();
        }
        // Registry installs with no rules on a phone schedule their future deadline. The list only schedules:
        // a deadline already passed is ignored, so an empty vault cannot re-arm a sweep at every entry point.
        for (plugin_id, expires_at) in &batch.registry_expiries {
            if owners.contains(plugin_id) {
                continue;
            }
            let deadline = expires_at.saturating_add(REGISTRY_STATUS_GRACE_SECS);
            if deadline > now {
                recheck = Some(recheck.map_or(deadline, |at| at.min(deadline)));
            }
        }
        self.phone_due = !settled;
        if settled {
            self.phone_recheck_at = recheck;
            self.phone_sweep_completed();
        } else {
            self.record_phone_failure();
        }
    }

    /// Whether the recorded recheck time has passed, read from the store's clock. Without a store or
    /// a recorded time there is nothing due.
    fn recheck_is_due(&self) -> bool {
        match (self.phone_recheck_at, self.store_ref()) {
            (Some(at), Ok(store)) => store.now_secs() >= at,
            _ => false,
        }
    }

    /// The strict answers for current owners and expiry deadlines from one index read. A missing
    /// index is an error when there are live rows, so it cannot be taken as proof of removal.
    fn registry_batch(&self, owners: &[&str]) -> Result<RegistryBatch, ()> {
        let store = self.store_ref().map_err(|_| ())?;
        match store.batch(owners) {
            Ok(batch) => Ok(batch),
            Err(PackageError::Storage(error))
                if owners.is_empty() && error.kind() == std::io::ErrorKind::NotFound =>
            {
                Ok(RegistryBatch::default())
            }
            Err(_) => Err(()),
        }
    }

    /// Settles `plugin_id` under its gate, against grants read earlier in the same pass. The settling
    /// point is reported before the gate is taken, so a test can wait for a sweep to reach it.
    fn settle_granted(
        &self,
        port: &dyn PhoneRulesPort,
        plugin_id: &str,
        granted: Result<Option<Grants>, ()>,
    ) -> Result<(), ()> {
        self.pause(Point::Settling);
        granted.and_then(|granted| {
            self.phone_gates.serialize(plugin_id, || {
                phone::settle(port, plugin_id, granted.as_ref()).map_err(|_| ())
            })
        })
    }

    /// Fences every instance, drops the sandboxes and forgets the session. Every teardown moves the
    /// generation on, so no admission made before it can publish.
    fn teardown(&mut self) {
        self.generation += 1;
        self.developer_folders = false;
        self.developer_previews.clear();
        self.downgrade_previews.clear();
        if let Some(broker) = self.broker.take() {
            broker.invalidate_all();
        }
        self.slots.clear();
        self.reserved_previews.clear();
        self.preview_links.clear();
        self.store = None;
        self.keys = None;
        self.session = None;
        self.updates = None;
        if let Some(schedule) = self.schedule.take() {
            schedule.cancel();
        }
        for (_, registration) in std::mem::take(&mut self.downloads) {
            registration.token.cancel();
        }
        self.early_cancels.clear();
        self.automatic.clear();
    }

    /// The folder of the bound binding. Link downloads and the update cache live here.
    fn binding_dir(&self) -> BridgeResult<PathBuf> {
        let keys = self.keys.as_ref().ok_or_else(unavailable)?;
        Ok(keys.plugins_root.join(&keys.binding))
    }

    fn store_ref(&self) -> BridgeResult<&PluginStore> {
        self.store.as_ref().ok_or_else(unavailable)
    }

    fn store_mut(&mut self) -> BridgeResult<&mut PluginStore> {
        self.store.as_mut().ok_or_else(unavailable)
    }

    fn entry(&self, plugin_id: &str) -> BridgeResult<InstalledEntry> {
        self.store_ref()?
            .list()
            .map_err(package_error)?
            .into_iter()
            .find(|entry| entry.manifest.id == plugin_id)
            .ok_or_else(|| package_error(PackageError::NotFound))
    }

    fn enabled_ids(&self) -> BridgeResult<Vec<String>> {
        Ok(self
            .store_ref()?
            .list()
            .map_err(package_error)?
            .into_iter()
            .filter(|entry| entry.enabled && entry.approved)
            .map(|entry| entry.manifest.id)
            .collect())
    }

    fn plugin_dir(&self, plugin_id: &str) -> BridgeResult<PathBuf> {
        let keys = self.keys.as_ref().ok_or_else(unavailable)?;
        Ok(keys.plugins_root.join(&keys.binding).join(plugin_id))
    }

    /// Starts one plugin, or records why it cannot run. Never leaves a registered instance behind.
    fn start(&mut self, plugin_id: &str) {
        let slot = match self.try_start(plugin_id) {
            Ok(running) => Slot::Running(running),
            Err(StartFailure::Stopped(reason)) => Slot::Stopped(reason),
            Err(StartFailure::Failed) => Slot::Failed,
        };
        self.slots.insert(plugin_id.to_owned(), slot);
    }

    fn try_start(&self, plugin_id: &str) -> Result<Running, StartFailure> {
        let (Some(store), Some(broker), Some(keys)) = (&self.store, &self.broker, &self.keys)
        else {
            return Err(StartFailure::Failed);
        };
        let (installed, developer) = match store.load_signed(plugin_id) {
            Ok(installed) => (installed, false),
            Err(_) if self.developer_folders => (
                store
                    .load_developer_folder(plugin_id)
                    .map_err(|_| StartFailure::Failed)?,
                true,
            ),
            Err(_) => return Err(StartFailure::Failed),
        };
        let manifest = &installed.manifest;
        let main = installed
            .files
            .iter()
            .find(|file| file.path == manifest.main)
            .ok_or(StartFailure::Failed)?;
        let source = std::str::from_utf8(&main.bytes).map_err(|_| StartFailure::Failed)?;
        let key = storage::derive_storage_key(&keys.root, &keys.profile, &keys.binding, plugin_id)
            .map_err(|_| StartFailure::Failed)?;
        let plugin_dir = keys.plugins_root.join(&keys.binding).join(plugin_id);
        let storage = Arc::new(PluginStorage::new(
            &plugin_dir,
            key,
            &keys.binding,
            plugin_id,
        ));
        let identity = Identity {
            plugin_id: plugin_id.to_owned(),
            plugin_name: manifest.name.clone(),
            binding: keys.binding.clone(),
            tree_hash: installed.tree_hash.clone(),
            grant_revision: 0,
        };
        let instance = broker
            .register(InstanceSpec {
                identity: identity.clone(),
                permissions: manifest.permissions.clone(),
                origins: manifest.origins.clone(),
                storage,
            })
            .ok_or(StartFailure::Failed)?;
        let spec = SandboxSpec {
            plugin_id: plugin_id.to_owned(),
            instance,
            dispatcher: Arc::clone(broker) as Arc<dyn HostDispatcher>,
        };
        let sandbox = match PluginSandbox::start(spec) {
            Ok(sandbox) => sandbox,
            Err(_) => {
                broker.retire(instance);
                return Err(StartFailure::Failed);
            }
        };
        match sandbox.init(GENERATION, manifest, source) {
            Ok(_) => Ok(Running {
                instance,
                developer,
                identity,
                sandbox: Arc::new(sandbox),
                files: Arc::new(installed.files),
                turn: Arc::new(Mutex::new(())),
            }),
            Err(failure) => {
                broker.retire(instance);
                Err(match failure {
                    RuntimeFailure::Stopped(reason) => StartFailure::Stopped(reason),
                    RuntimeFailure::Error { .. } => StartFailure::Failed,
                })
            }
        }
    }

    /// Unloads one plugin: its instance leaves the broker before its sandbox is dropped.
    fn stop(&mut self, plugin_id: &str) {
        if let Some(Slot::Running(running)) = self.slots.remove(plugin_id) {
            if let Some(broker) = &self.broker {
                broker.retire(running.instance);
            }
        }
    }

    fn summary(&self, entry: &InstalledEntry) -> PluginSummary {
        let manifest = &entry.manifest;
        let unsigned = match entry.provenance {
            InstalledProvenance::Signed => false,
            InstalledProvenance::DeveloperFolder => !self.developer_folders,
            InstalledProvenance::Registry | InstalledProvenance::Unsigned => true,
        };
        let (state, stop_reason, error_message) = if !entry.approved || unsigned {
            (PluginState::NeedsApproval, None, None)
        } else if !entry.enabled {
            (PluginState::Disabled, None, None)
        } else {
            match self.slots.get(&manifest.id) {
                Some(Slot::Stopped(reason)) => (PluginState::Stopped, Some(*reason), None),
                Some(Slot::Failed) => (
                    PluginState::Error,
                    None,
                    Some("The plugin could not start.".to_owned()),
                ),
                _ => (PluginState::Enabled, None, None),
            }
        };
        let (source, update_available) = self.link_view(entry);
        PluginSummary {
            id: manifest.id.clone(),
            name: manifest.name.clone(),
            version: manifest.version.clone(),
            author: manifest.author.clone(),
            description: manifest.description.clone(),
            homepage: manifest.homepage.clone(),
            icon_data_url: entry.icon_data_url.clone(),
            state,
            stop_reason,
            error_message,
            permissions: manifest.permissions.clone(),
            origins: manifest.origins.clone(),
            contributes: manifest.contributes.clone(),
            installed_at: entry.installed_at.clone(),
            updated_at: entry.updated_at.clone(),
            tree_hash: entry.tree_hash.clone(),
            source,
            update_available,
        }
    }

    /// Where an installed plugin came from, and the newer release its link offers. The link comes
    /// from the verified listing. A file plugin has no link and no offer, and an offer is hidden
    /// while checks are off.
    fn link_view(&self, entry: &InstalledEntry) -> (PluginSource, Option<PluginUpdate>) {
        let Some(link) = entry.link.as_ref() else {
            return (PluginSource::File, None);
        };
        let id = &entry.manifest.id;
        let last_checked_at = self
            .updates
            .as_ref()
            .and_then(|cache| cache.check_for(id, &link.url))
            .map(|check| check.last_checked_at.clone());
        let update = offered_update(self.updates.as_ref(), id, &entry.manifest.version, link);
        (
            PluginSource::Link {
                url: link.url.clone(),
                check_updates: link.check_updates,
                last_checked_at,
            },
            update,
        )
    }
}

#[cfg(test)]
#[path = "lifecycle_tests.rs"]
mod tests;
