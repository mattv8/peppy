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
        (None, Some(_)) => InstallSource::Keep,
        (None, None) => InstallSource::Keep,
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
mod tests {
    use super::super::broker::{Disclosed, Identity, MAX_DISCLOSED_CONVERSATIONS};
    use super::super::data_source::test_support::FixtureDataSource;
    use super::super::dto::PluginSafeMessage;
    use super::super::links::tests::{
        plugin_zip, plugin_zip_manifest, plugin_zip_with_main, release_routes, serve,
        test_public_key, test_signature, Reply, PLUGIN_MAIN,
    };
    use super::*;
    use crate::secure_store::MemoryStore;
    use crate::tests::{fixture_at, open, unlock, Fixture};
    use peppy_plugin_api::{
        CallContext, HostError, HostErrorCode, SurfaceKind, SurfaceRef, Theme, UiEvent,
    };
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicUsize, Ordering as Order};
    use std::sync::Barrier;
    use std::thread;

    const PLUGIN: &str = "com.example.race";

    #[test]
    fn protected_grant_key_keeps_its_persisted_name() {
        let grants = ProtectedGrants {
            secrets: Arc::new(MemoryStore::default()),
            binding: "binding".into(),
        };
        assert_eq!(
            grants.account(PLUGIN),
            "plugins.grant.v1.b63e33b781b671d8ea1ed284cef60e6993cfa8b799ddcf1511a5d950c0fa0fb1"
        );
    }

    #[test]
    fn unapproved_placeholder_is_reported_as_needing_approval() {
        let manifest = serde_json::from_value(serde_json::json!({
            "id": PLUGIN, "name": "Unapproved plugin", "version": "0.0.0",
            "apiVersion": 1, "main": "main.js", "permissions": [], "origins": [],
            "contributes": {}
        }))
        .unwrap();
        let entry = InstalledEntry {
            manifest,
            enabled: false,
            approved: false,
            tree_hash: "0".repeat(64),
            installed_at: String::new(),
            updated_at: String::new(),
            icon_data_url: None,
            link: None,
            provenance: InstalledProvenance::Unsigned,
        };
        assert_eq!(
            HostState::default().summary(&entry).state,
            PluginState::NeedsApproval
        );
    }
    const MAIN_JS: &str = r#"
peppy.register({
  views: { inbox: {
    render(ctx) { return { version: 1, root: { type: "text", text: "Inbox" } }; },
    action(ctx, event) {
      if (event.id === "undisclosed") return { kind: "open", conversationId: "conv-undisclosed" };
      return { kind: "open", conversationId: ctx.conversationId };
    },
  } },
  messageActions: { translate: {
    run(ctx) { return { kind: "notice", tone: "info", text: "run" }; },
    action(ctx, event) { return { kind: "notice", tone: "info", text: "panel" }; },
  } },
});
"#;

    fn identity() -> Identity {
        Identity {
            plugin_id: PLUGIN.to_owned(),
            plugin_name: "Race".to_owned(),
            binding: "vault-a".to_owned(),
            tree_hash: "a".repeat(64),
            grant_revision: 0,
        }
    }

    /// A vault with an installed, running plugin. The session is real, so admission runs the
    /// production checks.
    struct Harness {
        fixture: Fixture,
        session: Arc<Session>,
        activation: Activation,
        host: Arc<Host>,
    }

    fn harness() -> Harness {
        let fixture = fixture_at("http://127.0.0.1:9");
        let session = Arc::new(open(&fixture, &fixture.binding, &[]));
        unlock(&session, &fixture);
        let activation = Activation {
            plugins_root: fixture.dir.path().join("plugins"),
            secrets: Arc::new(MemoryStore::default()),
            session: Arc::clone(&session),
        };
        Harness {
            fixture,
            session,
            activation,
            host: Arc::new_cyclic(Host::new),
        }
    }

    #[test]
    fn host_owns_root_until_drop_even_after_retirement() {
        let h = harness();
        let competitor = Arc::new_cyclic(Host::new);
        let competitor_secrets = Arc::new(MemoryStore::default());
        let competitor_activation = Activation {
            secrets: competitor_secrets.clone(),
            ..h.activation.clone()
        };
        h.host.list(&h.activation).unwrap();
        assert_eq!(
            competitor.list(&competitor_activation).unwrap_err().code,
            "plugin-storage"
        );
        assert!(competitor_secrets
            .get(secure_store::PLUGIN_STORAGE_ROOT_ACCOUNT)
            .unwrap()
            .is_none());
        h.host.retire();
        assert_eq!(
            competitor.list(&competitor_activation).unwrap_err().code,
            "plugin-storage"
        );
        drop(h.host);
        competitor.list(&h.activation).unwrap();
    }

    #[test]
    fn host_lock_io_failure_does_not_create_storage_root() {
        let h = harness();
        std::fs::create_dir(h.fixture.dir.path().join("plugins-host.lock")).unwrap();
        assert_eq!(
            h.host.list(&h.activation).unwrap_err().code,
            "plugin-storage"
        );
        assert!(h
            .activation
            .secrets
            .get(secure_store::PLUGIN_STORAGE_ROOT_ACCOUNT)
            .unwrap()
            .is_none());
    }

    fn install(h: &Harness) {
        install_source(h, MAIN_JS);
    }

    #[test]
    fn refused_mutations_leave_the_running_instance_untouched() {
        let h = harness();
        install(&h);
        let instance = match h.host.lock().slots.get(PLUGIN).unwrap() {
            Slot::Running(running) => running.instance,
            _ => panic!("plugin is not running"),
        };
        let journal = h
            .activation
            .plugins_root
            .join(binding_key(&h.session))
            .join(".registry/successor.json");
        std::fs::write(&journal, b"invalid").unwrap();
        assert!(h.host.set_enabled(&h.activation, PLUGIN, false).is_err());
        assert!(h.host.remove(&h.activation, PLUGIN).is_err());
        match h.host.lock().slots.get(PLUGIN).unwrap() {
            Slot::Running(running) => assert_eq!(running.instance, instance),
            _ => panic!("plugin was retired"),
        }
        assert_eq!(std::fs::read(journal).unwrap(), b"invalid");
    }

    fn install_source(h: &Harness, main: &str) {
        install_with(h, main, "[]");
    }

    fn install_with(h: &Harness, main: &str, permissions: &str) {
        let approval = approved_package(h, main, permissions);
        h.host.commit_install(approval).unwrap();
    }

    use std::sync::mpsc;

    /// The longest any test waits on another thread before it fails.
    const HARNESS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

    /// A call paused after the broker admitted it. It reports on `admitted`, then waits for
    /// `release`. The test holds the other ends of both channels.
    struct Pause {
        admitted: mpsc::Sender<()>,
        release: mpsc::Receiver<()>,
    }

    struct PauseHandle {
        admitted: mpsc::Receiver<()>,
        release: mpsc::Sender<()>,
    }

    fn pause_pair() -> (Pause, PauseHandle) {
        let (admitted_tx, admitted_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        (
            Pause {
                admitted: admitted_tx,
                release: release_rx,
            },
            PauseHandle {
                admitted: admitted_rx,
                release: release_tx,
            },
        )
    }

    impl Pause {
        /// Reports the call as admitted, then holds it until released. A missing release fails the test.
        fn hold(self) {
            let _ = self.admitted.send(());
            self.release
                .recv_timeout(HARNESS_TIMEOUT)
                .expect("the test released the held call");
        }
    }

    /// A vault that keeps the live sets it is given and counts writes and withdrawals. It can be
    /// made to fail, and it can hold one write or one gateway read after the broker admitted it.
    #[derive(Default)]
    struct Vault {
        gateways: Mutex<Vec<phone::Gateway>>,
        /// Live sets by gateway and plugin. `None` is a set this desktop cannot decode.
        live: Mutex<Vec<(String, String, Option<peppy_phone_rules::RuleSet>)>>,
        writes: Mutex<u32>,
        written_calls: Mutex<u32>,
        withdraw_everywhere_calls: Mutex<u32>,
        withdrawn: Mutex<Vec<(String, String)>>,
        failing: std::sync::atomic::AtomicBool,
        failing_written: std::sync::atomic::AtomicBool,
        failing_stored: std::sync::atomic::AtomicBool,
        gateway_reads: Mutex<u32>,
        stored_reads: Mutex<u32>,
        panic_on_withdraw: std::sync::atomic::AtomicBool,
        pause_next_write: Mutex<Option<Pause>>,
        pause_next_withdraw: Mutex<Option<Pause>>,
        pause_next_gateways: Mutex<Option<Pause>>,
    }

    impl Vault {
        fn with_gateway(gateway: &str) -> Self {
            Self {
                gateways: Mutex::new(vec![phone::Gateway {
                    id: gateway.to_owned(),
                    label: None,
                }]),
                ..Self::default()
            }
        }

        fn seed(&self, gateway: &str, plugin_id: &str, rules: peppy_phone_rules::RuleSet) {
            self.live
                .lock()
                .unwrap()
                .push((gateway.to_owned(), plugin_id.to_owned(), Some(rules)));
        }

        /// A live set this desktop cannot decode.
        fn seed_inert(&self, gateway: &str, plugin_id: &str) {
            self.live
                .lock()
                .unwrap()
                .push((gateway.to_owned(), plugin_id.to_owned(), None));
        }

        /// How many times a sweep has read the phone's live sets.
        fn written_calls(&self) -> u32 {
            *self.written_calls.lock().unwrap()
        }

        fn live_sets(&self) -> Vec<(String, String)> {
            self.live
                .lock()
                .unwrap()
                .iter()
                .map(|(gateway, plugin, _)| (gateway.clone(), plugin.clone()))
                .collect()
        }

        fn writes(&self) -> u32 {
            *self.writes.lock().unwrap()
        }

        fn calls(&self) -> u32 {
            *self.withdraw_everywhere_calls.lock().unwrap()
        }

        fn withdrawn(&self) -> Vec<(String, String)> {
            self.withdrawn.lock().unwrap().clone()
        }

        fn set_failing(&self, failing: bool) {
            self.failing
                .store(failing, std::sync::atomic::Ordering::SeqCst);
        }

        fn is_failing(&self) -> bool {
            self.failing.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn set_failing_stored(&self, failing: bool) {
            self.failing_stored
                .store(failing, std::sync::atomic::Ordering::SeqCst);
        }

        /// The gateway and stored-set reads made so far, in that order.
        fn reads(&self) -> (u32, u32) {
            (
                *self.gateway_reads.lock().unwrap(),
                *self.stored_reads.lock().unwrap(),
            )
        }

        fn reset_reads(&self) {
            *self.gateway_reads.lock().unwrap() = 0;
            *self.stored_reads.lock().unwrap() = 0;
        }

        fn set_failing_written(&self, failing: bool) {
            self.failing_written
                .store(failing, std::sync::atomic::Ordering::SeqCst);
        }

        fn set_panic_on_withdraw(&self, panic: bool) {
            self.panic_on_withdraw
                .store(panic, std::sync::atomic::Ordering::SeqCst);
        }
    }

    impl PhoneRulesPort for Vault {
        fn gateways(&self) -> Result<Vec<phone::Gateway>, peppy_plugin_api::HostError> {
            *self.gateway_reads.lock().unwrap() += 1;
            let pause = self.pause_next_gateways.lock().unwrap().take();
            if let Some(pause) = pause {
                pause.hold();
            }
            Ok(self.gateways.lock().unwrap().clone())
        }

        fn stored(
            &self,
            gateway: &str,
            plugin_id: &str,
        ) -> Result<Option<phone::StoredRules>, peppy_plugin_api::HostError> {
            *self.stored_reads.lock().unwrap() += 1;
            if self
                .failing_stored
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return Err(peppy_plugin_api::HostError {
                    code: peppy_plugin_api::HostErrorCode::Unavailable,
                    message: "locked".to_owned(),
                });
            }
            Ok(self
                .live
                .lock()
                .unwrap()
                .iter()
                .find(|(g, p, _)| g == gateway && p == plugin_id)
                .map(|(_, _, rules)| phone::StoredRules {
                    rules: rules.clone(),
                    withdrawn: false,
                    status: None,
                    phone_enabled: Some(true),
                }))
        }

        fn write(
            &self,
            gateway: &str,
            plugin_id: &str,
            _: &str,
            rules: &peppy_phone_rules::RuleSet,
        ) -> Result<bool, peppy_plugin_api::HostError> {
            let pause = self.pause_next_write.lock().unwrap().take();
            if let Some(pause) = pause {
                pause.hold();
            }
            *self.writes.lock().unwrap() += 1;
            let mut live = self.live.lock().unwrap();
            live.retain(|(g, p, _)| !(g == gateway && p == plugin_id));
            live.push((
                gateway.to_owned(),
                plugin_id.to_owned(),
                Some(rules.clone()),
            ));
            Ok(true)
        }

        fn withdraw(
            &self,
            gateway: &str,
            plugin_id: &str,
        ) -> Result<bool, peppy_plugin_api::HostError> {
            let pause = self.pause_next_withdraw.lock().unwrap().take();
            if let Some(pause) = pause {
                pause.hold();
            }
            self.withdrawn
                .lock()
                .unwrap()
                .push((gateway.to_owned(), plugin_id.to_owned()));
            if self.is_failing() {
                return Err(peppy_plugin_api::HostError {
                    code: peppy_plugin_api::HostErrorCode::Unavailable,
                    message: "locked".to_owned(),
                });
            }
            let mut live = self.live.lock().unwrap();
            let before = live.len();
            live.retain(|(g, p, _)| !(g == gateway && p == plugin_id));
            Ok(live.len() != before)
        }

        fn withdraw_everywhere(&self, plugin_id: &str) -> Result<u32, peppy_plugin_api::HostError> {
            *self.withdraw_everywhere_calls.lock().unwrap() += 1;
            if self
                .panic_on_withdraw
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                panic!("the vault unwound");
            }
            if self.is_failing() {
                return Err(peppy_plugin_api::HostError {
                    code: peppy_plugin_api::HostErrorCode::Unavailable,
                    message: "locked".to_owned(),
                });
            }
            let mut live = self.live.lock().unwrap();
            let before = live.len();
            live.retain(|(_, p, _)| p != plugin_id);
            Ok(u32::try_from(before - live.len()).unwrap_or(u32::MAX))
        }

        fn written(&self) -> Result<Vec<(String, String)>, peppy_plugin_api::HostError> {
            *self.written_calls.lock().unwrap() += 1;
            if self
                .failing_written
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return Err(peppy_plugin_api::HostError {
                    code: peppy_plugin_api::HostErrorCode::Unavailable,
                    message: "locked".to_owned(),
                });
            }
            Ok(self.live_sets())
        }

        fn matches(
            &self,
            _: &str,
            _: &str,
            _: Option<&phone::MatchCursor>,
            _: u32,
        ) -> Result<Vec<phone::MatchRow>, peppy_plugin_api::HostError> {
            Ok(Vec::new())
        }
    }

    fn phone_harness() -> (Harness, Arc<Vault>) {
        let h = harness();
        let vault = Arc::new(Vault::with_gateway("gw-a"));
        h.host.set_test_phone(vault.clone());
        install_with(&h, MAIN_JS, r#"["phone:rules"]"#);
        (h, vault)
    }

    fn night_rule() -> Value {
        json!({
            "id": "archive-night",
            "trigger": "messageReceived",
            "conditions": [{ "type": "timeWindow", "startMinute": 60, "endMinute": 120 }],
            "actions": ["archive"]
        })
    }

    fn night_set() -> peppy_phone_rules::RuleSet {
        let rules = serde_json::from_value(json!([night_rule()])).unwrap();
        peppy_phone_rules::RuleSet { rules }
    }

    /// A rule set that holds sends, so it needs `phone:sends` as well as `phone:rules`.
    fn holding_set() -> peppy_phone_rules::RuleSet {
        let rules = serde_json::from_value(json!([{
            "id": "archive-night",
            "trigger": "messageReceived",
            "conditions": [{ "type": "timeWindow", "startMinute": 60, "endMinute": 120 }],
            "actions": ["holdSend"]
        }]))
        .unwrap();
        peppy_phone_rules::RuleSet { rules }
    }

    fn set_args() -> Value {
        json!({ "gatewayId": "gw-a", "rules": [night_rule()] })
    }

    fn running_instance_of(host: &Host) -> u64 {
        match host.lock().slots.get(PLUGIN) {
            Some(Slot::Running(running)) => running.instance,
            _ => panic!("plugin is not running"),
        }
    }

    fn broker_of_host(host: &Host) -> Arc<Broker> {
        Arc::clone(host.lock().broker.as_ref().expect("a broker is built"))
    }

    fn running_instance(h: &Harness) -> u64 {
        running_instance_of(&h.host)
    }

    fn broker_of(h: &Harness) -> Arc<Broker> {
        broker_of_host(&h.host)
    }

    fn plugin_ctx_for(id: &str, instance: u64) -> CallContext {
        CallContext {
            plugin_id: id.to_owned(),
            ..plugin_ctx(instance)
        }
    }

    /// The instance the slot of `id` runs, or `None` when the slot is absent or not running.
    fn slot_instance(h: &Harness, id: &str) -> Option<u64> {
        match h.host.lock().slots.get(id) {
            Some(Slot::Running(running)) => Some(running.instance),
            _ => None,
        }
    }

    fn running_instance_for(h: &Harness, id: &str) -> u64 {
        match h.host.lock().slots.get(id) {
            Some(Slot::Running(running)) => running.instance,
            Some(Slot::Stopped(_)) => panic!("the plugin is stopped"),
            Some(Slot::Failed) => panic!("the plugin failed to start"),
            None => panic!("the plugin has no slot"),
        }
    }

    /// Edits one field of a plugin's index record without resealing it: the record stops authenticating.
    fn unseal_index_field(h: &Harness, id: &str, field: &str, value: Value) {
        let path = index_file(h);
        let mut index: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        index["plugins"][id][field] = value;
        std::fs::write(path, index.to_string()).unwrap();
    }

    fn plugin_ctx(instance: u64) -> CallContext {
        CallContext {
            plugin_id: PLUGIN.to_owned(),
            instance,
            generation: 0,
            surface: None,
            conversation_id: None,
            message_id: None,
        }
    }

    /// A receiver that fires each time a lifecycle path reaches the point where it takes a plugin's
    /// gate, which is after any retirement that path makes.
    fn settling_latch(h: &Harness) -> mpsc::Receiver<()> {
        let (tx, rx) = mpsc::channel();
        h.host.set_hook(Some(Arc::new(move |point: Point| {
            if point == Point::Settling {
                let _ = tx.send(());
            }
        })));
        rx
    }

    /// Admits `method` from the running instance and holds it inside the vault write. Then runs
    /// `action` on another thread, waits until the action reaches its gate, and releases the write.
    /// Every wait is bounded. Returns the admitted instance.
    fn race_write_against(
        h: &Harness,
        vault: &Vault,
        method: &str,
        args: Value,
        action: impl FnOnce(&Host, &Activation) + Send + 'static,
    ) -> u64 {
        let instance = running_instance(h);
        let broker = broker_of(h);
        broker.set_phase(instance, CallPhase::Action);
        let (pause, handle) = pause_pair();
        *vault.pause_next_write.lock().unwrap() = Some(pause);
        let (writer_tx, writer_rx) = mpsc::channel();
        let writer = Arc::clone(&broker);
        let method = method.to_owned();
        thread::spawn(move || {
            let _ = writer_tx.send(writer.call(&plugin_ctx(instance), &method, args));
        });
        handle
            .admitted
            .recv_timeout(HARNESS_TIMEOUT)
            .expect("the write was admitted");
        let settling = settling_latch(h);
        let (done_tx, done_rx) = mpsc::channel();
        let host = Arc::clone(&h.host);
        let activation = h.activation.clone();
        thread::spawn(move || {
            action(host.as_ref(), &activation);
            let _ = done_tx.send(());
        });
        settling
            .recv_timeout(HARNESS_TIMEOUT)
            .expect("the lifecycle action reached its gate");
        handle.release.send(()).unwrap();
        let _ = writer_rx
            .recv_timeout(HARNESS_TIMEOUT)
            .expect("the write finished");
        done_rx
            .recv_timeout(HARNESS_TIMEOUT)
            .expect("the lifecycle action finished");
        instance
    }

    /// Admits `method` from the running instance and holds it before the write gate, inside the
    /// gateway read. Runs `action` while it is held, then releases the call and returns its result.
    fn held_call_then(
        h: &Harness,
        vault: &Vault,
        method: &str,
        args: Value,
        action: impl FnOnce(&Host, &Activation),
    ) -> Result<Value, HostError> {
        let instance = running_instance(h);
        let broker = broker_of(h);
        broker.set_phase(instance, CallPhase::Action);
        let (pause, handle) = pause_pair();
        *vault.pause_next_gateways.lock().unwrap() = Some(pause);
        let (result_tx, result_rx) = mpsc::channel();
        let method = method.to_owned();
        thread::spawn(move || {
            let _ = result_tx.send(broker.call(&plugin_ctx(instance), &method, args));
        });
        handle
            .admitted
            .recv_timeout(HARNESS_TIMEOUT)
            .expect("the call was admitted");
        action(h.host.as_ref(), &h.activation);
        handle.release.send(()).unwrap();
        result_rx
            .recv_timeout(HARNESS_TIMEOUT)
            .expect("the held call finished")
    }

    #[test]
    fn disabling_waits_for_an_admitted_write_and_leaves_no_live_set() {
        let (h, vault) = phone_harness();
        let old = race_write_against(
            &h,
            &vault,
            "phone.rules.set",
            set_args(),
            |host, activation| {
                host.set_enabled(activation, PLUGIN, false).unwrap();
            },
        );
        assert!(vault.live_sets().is_empty());
        let stale = broker_of(&h)
            .call(
                &plugin_ctx(old),
                "phone.rules.clear",
                json!({ "gatewayId": "gw-a" }),
            )
            .unwrap_err();
        assert_eq!(stale.code, HostErrorCode::Stale);

        h.host.set_enabled(&h.activation, PLUGIN, true).unwrap();
        let replacement = running_instance(&h);
        let broker = broker_of(&h);
        broker.set_phase(replacement, CallPhase::Action);
        broker
            .call(&plugin_ctx(replacement), "phone.rules.set", set_args())
            .unwrap();
        assert_eq!(
            vault.live_sets(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())],
            "the replacement instance's write survives"
        );
    }

    #[test]
    fn removing_waits_for_an_admitted_write_and_a_replacement_write_survives() {
        let (h, vault) = phone_harness();
        let old = race_write_against(
            &h,
            &vault,
            "phone.rules.set",
            set_args(),
            |host, activation| {
                host.remove(activation, PLUGIN).unwrap();
            },
        );
        assert!(vault.live_sets().is_empty());
        let stale = broker_of(&h)
            .call(
                &plugin_ctx(old),
                "phone.rules.clear",
                json!({ "gatewayId": "gw-a" }),
            )
            .unwrap_err();
        assert_eq!(stale.code, HostErrorCode::Stale);

        install_with(&h, MAIN_JS, r#"["phone:rules"]"#);
        let replacement = running_instance(&h);
        let broker = broker_of(&h);
        broker.set_phase(replacement, CallPhase::Action);
        broker
            .call(&plugin_ctx(replacement), "phone.rules.set", set_args())
            .unwrap();
        assert_eq!(
            vault.live_sets(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())]
        );
    }

    #[test]
    fn an_update_that_drops_phone_rules_waits_for_an_admitted_write_and_leaves_no_live_set() {
        let (h, vault) = phone_harness();
        let approval = approved_package(&h, MAIN_JS, "[]");
        race_write_against(&h, &vault, "phone.rules.set", set_args(), move |host, _| {
            host.commit_install(approval).unwrap();
        });
        assert!(vault.live_sets().is_empty());
    }

    #[test]
    fn a_write_held_past_admission_cannot_land_after_its_instance_is_retired() {
        let (h, vault) = phone_harness();
        let result = held_call_then(
            &h,
            &vault,
            "phone.rules.set",
            set_args(),
            |host, activation| {
                host.set_enabled(activation, PLUGIN, false).unwrap();
            },
        );
        assert_eq!(result.unwrap_err().code, HostErrorCode::Stale);
        assert_eq!(
            vault.writes(),
            0,
            "the check under the gate refused the write"
        );
        assert!(vault.live_sets().is_empty());
    }

    #[test]
    fn a_held_clear_cannot_withdraw_a_replacement_instances_set() {
        let (h, vault) = phone_harness();
        let result = held_call_then(
            &h,
            &vault,
            "phone.rules.clear",
            json!({ "gatewayId": "gw-a" }),
            |host, activation| {
                host.set_enabled(activation, PLUGIN, false).unwrap();
                host.set_enabled(activation, PLUGIN, true).unwrap();
                let replacement = running_instance_of(host);
                let broker = broker_of_host(host);
                broker.set_phase(replacement, CallPhase::Action);
                broker
                    .call(&plugin_ctx(replacement), "phone.rules.set", set_args())
                    .unwrap();
            },
        );
        assert_eq!(result.unwrap_err().code, HostErrorCode::Stale);
        assert_eq!(
            vault.live_sets(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())]
        );
        assert_eq!(vault.writes(), 1);
    }

    #[test]
    fn a_panicking_action_returns_the_phase_to_render() {
        let h = harness();
        install(&h);
        let running = match h.host.lock().slots.get(PLUGIN) {
            Some(Slot::Running(running)) => running.clone(),
            _ => panic!("plugin is not running"),
        };
        let broker = broker_of(&h);
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_turn(&broker, &running, CallPhase::Action, || -> () {
                panic!("the guest unwound")
            })
        }));
        assert!(unwound.is_err());
        assert_eq!(broker.phase_of(running.instance), Some(CallPhase::Render));
    }

    #[test]
    fn disabling_a_plugin_withdraws_its_rule_sets() {
        let (h, vault) = phone_harness();
        assert_eq!(vault.calls(), 0, "installing with phone:rules keeps sets");
        h.host.set_enabled(&h.activation, PLUGIN, false).unwrap();
        assert_eq!(vault.calls(), 1);
    }

    #[test]
    fn removing_a_plugin_withdraws_its_rule_sets() {
        let (h, vault) = phone_harness();
        h.host.remove(&h.activation, PLUGIN).unwrap();
        assert_eq!(vault.calls(), 1);
    }

    #[test]
    fn a_failed_withdrawal_does_not_fail_the_action_and_stays_due_until_one_attempt_completes() {
        let (h, vault) = phone_harness();
        vault.seed("gw-a", PLUGIN, night_set());
        vault.set_failing(true);
        h.host
            .set_enabled(&h.activation, PLUGIN, false)
            .expect("disabling still completes while the vault refuses");
        assert_eq!(vault.calls(), 1);
        assert!(h.host.lock().phone_due);

        h.host.list(&h.activation).unwrap();
        assert_eq!(vault.calls(), 2, "the next attempt runs and fails again");
        assert!(h.host.lock().phone_due);

        vault.set_failing(false);
        h.host.list(&h.activation).unwrap();
        assert_eq!(vault.calls(), 3, "the attempt that succeeds");
        assert!(vault.live_sets().is_empty());
        assert!(
            !h.host.lock().phone_due,
            "one clean attempt clears the flag"
        );

        h.host.list(&h.activation).unwrap();
        assert_eq!(vault.calls(), 3, "nothing is due once an attempt completes");
    }

    #[test]
    fn a_due_withdrawal_is_retried_by_the_settings_read() {
        let (h, vault) = phone_harness();
        vault.seed("gw-a", "com.example.gone", night_set());
        h.host.retire();
        h.host.phone_rules(&h.activation).unwrap();
        assert_eq!(vault.calls(), 1);
        assert!(vault.live_sets().is_empty());
        assert!(!h.host.lock().phone_due);
    }

    #[test]
    fn a_due_withdrawal_is_retried_by_a_lifecycle_mutation() {
        let (h, vault) = phone_harness();
        vault.seed("gw-a", "com.example.gone", night_set());
        h.host.retire();
        h.host.reload(&h.activation, PLUGIN).unwrap();
        assert_eq!(vault.calls(), 1);
        assert!(vault.live_sets().is_empty());
    }

    #[test]
    fn a_host_built_by_an_admission_defers_reconciliation_to_a_later_entry_point() {
        let (h, vault) = phone_harness();
        vault.seed("gw-a", "com.example.gone", night_set());
        h.host.retire();
        let _ = h.host.render(&h.activation, PLUGIN, view(None));
        assert_eq!(vault.calls(), 0, "admission does not reconcile");
        assert!(h.host.lock().phone_due);
        h.host.list(&h.activation).unwrap();
        assert_eq!(vault.calls(), 1);
    }

    #[test]
    fn a_set_for_a_removed_plugin_is_withdrawn_when_the_host_loads() {
        let (h, vault) = phone_harness();
        vault.seed("gw-a", "com.example.gone", night_set());
        h.host.retire();
        h.host.list(&h.activation).unwrap();
        assert_eq!(vault.calls(), 1);
        assert!(vault.live_sets().is_empty());
    }

    #[test]
    fn a_set_on_a_gateway_that_is_gone_is_withdrawn_when_the_host_loads() {
        let (h, vault) = phone_harness();
        vault.seed("gw-gone", PLUGIN, night_set());
        h.host.retire();
        h.host.list(&h.activation).unwrap();
        assert_eq!(
            vault.withdrawn(),
            vec![("gw-gone".to_owned(), PLUGIN.to_owned())]
        );
        assert!(vault.live_sets().is_empty());
    }

    #[test]
    fn an_enabled_granted_plugins_set_is_left_alone_when_the_host_loads() {
        let (h, vault) = phone_harness();
        vault.seed("gw-a", PLUGIN, night_set());
        h.host.retire();
        h.host.list(&h.activation).unwrap();
        assert_eq!(vault.calls(), 0);
        assert!(vault.withdrawn().is_empty());
        assert_eq!(
            vault.live_sets(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())]
        );
    }

    #[test]
    fn enabling_is_refused_while_an_old_withdrawal_still_fails() {
        let (h, vault) = phone_harness();
        vault.seed("gw-a", PLUGIN, night_set());
        vault.set_failing(true);
        h.host
            .set_enabled(&h.activation, PLUGIN, false)
            .expect("disabling completes");
        let error = h.host.set_enabled(&h.activation, PLUGIN, true).unwrap_err();
        assert_eq!(error.code, "plugin-phone-rules-pending");
        assert!(!h
            .host
            .lock()
            .enabled_ids()
            .unwrap()
            .contains(&PLUGIN.to_owned()));
        assert_eq!(
            vault.live_sets(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())]
        );
    }

    #[test]
    fn enabling_withdraws_the_old_set_first_once_the_vault_recovers() {
        let (h, vault) = phone_harness();
        vault.seed("gw-a", PLUGIN, night_set());
        vault.set_failing(true);
        h.host
            .set_enabled(&h.activation, PLUGIN, false)
            .expect("disabling completes");
        assert!(h.host.set_enabled(&h.activation, PLUGIN, true).is_err());
        vault.set_failing(false);
        h.host.set_enabled(&h.activation, PLUGIN, true).unwrap();
        assert!(vault.live_sets().is_empty());
        assert!(matches!(
            h.host.lock().slots.get(PLUGIN),
            Some(Slot::Running(_))
        ));
    }

    #[test]
    fn an_update_of_an_enabled_granted_plugin_is_not_refused_and_keeps_its_set() {
        let (h, vault) = phone_harness();
        vault.seed("gw-a", PLUGIN, night_set());
        install_with(&h, MAIN_JS, r#"["phone:rules","storage"]"#);
        assert_eq!(vault.calls(), 0);
        assert_eq!(
            vault.live_sets(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())]
        );
    }

    /// Secrets whose grant reads can be made to fail, as a credential store does when unavailable.
    struct FlakySecrets {
        inner: Arc<dyn SecretStore>,
        failing: std::sync::atomic::AtomicBool,
        /// Grant reads that fail before the others do, counted down one per read.
        failing_gets: std::sync::atomic::AtomicUsize,
    }

    impl FlakySecrets {
        fn fail_next_gets(&self, count: usize) {
            self.failing_gets
                .store(count, std::sync::atomic::Ordering::SeqCst);
        }
    }

    impl SecretStore for FlakySecrets {
        fn get(&self, account: &str) -> BridgeResult<Option<zeroize::Zeroizing<Vec<u8>>>> {
            if account.starts_with("plugins.grant.v1.") {
                let budget = self.failing_gets.load(std::sync::atomic::Ordering::SeqCst);
                let counted_down = budget > 0;
                if counted_down {
                    self.failing_gets
                        .store(budget - 1, std::sync::atomic::Ordering::SeqCst);
                }
                if counted_down || self.failing.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err(BridgeError::new(
                        "secure-store-unavailable",
                        "The credential store is unavailable.",
                    ));
                }
            }
            self.inner.get(account)
        }

        fn set(&self, account: &str, secret: &[u8]) -> BridgeResult<()> {
            self.inner.set(account, secret)
        }
    }

    #[test]
    fn an_unreadable_grant_keeps_the_set_and_leaves_reconciliation_due() {
        let (h, vault) = phone_harness();
        vault.seed("gw-a", PLUGIN, night_set());
        h.host.retire();
        let flaky = Arc::new(FlakySecrets {
            inner: Arc::clone(&h.activation.secrets),
            failing: std::sync::atomic::AtomicBool::new(false),
            failing_gets: std::sync::atomic::AtomicUsize::new(0),
        });
        let grants = Activation {
            secrets: flaky.clone(),
            ..h.activation.clone()
        };
        // The host is built while the grant store reads, then its grant reads start to fail.
        h.host.list(&grants).unwrap();
        flaky
            .failing
            .store(true, std::sync::atomic::Ordering::SeqCst);
        h.host.lock().phone_due = true;
        h.host.list(&grants).unwrap();
        assert!(
            h.host.lock().phone_due,
            "an unreadable grant is not a revocation"
        );
        assert_eq!(vault.calls(), 0);
        assert_eq!(
            vault.live_sets(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())]
        );

        flaky
            .failing
            .store(false, std::sync::atomic::Ordering::SeqCst);
        h.host.list(&grants).unwrap();
        assert!(!h.host.lock().phone_due);
        assert_eq!(
            vault.calls(),
            0,
            "nothing is withdrawn once the lookup works"
        );
        assert_eq!(
            vault.live_sets(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_remove_that_fails_after_its_index_write_still_settles_and_returns_the_store_error() {
        use std::os::unix::fs::PermissionsExt;
        let (h, vault) = phone_harness();
        // The store renames the plugin folder into `.staging` after it writes the index. A read-only
        // staging folder makes that rename fail, so the remove fails after its index write.
        let staging = h
            .activation
            .plugins_root
            .join(binding_key(&h.session))
            .join(".staging");
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o555)).unwrap();
        let outcome = Arc::new(Mutex::new(None));
        let recorded = Arc::clone(&outcome);
        race_write_against(
            &h,
            &vault,
            "phone.rules.set",
            set_args(),
            move |host, activation| {
                let error = host.remove(activation, PLUGIN).unwrap_err();
                *recorded.lock().unwrap() = Some(error.code.to_string());
            },
        );
        std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(outcome.lock().unwrap().as_deref(), Some("plugin-storage"));
        assert!(
            vault.live_sets().is_empty(),
            "no live set survives the failed remove"
        );
        assert!(h.host.lock().phone_due);

        h.host.list(&h.activation).unwrap();
        assert!(!h.host.lock().phone_due);
        assert!(vault.live_sets().is_empty());
    }

    /// Admits the approval for installing the plugin with `main` and `permissions`, without committing.
    fn approved_package(h: &Harness, main: &str, permissions: &str) -> AuthorizedInstall {
        approved_package_version(h, "1.0.0", main, permissions)
    }

    fn approved_package_version(
        h: &Harness,
        version: &str,
        main: &str,
        permissions: &str,
    ) -> AuthorizedInstall {
        approved_package_for(h, PLUGIN, version, main, permissions)
    }

    /// A signed install of plugin `id`, previewed and confirmed.
    fn approved_package_for(
        h: &Harness,
        id: &str,
        version: &str,
        main: &str,
        permissions: &str,
    ) -> AuthorizedInstall {
        let package = h.fixture.dir.path().join("package.zip");
        let manifest = format!(
            r#"{{"id":"{id}","name":"Race","version":"{version}","apiVersion":1,"main":"main.js","permissions":{permissions},"origins":[],"contributes":{{"views":[{{"id":"inbox","title":"Inbox"}}],"messageActions":[{{"id":"translate","title":"Translate"}}]}}}}"#
        );
        let bytes = plugin_zip_manifest(&manifest, main);
        write_signed_zip(&package, &bytes, 1);
        let ticket = h.host.picker_ticket(&h.activation).unwrap();
        let preview = h
            .host
            .preview(&h.activation, ticket, &package, true)
            .unwrap();
        h.host
            .prepare_install(&h.activation, &preview.preview_id)
            .unwrap()
            .resolve_confirmation(true)
            .unwrap()
    }

    /// A harness with a phone vault and no installed plugin, for developer-folder installs.
    fn developer_phone_harness() -> (Harness, Arc<Vault>) {
        let h = harness();
        let vault = Arc::new(Vault::with_gateway("gw-a"));
        h.host.set_test_phone(vault.clone());
        (h, vault)
    }

    /// Switches developer folders on and previews an unsigned developer folder `id` with `permissions`.
    fn developer_preview_as(h: &Harness, id: &str, permissions: &str) -> InstallPreview {
        let setting = h.host.developer_setting_ticket(&h.activation).unwrap();
        assert!(h.host.finish_developer_enable(setting, true).unwrap());
        let folder = h.fixture.dir.path().join(format!("developer-{id}"));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("peppy-plugin.json"),
            format!(r#"{{"id":"{id}","name":"Race","version":"1.0.0","apiVersion":1,"main":"main.js","permissions":{permissions},"origins":[],"contributes":{{"views":[{{"id":"inbox","title":"Inbox"}}],"messageActions":[{{"id":"translate","title":"Translate"}}]}}}}"#),
        )
        .unwrap();
        std::fs::write(folder.join("main.js"), MAIN_JS).unwrap();
        let ticket = h.host.developer_picker_ticket(&h.activation).unwrap();
        h.host
            .preview_developer_folder(&h.activation, ticket, &folder)
            .unwrap()
    }

    fn developer_preview(h: &Harness, permissions: &str) -> InstallPreview {
        developer_preview_as(h, PLUGIN, permissions)
    }

    /// Switches developer folders on and installs an unsigned developer folder `id`.
    fn developer_install_as(h: &Harness, id: &str, permissions: &str) {
        let preview = developer_preview_as(h, id, permissions);
        let approval = h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .unwrap()
            .resolve_confirmation(true)
            .unwrap();
        h.host.commit_install(approval).unwrap();
    }

    /// Switches developer folders on and installs an unsigned developer folder with `permissions`.
    fn developer_install(h: &Harness, permissions: &str) {
        let preview = developer_preview(h, permissions);
        let approval = h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .unwrap()
            .resolve_confirmation(true)
            .unwrap();
        h.host.commit_install(approval).unwrap();
    }

    #[test]
    fn switching_developer_folders_off_withdraws_the_phone_rules_of_developer_plugins() {
        let (h, vault) = developer_phone_harness();
        developer_install(&h, r#"["phone:rules","phone:sends","messages:read:all"]"#);
        vault.seed("gw-a", PLUGIN, night_set());
        h.host.disable_developer_folders(&h.activation).unwrap();
        assert_eq!(
            vault.calls(),
            1,
            "every developer-folder plugin loses its authority at once"
        );
        assert!(vault.live_sets().is_empty());
        assert!(!h.host.lock().phone_due);
    }

    #[test]
    fn switching_developer_folders_on_withdraws_a_live_set_the_grant_does_not_cover() {
        let (h, vault) = developer_phone_harness();
        developer_install(&h, r#"["phone:rules"]"#);
        h.host.disable_developer_folders(&h.activation).unwrap();
        // A set left behind while the switch was off must be decided again when the switch is turned on.
        // A set that holds sends needs phone:sends, which this grant lacks.
        vault.seed("gw-a", PLUGIN, holding_set());
        let setting = h.host.developer_setting_ticket(&h.activation).unwrap();
        assert!(h.host.finish_developer_enable(setting, true).unwrap());
        assert_eq!(
            vault.withdrawn(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())],
            "the regrant check withdraws what the approved grant does not cover"
        );
        assert!(vault.live_sets().is_empty());
    }

    /// The `ui` reason-free refusal code a switch-on gets while a known withdrawal still fails.
    const PHONE_RULES_PENDING: &str = "plugin-phone-rules-pending";

    #[test]
    fn switching_developer_folders_on_withdraws_a_set_left_while_off_before_publishing_the_flag() {
        let (h, vault) = developer_phone_harness();
        developer_install(&h, r#"["phone:rules","phone:sends","messages:read:all"]"#);
        h.host.disable_developer_folders(&h.activation).unwrap();
        // A covered set left behind while the switch was off is an old-state debt: it is withdrawn
        // before the flag is published, not kept because the grant would cover it now.
        vault.seed("gw-a", PLUGIN, night_set());
        let setting = h.host.developer_setting_ticket(&h.activation).unwrap();
        assert!(h.host.finish_developer_enable(setting, true).unwrap());
        assert!(
            vault.live_sets().is_empty(),
            "the old-state check withdraws the set"
        );
        assert_eq!(
            vault.withdrawn(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())]
        );
        assert!(h.host.developer_folders_status(&h.activation).unwrap());
    }

    #[test]
    fn a_failed_switch_off_withdrawal_refuses_switching_on_while_it_still_fails() {
        let (h, vault) = developer_phone_harness();
        developer_install(&h, r#"["phone:rules","phone:sends","messages:read:all"]"#);
        vault.seed("gw-a", PLUGIN, night_set());
        vault.set_failing(true);
        h.host.disable_developer_folders(&h.activation).unwrap();
        assert_eq!(vault.live_sets().len(), 1, "the withdrawal failed");
        assert!(h.host.lock().phone_due, "the owed withdrawal stays due");
        let setting = h.host.developer_setting_ticket(&h.activation).unwrap();
        let refused = h.host.finish_developer_enable(setting, true);
        assert_eq!(
            refused.unwrap_err().code,
            PHONE_RULES_PENDING,
            "the old set is still owed, so the switch-on is refused"
        );
        assert!(
            !h.host.developer_folders_status(&h.activation).unwrap(),
            "the flag is still off"
        );
        assert!(h.host.lock().phone_due);
    }

    #[test]
    fn a_failed_switch_off_withdrawal_is_withdrawn_before_switching_on_once_the_vault_recovers() {
        let (h, vault) = developer_phone_harness();
        developer_install(&h, r#"["phone:rules","phone:sends","messages:read:all"]"#);
        vault.seed("gw-a", PLUGIN, night_set());
        vault.set_failing(true);
        h.host.disable_developer_folders(&h.activation).unwrap();
        vault.set_failing(false);
        let setting = h.host.developer_setting_ticket(&h.activation).unwrap();
        assert!(h.host.finish_developer_enable(setting, true).unwrap());
        assert!(
            vault.live_sets().is_empty(),
            "the old set is withdrawn first"
        );
        assert!(h.host.developer_folders_status(&h.activation).unwrap());
        assert!(!h.host.lock().phone_due);
    }

    #[test]
    fn a_precheck_error_leaves_the_switch_off() {
        let (h, vault) = developer_phone_harness();
        developer_install(&h, r#"["phone:rules","phone:sends","messages:read:all"]"#);
        h.host.disable_developer_folders(&h.activation).unwrap();
        // A live row the registry can no longer be read for: the precheck cannot decide it.
        vault.seed("gw-a", PLUGIN, night_set());
        std::fs::remove_file(
            h.activation
                .plugins_root
                .join(binding_key(&h.session))
                .join(".registry")
                .join("index.json"),
        )
        .unwrap();
        let setting = h.host.developer_setting_ticket(&h.activation).unwrap();
        assert!(
            h.host.finish_developer_enable(setting, true).is_err(),
            "an unreadable registry refuses the switch-on"
        );
        assert!(!h.host.developer_folders_status(&h.activation).unwrap());
    }

    #[test]
    fn a_switch_off_drains_a_developer_write_admitted_before_its_first_row_with_an_empty_vault() {
        let (h, vault) = developer_phone_harness();
        developer_install(&h, r#"["phone:rules","phone:sends","messages:read:all"]"#);
        // No row exists yet: the write is held after admission, inside its gate, before it inserts.
        race_write_against(
            &h,
            &vault,
            "phone.rules.set",
            set_args(),
            |host, activation| {
                host.disable_developer_folders(activation).unwrap();
            },
        );
        assert!(
            vault.live_sets().is_empty(),
            "the released write lands before the drain, and the drain removes it"
        );
        assert!(!h.host.developer_folders_status(&h.activation).unwrap());
    }

    #[test]
    fn a_switch_off_drains_a_developer_write_whose_instance_already_stopped() {
        let (h, vault) = developer_phone_harness();
        developer_install(&h, r#"["phone:rules","phone:sends","messages:read:all"]"#);
        race_write_against(
            &h,
            &vault,
            "phone.rules.set",
            set_args(),
            |host, activation| {
                // The action timed out and its runtime slot stopped; the admitted write is still in flight.
                host.lock().stop(PLUGIN);
                host.disable_developer_folders(activation).unwrap();
            },
        );
        assert!(vault.live_sets().is_empty());
    }

    #[test]
    fn a_developer_executor_that_survives_a_teardown_is_drained_by_the_rebuilt_host() {
        let (h, vault) = developer_phone_harness();
        developer_install(&h, r#"["phone:rules","phone:sends","messages:read:all"]"#);
        let instance = running_instance(&h);
        let broker = broker_of(&h);
        broker.set_phase(instance, CallPhase::Action);
        let (pause, handle) = pause_pair();
        *vault.pause_next_write.lock().unwrap() = Some(pause);
        let (writer_tx, writer_rx) = mpsc::channel();
        let writer = Arc::clone(&broker);
        thread::spawn(move || {
            let _ =
                writer_tx.send(writer.call(&plugin_ctx(instance), "phone.rules.set", set_args()));
        });
        handle
            .admitted
            .recv_timeout(HARNESS_TIMEOUT)
            .expect("the old executor's write was admitted");
        // Teardown: developer mode goes off with the old host, and the rebuilt host defaults to off.
        h.host.retire();
        let settling = settling_latch(&h);
        let (listed_tx, listed_rx) = mpsc::channel();
        let host = Arc::clone(&h.host);
        let activation = h.activation.clone();
        thread::spawn(move || {
            let _ = listed_tx.send(host.list(&activation).is_ok());
        });
        settling
            .recv_timeout(HARNESS_TIMEOUT)
            .expect("the rebuilt host's drain reached the gate");
        handle.release.send(()).unwrap();
        let _ = writer_rx
            .recv_timeout(HARNESS_TIMEOUT)
            .expect("the old write finished");
        assert!(listed_rx
            .recv_timeout(HARNESS_TIMEOUT)
            .expect("the rebuilt host finished listing"));
        assert!(vault.live_sets().is_empty());
        assert!(!h.host.developer_folders_status(&h.activation).unwrap());
    }

    #[test]
    fn a_switch_off_drains_every_developer_plugin() {
        let (h, vault) = developer_phone_harness();
        developer_install(&h, r#"["phone:rules","phone:sends","messages:read:all"]"#);
        developer_install_as(
            &h,
            "com.example.second",
            r#"["phone:rules","phone:sends","messages:read:all"]"#,
        );
        vault.seed("gw-a", PLUGIN, night_set());
        vault.seed("gw-a", "com.example.second", night_set());
        h.host.disable_developer_folders(&h.activation).unwrap();
        assert!(vault.live_sets().is_empty());
        assert_eq!(vault.calls(), 2, "one withdrawal per developer plugin");
    }

    /// Re-check 1: an unverified developer marker on an id that never wrote a rule owes nothing, so the
    /// unauthenticated record neither leaves the sweep due nor latches a failure.
    #[test]
    fn an_unverified_marker_that_never_wrote_a_rule_leaves_nothing_due() {
        let (h, _vault) = developer_phone_harness();
        let marker = "com.example.marker";
        h.host
            .commit_install(approved_package_for(
                &h,
                marker,
                "1.0.0",
                MAIN_JS,
                r#"["phone:rules"]"#,
            ))
            .unwrap();
        unseal_index_field(&h, marker, "developerFolder", json!(true));
        h.host.lock().phone_due = true;
        h.host.list(&h.activation).unwrap();
        assert!(
            !h.host.lock().phone_due,
            "an id with no rows owes no settlement"
        );
        assert!(!h.host.lock().phone_failed, "no failure is latched");
    }

    /// Re-check 2: a switch-off whose settlement failed leaves the sweep due. A signed plugin installed under
    /// the same id afterwards keeps its broker lease and its running instance through the next sweep.
    #[test]
    fn a_pending_switch_off_cleanup_never_cancels_a_signed_replacements_lease() {
        let (h, vault) = developer_phone_harness();
        developer_install(&h, r#"["phone:rules","phone:sends","messages:read:all"]"#);
        vault.seed("gw-a", PLUGIN, night_set());
        vault.set_failing(true);
        h.host.disable_developer_folders(&h.activation).unwrap();
        assert!(h.host.lock().phone_due, "the failed settlement stays due");
        vault.set_failing(false);
        h.host
            .commit_install(approved_package_for(
                &h,
                PLUGIN,
                "1.0.0",
                MAIN_JS,
                r#"["phone:rules"]"#,
            ))
            .unwrap();
        h.host.reload(&h.activation, PLUGIN).unwrap();
        let instance = running_instance_for(&h, PLUGIN);
        h.host.lock().phone_due = true;
        h.host.list(&h.activation).unwrap();
        assert_eq!(
            slot_instance(&h, PLUGIN),
            Some(instance),
            "the signed replacement is still running"
        );
        assert!(
            broker_of(&h).phase_of(instance).is_some(),
            "the signed replacement's broker lease was not cancelled"
        );
    }

    /// Re-check 3: a developer owner whose answer is unknown keeps its set and the cleanup owed, and an
    /// unknown owner does not refuse switching developer folders on.
    #[test]
    fn an_unknown_developer_owner_keeps_its_set_and_does_not_refuse_switching_on() {
        let (h, vault) = developer_phone_harness();
        developer_install(&h, r#"["phone:rules","phone:sends","messages:read:all"]"#);
        vault.seed("gw-a", PLUGIN, night_set());
        unseal_index_field(&h, PLUGIN, "recordVersion", json!(999));
        h.host.disable_developer_folders(&h.activation).unwrap();
        assert_eq!(
            vault.live_sets().len(),
            1,
            "an unknown answer withdraws nothing"
        );
        assert!(vault.withdrawn().is_empty());
        assert!(h.host.lock().phone_due, "the cleanup stays due");
        let ticket = h.host.developer_setting_ticket(&h.activation).unwrap();
        let on = h
            .host
            .finish_developer_enable(ticket, true)
            .expect("an unknown owner does not refuse switching on");
        assert!(on);
        assert_eq!(vault.live_sets().len(), 1);
        assert!(h.host.lock().phone_due);
    }

    /// Re-check 4: a switch-off waits for every write admitted by an instance that already stopped, and
    /// the same sweep settles both rows, which exist only once their writes are released.
    #[test]
    fn a_switch_off_waits_for_every_admitted_write_and_settles_their_rows_in_one_sweep() {
        let (h, vault) = developer_phone_harness();
        let second = "com.example.second";
        developer_install(&h, r#"["phone:rules","phone:sends","messages:read:all"]"#);
        developer_install_as(
            &h,
            second,
            r#"["phone:rules","phone:sends","messages:read:all"]"#,
        );
        let broker = broker_of(&h);
        let mut held = BTreeMap::new();
        for id in [PLUGIN, second] {
            let instance = running_instance_for(&h, id);
            broker.set_phase(instance, CallPhase::Action);
            let (pause, handle) = pause_pair();
            *vault.pause_next_write.lock().unwrap() = Some(pause);
            let (writer_tx, writer_rx) = mpsc::channel();
            let writer = Arc::clone(&broker);
            let owner = id.to_owned();
            thread::spawn(move || {
                let _ = writer_tx.send(writer.call(
                    &plugin_ctx_for(&owner, instance),
                    "phone.rules.set",
                    set_args(),
                ));
            });
            handle
                .admitted
                .recv_timeout(HARNESS_TIMEOUT)
                .expect("the write was admitted");
            // The instance stops while its write is held inside its gate, before the row exists.
            h.host.lock().stop(id);
            held.insert(id.to_owned(), (handle, writer_rx));
        }
        let (arrivals_tx, arrivals_rx) = mpsc::channel();
        h.host.lock().phone_gates.watch_arrivals(arrivals_tx);
        let (done_tx, done_rx) = mpsc::channel();
        let host = Arc::clone(&h.host);
        let activation = h.activation.clone();
        thread::spawn(move || {
            let _ = done_tx.send(host.disable_developer_folders(&activation).is_ok());
        });
        for _ in 0..2 {
            let id = arrivals_rx
                .recv_timeout(HARNESS_TIMEOUT)
                .expect("the switch-off reached another held gate");
            let (handle, writer_rx) = held.remove(&id).expect("each held gate is reached once");
            assert!(done_rx.try_recv().is_err());
            handle.release.send(()).unwrap();
            let _ = writer_rx
                .recv_timeout(HARNESS_TIMEOUT)
                .expect("the write finished");
        }
        assert!(done_rx
            .recv_timeout(HARNESS_TIMEOUT)
            .expect("the switch-off finished"));
        assert!(
            vault.live_sets().is_empty(),
            "both released rows are settled by the same sweep"
        );
    }

    #[test]
    fn a_switch_off_leaves_a_signed_plugin_running_and_its_sets_in_place() {
        let (h, vault) = developer_phone_harness();
        let signed = "com.example.signed";
        h.host
            .commit_install(approved_package_for(
                &h,
                signed,
                "1.0.0",
                MAIN_JS,
                r#"["phone:rules"]"#,
            ))
            .unwrap();
        developer_install(&h, r#"["phone:rules","phone:sends","messages:read:all"]"#);
        vault.seed("gw-a", PLUGIN, night_set());
        vault.seed("gw-a", signed, night_set());
        let signed_instance = match h.host.lock().slots.get(signed) {
            Some(Slot::Running(running)) => running.instance,
            _ => panic!("the signed plugin is running"),
        };
        h.host.disable_developer_folders(&h.activation).unwrap();
        assert_eq!(
            vault.live_sets(),
            vec![("gw-a".to_owned(), signed.to_owned())],
            "only the developer plugin's set is withdrawn"
        );
        assert_eq!(vault.calls(), 1);
        assert!(matches!(
            h.host.lock().slots.get(signed),
            Some(Slot::Running(running)) if running.instance == signed_instance
        ));
    }

    /// The clock the registry tests set. The host's store reads it through `set_test_clock`.
    #[derive(Clone)]
    struct RegistryClock(Arc<std::sync::atomic::AtomicU64>);

    impl RegistryClock {
        fn at(secs: u64) -> Self {
            Self(Arc::new(std::sync::atomic::AtomicU64::new(secs * 1000)))
        }

        fn set_secs(&self, secs: u64) {
            self.0
                .store(secs * 1000, std::sync::atomic::Ordering::SeqCst);
        }
    }

    impl Clock for RegistryClock {
        fn now_millis(&self) -> u64 {
            self.0.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    const REG_ISSUED: u64 = 1_000_000;
    const REG_EXPIRES: u64 = REG_ISSUED + 3_600;
    /// The end of the grace period after `REG_EXPIRES`: the first time the host may withdraw.
    const GRACE_DEADLINE: u64 = REG_EXPIRES + REGISTRY_STATUS_GRACE_SECS;

    /// A harness whose store judges time with `clock`, with a phone vault and no plugin installed.
    fn registry_phone_harness(clock: &RegistryClock) -> (Harness, Arc<Vault>) {
        let h = harness();
        let vault = Arc::new(Vault::with_gateway("gw-a"));
        h.host.set_test_phone(vault.clone());
        h.host.set_test_clock(Arc::new(clock.clone()));
        (h, vault)
    }

    /// A registry release of `PLUGIN` signed with a deterministic test key.
    struct RegistryRelease {
        signing: p256::ecdsa::SigningKey,
        key: peppy_plugin_signature::PublisherKey,
        approval: peppy_plugin_signature::registry::SignedReleaseApproval,
    }

    fn sign_registry(signing: &p256::ecdsa::SigningKey, digest: [u8; 32]) -> String {
        use base64::{engine::general_purpose::STANDARD, Engine};
        use p256::ecdsa::{signature::hazmat::PrehashSigner, Signature};
        let signature: Signature = signing.sign_prehash(&digest).unwrap();
        STANDARD.encode(signature.to_der().as_bytes())
    }

    fn registry_status(
        signing: &p256::ecdsa::SigningKey,
        approval: &peppy_plugin_signature::registry::ReleaseApproval,
        generation: u64,
        published: bool,
        issued_at: u64,
        expires_at: u64,
    ) -> peppy_plugin_signature::registry::SignedReleaseStatus {
        use peppy_plugin_signature::registry::{ReleaseStatus, SignedReleaseStatus};
        let status = ReleaseStatus {
            serial: approval.serial,
            archive_sha256: approval.archive_sha256.clone(),
            generation,
            published,
            issued_at,
            expires_at,
        };
        SignedReleaseStatus {
            signature: sign_registry(signing, status.digest().unwrap()),
            status,
        }
    }

    /// Installs `PLUGIN` from a registry release whose first status runs from `REG_ISSUED` to `expires`,
    /// with `permissions`, through the store the host opened. Nothing else in the host runs it.
    fn registry_install(
        h: &Harness,
        clock: &RegistryClock,
        permissions: &str,
        expires: u64,
    ) -> RegistryRelease {
        use p256::pkcs8::{EncodePublicKey, LineEnding};
        use peppy_plugin_signature::registry::{ReleaseApproval, SignedReleaseApproval};
        use sha2::{Digest, Sha256};
        clock.set_secs(REG_ISSUED);
        h.host.list(&h.activation).unwrap();
        let manifest = format!(
            r#"{{"id":"{PLUGIN}","name":"Race","version":"1.0.0","apiVersion":1,"main":"main.js","permissions":{permissions},"origins":[],"contributes":{{"views":[{{"id":"inbox","title":"Inbox"}}],"messageActions":[{{"id":"translate","title":"Translate"}}]}}}}"#
        );
        let bytes = plugin_zip_manifest(&manifest, MAIN_JS);
        let signing = p256::ecdsa::SigningKey::from_bytes((&[11u8; 32]).into()).unwrap();
        let pem = signing
            .verifying_key()
            .to_public_key_pem(LineEnding::LF)
            .unwrap();
        let key = peppy_plugin_signature::PublisherKey::from_pem(&pem).unwrap();
        let release = ReleaseApproval {
            plugin_id: PLUGIN.into(),
            version: "1.0.0".into(),
            archive_sha256: Sha256::digest(&bytes)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
            archive_size: bytes.len() as u64,
            source_repo_id: 42,
            source_commit: "a".repeat(40),
            serial: 7,
        };
        let approval = SignedReleaseApproval {
            signature: sign_registry(&signing, release.digest().unwrap()),
            approval: release,
        };
        let status = registry_status(&signing, &approval.approval, 3, true, REG_ISSUED, expires);
        let verified = peppy_plugin_package::verify_registry_package(
            &bytes,
            &approval.approval,
            &approval,
            &status,
            &key,
            REG_ISSUED,
            0,
        )
        .unwrap();
        let mut state = h.host.lock();
        let store = state.store_mut().unwrap();
        let preview = store.preview_registry_package(verified, &key).unwrap();
        store.install(&preview.preview_id).unwrap();
        RegistryRelease {
            signing,
            key,
            approval,
        }
    }

    /// A manifest for the grace table, which only reads its permissions.
    fn grace_manifest() -> peppy_plugin_api::PluginManifest {
        serde_json::from_str(
            r#"{"id":"com.example.race","name":"Race","version":"1.0.0","apiVersion":1,"main":"main.js","permissions":["phone:rules"],"origins":[],"contributes":{"views":[{"id":"inbox","title":"Inbox"}]}}"#,
        )
        .unwrap()
    }

    #[test]
    fn the_registry_grace_keeps_rules_until_the_grace_period_ends() {
        let manifest = grace_manifest();
        let lapsed = |expired_at| {
            Ok(Approval::Lapsed {
                manifest: Box::new(manifest.clone()),
                expired_at,
            })
        };
        let expired = REG_EXPIRES;
        assert!(matches!(
            authority_at(
                lapsed(expired),
                true,
                expired + REGISTRY_STATUS_GRACE_SECS - 1
            ),
            Ok(Some(_))
        ));
        assert!(matches!(
            authority_at(lapsed(expired), true, expired + REGISTRY_STATUS_GRACE_SECS),
            Ok(None)
        ));
        // Near the top of the range the sum saturates instead of wrapping.
        let high = u64::MAX - 10;
        assert!(matches!(
            authority_at(lapsed(high), true, u64::MAX - 1),
            Ok(Some(_))
        ));
        assert!(matches!(
            authority_at(lapsed(high), true, u64::MAX),
            Ok(None)
        ));
        let current = Ok(Approval::Approved {
            manifest: Box::new(manifest.clone()),
            provenance: InstalledProvenance::Registry,
            status_expires_at: Some(expired),
        });
        assert!(matches!(
            authority_at(current, true, expired - 1),
            Ok(Some(_))
        ));
        assert!(matches!(
            authority_at(Ok(Approval::NotApproved), true, expired),
            Ok(None)
        ));
        assert!(matches!(
            authority_at(Err(PackageError::NotApproved), true, expired),
            Err(())
        ));
    }

    #[test]
    fn a_lapsed_registry_plugin_inside_the_grace_keeps_its_rules_and_sets_a_recheck_time() {
        let clock = RegistryClock::at(REG_ISSUED);
        let (h, vault) = registry_phone_harness(&clock);
        registry_install(&h, &clock, r#"["phone:rules"]"#, REG_EXPIRES);
        vault.seed("gw-a", PLUGIN, night_set());
        clock.set_secs(REG_EXPIRES + 10);
        h.host.lock().phone_due = true;
        h.host.list(&h.activation).unwrap();
        assert_eq!(
            vault.live_sets(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())],
            "kept inside the grace period"
        );
        assert_eq!(h.host.lock().phone_recheck_at, Some(GRACE_DEADLINE));
        assert!(
            !h.host.lock().phone_failed,
            "a lapse inside the grace is not a failure"
        );
        assert!(!h.host.lock().phone_due);
    }

    #[test]
    fn the_next_plugin_list_read_past_the_grace_withdraws_a_lapsed_plugins_rules() {
        let clock = RegistryClock::at(REG_ISSUED);
        let (h, vault) = registry_phone_harness(&clock);
        registry_install(&h, &clock, r#"["phone:rules"]"#, REG_EXPIRES);
        vault.seed("gw-a", PLUGIN, night_set());
        clock.set_secs(REG_EXPIRES + 10);
        h.host.lock().phone_due = true;
        h.host.list(&h.activation).unwrap();
        clock.set_secs(GRACE_DEADLINE);
        // No flag is set: the recorded deadline alone makes the sweep due.
        h.host.list(&h.activation).unwrap();
        assert!(
            vault.live_sets().is_empty(),
            "withdrawn once the grace ends"
        );
        assert_eq!(h.host.lock().phone_recheck_at, None);
    }

    #[test]
    fn a_lifecycle_mutation_on_another_plugin_past_the_grace_withdraws_a_lapsed_plugins_rules() {
        let clock = RegistryClock::at(REG_ISSUED);
        let (h, vault) = registry_phone_harness(&clock);
        registry_install(&h, &clock, r#"["phone:rules"]"#, REG_EXPIRES);
        vault.seed("gw-a", PLUGIN, night_set());
        // An unrelated signed plugin; its own mutation settles only itself.
        let other = "com.example.signed";
        h.host
            .commit_install(approved_package_for(
                &h,
                other,
                "1.0.0",
                MAIN_JS,
                r#"["phone:rules"]"#,
            ))
            .unwrap();
        clock.set_secs(REG_EXPIRES + 10);
        h.host.lock().phone_due = true;
        h.host.list(&h.activation).unwrap();
        assert!(!h.host.lock().phone_due, "the clean sweep settled");
        clock.set_secs(GRACE_DEADLINE);
        assert!(
            !h.host.lock().phone_due,
            "only the recorded deadline can trigger the next sweep"
        );
        h.host
            .set_enabled(&h.activation, other, false)
            .expect("an unrelated mutation runs");
        assert!(
            vault.live_sets().is_empty(),
            "the guarded sweep of an unrelated mutation withdraws the lapsed rules"
        );
    }

    #[test]
    fn a_renewed_status_before_the_deadline_moves_the_recheck_later_and_withdraws_nothing() {
        let clock = RegistryClock::at(REG_ISSUED);
        let (h, vault) = registry_phone_harness(&clock);
        let release = registry_install(&h, &clock, r#"["phone:rules"]"#, REG_EXPIRES);
        vault.seed("gw-a", PLUGIN, night_set());
        clock.set_secs(REG_EXPIRES - 100);
        h.host.lock().phone_due = true;
        h.host.list(&h.activation).unwrap();
        assert_eq!(h.host.lock().phone_recheck_at, Some(GRACE_DEADLINE));
        // A status under the 24-hour lifetime limit, renewed before the old expiry.
        let renewed_expires = REG_EXPIRES - 100 + 86_000;
        let renewed = registry_status(
            &release.signing,
            &release.approval.approval,
            4,
            true,
            REG_EXPIRES - 100,
            renewed_expires,
        );
        {
            let mut state = h.host.lock();
            state
                .store_mut()
                .unwrap()
                .load_registry(PLUGIN, &renewed, &release.key)
                .unwrap();
        }
        // The old deadline passes. The renewed install is lapsed but still inside its own grace.
        clock.set_secs(GRACE_DEADLINE);
        h.host.list(&h.activation).unwrap();
        assert_eq!(
            vault.live_sets(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())],
            "nothing is withdrawn at the old deadline"
        );
        assert_eq!(
            h.host.lock().phone_recheck_at,
            Some(renewed_expires + REGISTRY_STATUS_GRACE_SECS),
            "the recheck moves to the renewed status's grace end"
        );
    }

    #[test]
    fn enabling_a_lapsed_plugin_past_the_grace_withdraws_first_and_then_proceeds() {
        let clock = RegistryClock::at(REG_ISSUED);
        let (h, vault) = registry_phone_harness(&clock);
        registry_install(&h, &clock, r#"["phone:rules"]"#, REG_EXPIRES);
        h.host.list(&h.activation).unwrap();
        assert!(
            !h.host.lock().phone_due,
            "a clean due state before the regrant"
        );
        vault.seed("gw-a", PLUGIN, night_set());
        clock.set_secs(GRACE_DEADLINE + 1);
        // The precheck alone, before any store change: the lapsed rules are withdrawn first.
        h.host
            .lock()
            .clear_before_regrant(PLUGIN)
            .expect("the precheck withdraws the known debt");
        assert_eq!(
            vault.withdrawn(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())],
            "withdrawn by the precheck"
        );
        assert!(vault.live_sets().is_empty());
        h.host
            .set_enabled(&h.activation, PLUGIN, true)
            .expect("the regrant then proceeds");
    }

    #[test]
    fn enabling_a_lapsed_plugin_inside_the_grace_keeps_its_rules() {
        let clock = RegistryClock::at(REG_ISSUED);
        let (h, vault) = registry_phone_harness(&clock);
        registry_install(&h, &clock, r#"["phone:rules"]"#, REG_EXPIRES);
        vault.seed("gw-a", PLUGIN, night_set());
        clock.set_secs(REG_EXPIRES + 10);
        // Lapsed but inside the grace: the regrant keeps the live rules.
        h.host
            .set_enabled(&h.activation, PLUGIN, true)
            .expect("enabling inside the grace proceeds");
        assert!(
            vault.withdrawn().is_empty(),
            "nothing is withdrawn inside the grace"
        );
        assert_eq!(
            vault.live_sets(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())]
        );
    }

    #[test]
    fn a_failed_withdrawal_past_the_grace_refuses_the_regrant_and_leaves_reconciliation_due() {
        let clock = RegistryClock::at(REG_ISSUED);
        let (h, vault) = registry_phone_harness(&clock);
        registry_install(&h, &clock, r#"["phone:rules"]"#, REG_EXPIRES);
        vault.seed("gw-a", PLUGIN, night_set());
        clock.set_secs(GRACE_DEADLINE + 1);
        vault.set_failing(true);
        let refused = h.host.set_enabled(&h.activation, PLUGIN, true);
        assert_eq!(refused.unwrap_err().code, PHONE_RULES_PENDING);
        assert!(h.host.lock().phone_due, "the owed withdrawal stays due");
        assert_eq!(
            vault.live_sets(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())]
        );
    }

    #[test]
    fn a_lapsed_plugin_without_rules_on_a_phone_schedules_its_future_deadline() {
        let clock = RegistryClock::at(REG_ISSUED);
        let (h, _vault) = registry_phone_harness(&clock);
        registry_install(&h, &clock, r#"["phone:rules"]"#, REG_EXPIRES);
        clock.set_secs(REG_EXPIRES + 10);
        h.host.lock().phone_due = true;
        h.host.list(&h.activation).unwrap();
        assert_eq!(
            h.host.lock().phone_recheck_at,
            Some(GRACE_DEADLINE),
            "a registry install with no rules still has a deadline the host must notice"
        );
        assert!(!h.host.lock().phone_failed);
    }

    /// C1: a developer marker the index cannot authenticate never stops a signed instance or withdraws.
    #[test]
    fn an_unverified_developer_marker_neither_stops_a_signed_instance_nor_withdraws_its_set() {
        let (h, vault) = developer_phone_harness();
        let signed = "com.example.signed";
        h.host
            .commit_install(approved_package_for(
                &h,
                signed,
                "1.0.0",
                MAIN_JS,
                r#"["phone:rules"]"#,
            ))
            .unwrap();
        // A fresh install does not start the plugin; a reload of an enabled, approved one does.
        h.host.reload(&h.activation, signed).unwrap();
        let instance = running_instance_for(&h, signed);
        let broker = broker_of(&h);
        broker.set_phase(instance, CallPhase::Action);
        let (pause, handle) = pause_pair();
        *vault.pause_next_write.lock().unwrap() = Some(pause);
        let (writer_tx, writer_rx) = mpsc::channel();
        let writer = Arc::clone(&broker);
        thread::spawn(move || {
            let _ = writer_tx.send(writer.call(
                &plugin_ctx_for(signed, instance),
                "phone.rules.set",
                set_args(),
            ));
        });
        handle
            .admitted
            .recv_timeout(HARNESS_TIMEOUT)
            .expect("the signed plugin's first write was admitted");
        unseal_index_field(&h, signed, "developerFolder", json!(true));
        let (arrivals_tx, arrivals_rx) = mpsc::channel();
        h.host.lock().phone_gates.watch_arrivals(arrivals_tx);
        let (done_tx, done_rx) = mpsc::channel();
        let host = Arc::clone(&h.host);
        let activation = h.activation.clone();
        thread::spawn(move || {
            let _ = done_tx.send(host.disable_developer_folders(&activation).is_ok());
        });
        assert_eq!(
            arrivals_rx.recv_timeout(HARNESS_TIMEOUT).unwrap(),
            signed,
            "switch-off reached the signed plugin's held gate"
        );
        handle.release.send(()).unwrap();
        let _ = writer_rx
            .recv_timeout(HARNESS_TIMEOUT)
            .expect("the write finished");
        assert!(done_rx
            .recv_timeout(HARNESS_TIMEOUT)
            .expect("the sweep finished"));
        assert_eq!(
            slot_instance(&h, signed),
            Some(instance),
            "the signed instance is still running, under the same instance"
        );
        assert_eq!(
            vault.live_sets(),
            vec![("gw-a".to_owned(), signed.to_owned())],
            "the released write's set is still on the phone"
        );
        assert_eq!(vault.calls(), 0, "nothing was withdrawn");
    }

    /// C1 mirror: a pre-existing set under an unverifiable marker is kept and its instance not stopped.
    #[test]
    fn an_unverified_developer_marker_keeps_a_preexisting_set_and_the_instance() {
        let (h, vault) = developer_phone_harness();
        let signed = "com.example.signed";
        h.host
            .commit_install(approved_package_for(
                &h,
                signed,
                "1.0.0",
                MAIN_JS,
                r#"["phone:rules"]"#,
            ))
            .unwrap();
        // A fresh install does not start the plugin; a reload of an enabled, approved one does.
        h.host.reload(&h.activation, signed).unwrap();
        let instance = running_instance_for(&h, signed);
        vault.seed("gw-a", signed, night_set());
        unseal_index_field(&h, signed, "developerFolder", json!(true));
        h.host.lock().phone_due = true;
        h.host.list(&h.activation).unwrap();
        assert_eq!(slot_instance(&h, signed), Some(instance), "not stopped");
        assert_eq!(
            vault.live_sets(),
            vec![("gw-a".to_owned(), signed.to_owned())]
        );
        assert_eq!(vault.calls(), 0);
    }

    /// C2: a switch-off that stopped a developer plugin keeps its drain due while the index is missing.
    #[test]
    fn a_missing_index_keeps_a_switch_off_drain_due_until_the_index_returns() {
        let (h, vault) = developer_phone_harness();
        developer_install(&h, r#"["phone:rules","phone:sends","messages:read:all"]"#);
        let instance = running_instance(&h);
        let broker = broker_of(&h);
        broker.set_phase(instance, CallPhase::Action);
        let (pause, handle) = pause_pair();
        *vault.pause_next_write.lock().unwrap() = Some(pause);
        let (writer_tx, writer_rx) = mpsc::channel();
        let writer = Arc::clone(&broker);
        thread::spawn(move || {
            let _ =
                writer_tx.send(writer.call(&plugin_ctx(instance), "phone.rules.set", set_args()));
        });
        handle
            .admitted
            .recv_timeout(HARNESS_TIMEOUT)
            .expect("the developer plugin's first write was admitted");
        let path = index_file(&h);
        let saved = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let settling = settling_latch(&h);
        let (done_tx, done_rx) = mpsc::channel();
        let host = Arc::clone(&h.host);
        let activation = h.activation.clone();
        thread::spawn(move || {
            let _ = done_tx.send(host.disable_developer_folders(&activation).is_ok());
        });
        settling
            .recv_timeout(HARNESS_TIMEOUT)
            .expect("the switch-off reached the developer plugin's gate");
        handle.release.send(()).unwrap();
        let _ = writer_rx
            .recv_timeout(HARNESS_TIMEOUT)
            .expect("the write finished");
        assert!(done_rx
            .recv_timeout(HARNESS_TIMEOUT)
            .expect("the switch-off finished"));
        assert_eq!(
            vault.live_sets().len(),
            1,
            "the released write landed, and nothing withdrew it while the registry was unreadable"
        );
        assert!(h.host.lock().phone_due, "the drain stays due");
        assert!(
            h.host.lock().phone_failed,
            "the owed drain is recorded as a failure"
        );
        std::fs::write(&path, saved).unwrap();
        h.host.list(&h.activation).unwrap();
        assert!(
            vault.live_sets().is_empty(),
            "the next entry withdraws it once the index is back"
        );
        assert!(!h.host.lock().phone_due);
    }

    /// C3: a registry install with no rules yet still schedules its future deadline.
    #[test]
    fn a_registry_plugin_without_rules_schedules_its_future_deadline() {
        let clock = RegistryClock::at(REG_ISSUED);
        let (h, _vault) = registry_phone_harness(&clock);
        registry_install(&h, &clock, r#"["phone:rules"]"#, REG_EXPIRES);
        clock.set_secs(REG_ISSUED + 10);
        h.host.lock().phone_due = true;
        h.host.list(&h.activation).unwrap();
        assert_eq!(h.host.lock().phone_recheck_at, Some(GRACE_DEADLINE));
    }

    /// C3: a first set written after the sweep is withdrawn once the deadline passes, with no mutation.
    #[test]
    fn a_first_set_written_after_the_scan_is_withdrawn_past_the_deadline_with_no_other_mutation() {
        let clock = RegistryClock::at(REG_ISSUED);
        let (h, vault) = registry_phone_harness(&clock);
        registry_install(&h, &clock, r#"["phone:rules"]"#, REG_EXPIRES);
        clock.set_secs(REG_ISSUED + 10);
        h.host.lock().phone_due = true;
        h.host.list(&h.activation).unwrap();
        vault.seed("gw-a", PLUGIN, night_set());
        clock.set_secs(GRACE_DEADLINE);
        h.host.list(&h.activation).unwrap();
        assert!(
            vault.live_sets().is_empty(),
            "the scheduled deadline noticed the first set"
        );
    }

    /// C3: a non-owner whose deadline has passed schedules nothing and starts no second sweep.
    #[test]
    fn a_non_owner_past_its_deadline_sets_no_recheck_and_runs_no_second_sweep() {
        let clock = RegistryClock::at(REG_ISSUED);
        let (h, vault) = registry_phone_harness(&clock);
        registry_install(&h, &clock, r#"["phone:rules"]"#, REG_EXPIRES);
        clock.set_secs(GRACE_DEADLINE + 1);
        h.host.lock().phone_due = true;
        h.host.list(&h.activation).unwrap();
        assert_eq!(h.host.lock().phone_recheck_at, None);
        let reads = vault.written_calls();
        h.host.list(&h.activation).unwrap();
        assert_eq!(vault.written_calls(), reads, "no second sweep");
    }

    /// C5: a deadline-triggered attempt that cannot read the registry arms due before it fails.
    #[test]
    fn a_deadline_sweep_that_cannot_read_the_registry_arms_due_before_it_fails() {
        let clock = RegistryClock::at(REG_ISSUED);
        let (h, vault) = registry_phone_harness(&clock);
        registry_install(&h, &clock, r#"["phone:rules"]"#, REG_EXPIRES);
        vault.seed("gw-a", PLUGIN, night_set());
        clock.set_secs(REG_EXPIRES + 10);
        h.host.lock().phone_due = true;
        h.host.list(&h.activation).unwrap();
        assert!(!h.host.lock().phone_due, "the clean host settled");
        clock.set_secs(GRACE_DEADLINE);
        let path = index_file(&h);
        let saved = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        h.host.list(&h.activation).unwrap();
        assert!(
            h.host.lock().phone_due,
            "a deadline-triggered attempt arms due before its first read"
        );
        vault.set_failing_written(true);
        let refused = h.host.set_enabled(&h.activation, PLUGIN, true);
        assert_eq!(
            refused.unwrap_err().code,
            PHONE_RULES_PENDING,
            "a regrant whose scan fails is refused while the deadline sweep is owed"
        );
        vault.set_failing_written(false);
        std::fs::write(&path, saved).unwrap();
    }

    /// C5: the first deadline-triggered entry's written-set scan fails, so the attempt is owed before it.
    #[test]
    fn a_deadline_entry_whose_first_scan_fails_arms_due() {
        let clock = RegistryClock::at(REG_ISSUED);
        let (h, vault) = registry_phone_harness(&clock);
        registry_install(&h, &clock, r#"["phone:rules"]"#, REG_EXPIRES);
        vault.seed("gw-a", PLUGIN, night_set());
        clock.set_secs(REG_EXPIRES + 10);
        h.host.lock().phone_due = true;
        h.host.list(&h.activation).unwrap();
        assert!(
            !h.host.lock().phone_due,
            "the clean sweep scheduled the deadline"
        );
        clock.set_secs(GRACE_DEADLINE);
        vault.set_failing_written(true);
        h.host.list(&h.activation).unwrap();
        assert!(
            h.host.lock().phone_due,
            "the owed attempt is armed before its first scan"
        );
        assert!(h.host.lock().phone_failed);
        vault.set_failing_written(false);
        h.host.list(&h.activation).unwrap();
        assert!(
            !h.host.lock().phone_due,
            "the next entry completes the attempt"
        );
        assert!(vault.live_sets().is_empty());
    }

    /// C7: a complete sweep clears a latch an earlier failure set, when the only registry plugin is lapsed
    /// inside its grace.
    #[test]
    fn a_complete_sweep_clears_a_latch_when_the_only_registry_plugin_is_lapsed_inside_the_grace() {
        let clock = RegistryClock::at(REG_ISSUED);
        let (h, vault) = registry_phone_harness(&clock);
        registry_install(&h, &clock, r#"["phone:rules"]"#, REG_EXPIRES);
        vault.seed("gw-a", PLUGIN, night_set());
        clock.set_secs(REG_EXPIRES + 10);
        {
            let mut state = h.host.lock();
            state.phone_failed = true;
            state.phone_due = true;
        }
        h.host.list(&h.activation).unwrap();
        assert!(
            !h.host.lock().phone_failed,
            "the complete healthy sweep clears the latch"
        );
        assert_eq!(
            vault.live_sets(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())]
        );
    }

    #[test]
    fn reloading_a_plugin_arms_reconciliation_for_the_instance_it_retires() {
        let (h, _vault) = phone_harness();
        install_with(&h, MAIN_JS, r#"["phone:rules"]"#);
        h.host.list(&h.activation).unwrap();
        assert!(!h.host.lock().phone_due, "the list settles the host");
        h.host.reload(&h.activation, PLUGIN).unwrap();
        assert!(
            h.host.lock().phone_due,
            "the retired instance's sets are owed a settlement"
        );
    }

    #[test]
    fn a_grant_change_that_drops_phone_rules_withdraws_all_on_reinstall() {
        let (h, vault) = phone_harness();
        install_with(&h, MAIN_JS, "[]");
        assert_eq!(vault.calls(), 1);
    }

    /// A vault read that can fail, and can retire the host or cancel the session from inside the read,
    /// as a teardown overlapping the read would.
    struct Probe {
        host: Weak<Host>,
        session: Arc<Session>,
        free_reads: Mutex<Vec<bool>>,
        retire_on_read: std::sync::atomic::AtomicBool,
        cancel_on_read: std::sync::atomic::AtomicBool,
        fail_reads: std::sync::atomic::AtomicBool,
    }

    impl Probe {
        fn for_harness(h: &Harness) -> Self {
            Self {
                host: Arc::downgrade(&h.host),
                session: Arc::clone(&h.session),
                free_reads: Mutex::new(Vec::new()),
                retire_on_read: std::sync::atomic::AtomicBool::new(false),
                cancel_on_read: std::sync::atomic::AtomicBool::new(false),
                fail_reads: std::sync::atomic::AtomicBool::new(false),
            }
        }

        fn read(&self) -> Result<(), peppy_plugin_api::HostError> {
            if let Some(host) = self.host.upgrade() {
                let free = host.state.try_lock().is_ok();
                self.free_reads.lock().unwrap().push(free);
                if free
                    && self
                        .retire_on_read
                        .load(std::sync::atomic::Ordering::SeqCst)
                {
                    host.retire();
                }
            }
            if self
                .cancel_on_read
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                self.session.cancel.cancel();
            }
            if self.fail_reads.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(peppy_plugin_api::HostError {
                    code: peppy_plugin_api::HostErrorCode::Unavailable,
                    message: "locked".to_owned(),
                });
            }
            Ok(())
        }
    }

    impl PhoneRulesPort for Probe {
        fn gateways(&self) -> Result<Vec<phone::Gateway>, peppy_plugin_api::HostError> {
            self.read()?;
            Ok(vec![phone::Gateway {
                id: "gw-a".to_owned(),
                label: None,
            }])
        }

        fn stored(
            &self,
            _: &str,
            _: &str,
        ) -> Result<Option<phone::StoredRules>, peppy_plugin_api::HostError> {
            self.read()?;
            Ok(None)
        }

        fn write(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &peppy_phone_rules::RuleSet,
        ) -> Result<bool, peppy_plugin_api::HostError> {
            Ok(true)
        }

        fn withdraw(&self, _: &str, _: &str) -> Result<bool, peppy_plugin_api::HostError> {
            Ok(true)
        }

        fn withdraw_everywhere(&self, _: &str) -> Result<u32, peppy_plugin_api::HostError> {
            Ok(0)
        }

        fn written(&self) -> Result<Vec<(String, String)>, peppy_plugin_api::HostError> {
            Ok(Vec::new())
        }

        fn matches(
            &self,
            _: &str,
            _: &str,
            _: Option<&phone::MatchCursor>,
            _: u32,
        ) -> Result<Vec<phone::MatchRow>, peppy_plugin_api::HostError> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn phone_rules_reads_the_vault_outside_the_host_lock() {
        let h = harness();
        install(&h);
        let probe = Arc::new(Probe::for_harness(&h));
        h.host.set_test_phone(probe.clone());
        h.host.phone_rules(&h.activation).unwrap();
        let free = probe.free_reads.lock().unwrap().clone();
        assert!(!free.is_empty());
        assert!(free.iter().all(|free| *free));
    }

    #[test]
    fn a_phone_rules_read_that_straddles_a_teardown_is_stale() {
        let h = harness();
        install(&h);
        let probe = Arc::new(Probe::for_harness(&h));
        probe
            .retire_on_read
            .store(true, std::sync::atomic::Ordering::SeqCst);
        h.host.set_test_phone(probe.clone());
        assert_eq!(
            h.host.phone_rules(&h.activation).unwrap_err().code,
            "plugin-stale"
        );
    }

    #[test]
    fn a_vault_error_overlapping_a_teardown_is_stale() {
        let h = harness();
        install(&h);
        let probe = Arc::new(Probe::for_harness(&h));
        probe
            .retire_on_read
            .store(true, std::sync::atomic::Ordering::SeqCst);
        probe
            .fail_reads
            .store(true, std::sync::atomic::Ordering::SeqCst);
        h.host.set_test_phone(probe.clone());
        assert_eq!(
            h.host.phone_rules(&h.activation).unwrap_err().code,
            "plugin-stale"
        );
    }

    #[test]
    fn a_session_cancelled_before_the_fence_trips_is_stale() {
        let h = harness();
        install(&h);
        let probe = Arc::new(Probe::for_harness(&h));
        probe
            .cancel_on_read
            .store(true, std::sync::atomic::Ordering::SeqCst);
        h.host.set_test_phone(probe.clone());
        assert_eq!(
            h.host.phone_rules(&h.activation).unwrap_err().code,
            "plugin-stale"
        );
    }

    /// The first file called `name` under `folder`, searching subfolders.
    #[cfg(unix)]
    fn find_named_file(folder: &std::path::Path, name: &str) -> std::path::PathBuf {
        let mut pending = vec![folder.to_path_buf()];
        while let Some(current) = pending.pop() {
            for entry in std::fs::read_dir(&current).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path);
                } else if path.file_name().is_some_and(|file| file == name) {
                    return path;
                }
            }
        }
        panic!("no {name} under {}", folder.display());
    }

    fn gates_of(h: &Harness) -> Arc<phone::PhoneWriteGates> {
        Arc::clone(&h.host.lock().phone_gates)
    }

    #[test]
    fn a_mutation_that_retires_then_fails_is_settled_and_reports_its_own_error() {
        let (h, vault) = phone_harness();
        vault.seed("gw-a", PLUGIN, night_set());
        let gates = gates_of(&h);
        let before = gates.arrivals_for(PLUGIN);
        let result = {
            let mut state = h.host.lock();
            state.registry_mutation::<()>(PLUGIN, |store, retire| {
                retire();
                store.set_enabled(PLUGIN, false)?;
                Err(peppy_plugin_package::PackageError::Invalid(
                    "sentinel".to_owned(),
                ))
            })
        };
        assert_eq!(result.unwrap_err().code, "plugin-invalid-package");
        assert!(
            vault.live_sets().is_empty(),
            "the disabled plugin's set is withdrawn"
        );
        assert!(
            gates.arrivals_for(PLUGIN) > before,
            "the gate was taken after retirement"
        );
        assert!(h.host.lock().phone_due);
    }

    #[test]
    fn a_mutation_that_retires_then_panics_is_settled_and_its_panic_resumes() {
        let (h, vault) = phone_harness();
        vault.seed("gw-a", PLUGIN, night_set());
        let gates = gates_of(&h);
        let before = gates.arrivals_for(PLUGIN);
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut state = h.host.lock();
            state.registry_mutation::<()>(PLUGIN, |store, retire| {
                retire();
                store.set_enabled(PLUGIN, false).unwrap();
                panic!("the store unwound");
            })
        }));
        let payload = unwound.expect_err("the original unwind resumes");
        assert_eq!(payload.downcast_ref::<&str>(), Some(&"the store unwound"));
        assert!(vault.live_sets().is_empty());
        assert!(
            gates.arrivals_for(PLUGIN) > before,
            "the gate was taken after retirement"
        );
        assert!(h.host.lock().phone_due);
    }

    #[test]
    fn a_mutation_that_fails_before_retiring_keeps_an_authorized_set() {
        let (h, vault) = phone_harness();
        vault.seed("gw-a", PLUGIN, night_set());
        let gates = gates_of(&h);
        let before = gates.arrivals_for(PLUGIN);
        let result = h.host.lock().registry_mutation::<()>(PLUGIN, |_, _| {
            Err(peppy_plugin_package::PackageError::Invalid(
                "early".to_owned(),
            ))
        });
        assert_eq!(result.unwrap_err().code, "plugin-invalid-package");
        assert_eq!(
            vault.live_sets(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())]
        );
        assert_eq!(
            gates.arrivals_for(PLUGIN),
            before,
            "nothing retired, nothing settles"
        );
        assert!(matches!(
            h.host.lock().slots.get(PLUGIN),
            Some(Slot::Running(_))
        ));
        assert!(h.host.lock().phone_due);
    }

    #[test]
    fn a_disable_is_held_at_the_gate_until_the_gate_is_released() {
        let (h, vault) = phone_harness();
        let gates = gates_of(&h);
        let gate = gates.gate_for_test(PLUGIN);
        let held = gate.lock().unwrap_or_else(PoisonError::into_inner);
        let (arrivals_tx, arrivals_rx) = mpsc::channel();
        gates.watch_arrivals(arrivals_tx);
        let (released_tx, released_rx) = mpsc::channel::<()>();
        let gate_was_unavailable = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let recorded = Arc::clone(&gate_was_unavailable);
        gates.watch_inside(move |inside: &Mutex<()>| {
            // Only after the test has released its own guard is the witness meaningful.
            let _ = released_rx.recv_timeout(HARNESS_TIMEOUT);
            recorded.store(
                inside.try_lock().is_err(),
                std::sync::atomic::Ordering::SeqCst,
            );
        });
        let (done_tx, done_rx) = mpsc::channel();
        let host = Arc::clone(&h.host);
        let activation = h.activation.clone();
        thread::spawn(move || {
            let _ = done_tx.send(host.set_enabled(&activation, PLUGIN, false).is_ok());
        });
        assert_eq!(
            arrivals_rx
                .recv_timeout(HARNESS_TIMEOUT)
                .expect("the disable reached its gate"),
            PLUGIN
        );
        assert_eq!(vault.calls(), 0, "the held gate keeps the withdrawal back");
        assert!(
            done_rx.try_recv().is_err(),
            "the disable waits while the gate is held"
        );
        drop(held);
        released_tx.send(()).unwrap();
        assert!(done_rx
            .recv_timeout(HARNESS_TIMEOUT)
            .expect("the disable finished after release"));
        assert_eq!(vault.calls(), 1);
        assert!(
            gate_was_unavailable.load(std::sync::atomic::Ordering::SeqCst),
            "inside the gated call the gate's own mutex is held"
        );
    }

    #[test]
    fn a_cancellation_that_lands_while_a_write_is_queued_at_the_gate_is_refused_under_it() {
        let (h, vault) = phone_harness();
        let gates = gates_of(&h);
        let instance = running_instance(&h);
        let broker = broker_of(&h);
        broker.set_phase(instance, CallPhase::Action);
        let gate = gates.gate_for_test(PLUGIN);
        let held = gate.lock().unwrap_or_else(PoisonError::into_inner);
        let (arrivals_tx, arrivals_rx) = mpsc::channel();
        gates.watch_arrivals(arrivals_tx);
        let (write_tx, write_rx) = mpsc::channel();
        let writing = Arc::clone(&broker);
        thread::spawn(move || {
            let _ =
                write_tx.send(writing.call(&plugin_ctx(instance), "phone.rules.set", set_args()));
        });
        assert_eq!(
            arrivals_rx
                .recv_timeout(HARNESS_TIMEOUT)
                .expect("the write queued at the gate"),
            PLUGIN
        );
        h.host.retire();
        drop(held);
        let result = write_rx
            .recv_timeout(HARNESS_TIMEOUT)
            .expect("the write finished");
        assert_eq!(result.unwrap_err().code, HostErrorCode::Stale);
        assert_eq!(
            vault.writes(),
            0,
            "the check under the gate refused the write"
        );
        assert!(vault.live_sets().is_empty());
    }

    #[test]
    fn a_due_withdrawal_is_retried_by_the_guarded_mutation_of_a_ticket_prepared_earlier() {
        let (h, vault) = phone_harness();
        vault.seed("gw-a", "com.example.gone", night_set());
        vault.set_failing(true);
        h.host.lock().phone_due = true;
        let approval = approved_package(&h, MAIN_JS, r#"["phone:rules"]"#);
        assert!(h.host.lock().phone_due, "the ticket's own pass failed too");
        vault.set_failing(false);
        h.host.commit_install(approval).unwrap();
        assert!(!vault
            .live_sets()
            .iter()
            .any(|(_, plugin)| plugin == "com.example.gone"));
    }

    #[test]
    fn an_undecodable_set_is_kept_with_all_three_phone_permissions() {
        let (h, vault) = phone_harness();
        install_with(
            &h,
            MAIN_JS,
            r#"["phone:rules","phone:sends","messages:read:all"]"#,
        );
        vault.seed_inert("gw-a", PLUGIN);
        h.host.retire();
        h.host.list(&h.activation).unwrap();
        assert_eq!(vault.calls(), 0);
        assert_eq!(
            vault.live_sets(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())]
        );
    }

    #[test]
    fn an_undecodable_set_is_withdrawn_when_the_grant_lacks_phone_sends_without_any_update() {
        let (h, vault) = phone_harness();
        vault.seed_inert("gw-a", PLUGIN);
        h.host.retire();
        h.host.list(&h.activation).unwrap();
        assert_eq!(
            vault.withdrawn(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())]
        );
        assert!(vault.live_sets().is_empty());
    }

    #[test]
    fn an_update_that_fails_before_committing_leaves_an_all_three_set_in_place() {
        let (h, vault) = phone_harness();
        install_with(
            &h,
            MAIN_JS,
            r#"["phone:rules","phone:sends","messages:read:all"]"#,
        );
        vault.seed_inert("gw-a", PLUGIN);
        let result = h.host.lock().registry_mutation::<()>(PLUGIN, |_, retire| {
            retire();
            Err(peppy_plugin_package::PackageError::Invalid(
                "no commit".to_owned(),
            ))
        });
        assert_eq!(result.unwrap_err().code, "plugin-invalid-package");
        assert_eq!(vault.calls(), 0);
        assert_eq!(
            vault.live_sets(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())]
        );
    }

    #[test]
    fn an_update_that_commits_without_phone_sends_is_withdrawn_by_the_next_due_sweep() {
        let (h, vault) = phone_harness();
        install_with(
            &h,
            MAIN_JS,
            r#"["phone:rules","phone:sends","messages:read:all"]"#,
        );
        vault.seed_inert("gw-a", PLUGIN);
        vault.set_failing(true);
        install_with(&h, MAIN_JS, r#"["phone:rules","messages:read:all"]"#);
        assert!(
            h.host.lock().phone_due,
            "the failed withdrawal leaves a sweep due"
        );
        assert_eq!(
            vault.live_sets(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())]
        );
        vault.set_failing(false);
        h.host.phone_rules(&h.activation).unwrap();
        assert!(vault.live_sets().is_empty());
    }

    #[test]
    fn an_unknown_approval_keeps_an_undecodable_set_and_leaves_reconciliation_due() {
        let (h, vault) = phone_harness();
        install_with(
            &h,
            MAIN_JS,
            r#"["phone:rules","phone:sends","messages:read:all"]"#,
        );
        vault.seed_inert("gw-a", PLUGIN);
        let (grants, flaky) = unreadable_grants(&h, false);
        h.host.retire();
        h.host.list(&grants).unwrap();
        flaky
            .failing
            .store(true, std::sync::atomic::Ordering::SeqCst);
        h.host.lock().phone_due = true;
        h.host.list(&grants).unwrap();
        flaky
            .failing
            .store(false, std::sync::atomic::Ordering::SeqCst);
        assert!(
            h.host.lock().phone_due,
            "an unknown approval is not a revocation"
        );
        assert_eq!(vault.calls(), 0);
        assert_eq!(
            vault.live_sets(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())]
        );
    }

    #[test]
    fn a_known_debt_of_a_plugin_that_is_not_approved_is_withdrawn_without_gateway_or_body_reads() {
        let (h, vault) = phone_harness();
        h.host.set_enabled(&h.activation, PLUGIN, false).unwrap();
        h.host.list(&h.activation).unwrap();
        vault.seed("gw-a", PLUGIN, night_set());
        vault.reset_reads();
        h.host.lock().clear_before_regrant(PLUGIN).unwrap();
        assert_eq!(vault.reads(), (0, 0), "no gateway and no stored-set read");
        assert!(vault.live_sets().is_empty());
        assert_eq!(
            vault.withdrawn(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())]
        );
    }

    #[test]
    fn a_supporting_read_that_fails_after_the_scan_refuses_and_arms_reconciliation() {
        let (h, vault) = phone_harness();
        h.host.list(&h.activation).unwrap();
        assert!(!h.host.lock().phone_due);
        vault.seed("gw-a", PLUGIN, night_set());
        vault.set_failing_stored(true);
        let error = h.host.lock().clear_before_regrant(PLUGIN).unwrap_err();
        assert_eq!(error.code, "plugin-phone-rules-pending");
        assert!(
            h.host.lock().phone_due,
            "a refused regrant arms reconciliation"
        );
        assert_eq!(
            vault.live_sets(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())]
        );
        vault.set_failing_stored(false);
    }

    #[test]
    fn a_failed_withdrawal_in_the_precheck_refuses_and_a_later_settings_read_retries_it() {
        let (h, vault) = phone_harness();
        h.host.set_enabled(&h.activation, PLUGIN, false).unwrap();
        h.host.list(&h.activation).unwrap();
        vault.seed("gw-a", PLUGIN, night_set());
        vault.set_failing(true);
        let error = h.host.set_enabled(&h.activation, PLUGIN, true).unwrap_err();
        assert_eq!(error.code, "plugin-phone-rules-pending");
        assert!(
            h.host.lock().phone_due,
            "a failed precheck withdrawal arms reconciliation"
        );
        vault.set_failing(false);
        h.host.phone_rules(&h.activation).unwrap();
        assert!(vault.live_sets().is_empty());
    }

    #[test]
    fn the_failure_log_latch_is_cleared_only_by_a_complete_sweep() {
        let (h, _vault) = phone_harness();
        let mut state = h.host.lock();
        assert!(state.record_phone_failure(), "the first failure is logged");
        state.clear_before_regrant(PLUGIN).unwrap();
        assert!(
            !state.record_phone_failure(),
            "a successful precheck does not clear the latch"
        );
        state.phone_sweep_completed();
        assert!(state.record_phone_failure(), "a complete sweep clears it");
    }

    #[test]
    fn an_early_scan_failure_of_a_reconciliation_sets_the_latch() {
        let (h, vault) = phone_harness();
        h.host.lock().phone_due = true;
        vault.set_failing_written(true);
        h.host.list(&h.activation).unwrap();
        assert!(
            !h.host.lock().record_phone_failure(),
            "the failed scan was already logged"
        );
    }

    #[test]
    fn a_settlement_panic_does_not_replace_the_outcome_of_the_mutation() {
        let (h, vault) = phone_harness();
        vault.seed("gw-a", PLUGIN, night_set());
        vault.set_panic_on_withdraw(true);
        h.host
            .set_enabled(&h.activation, PLUGIN, false)
            .expect("the disable's own outcome stands");
        vault.set_panic_on_withdraw(false);
        assert!(h.host.lock().phone_due);
        assert!(
            !h.host.lock().record_phone_failure(),
            "the caught settlement panic is already in the failure latch"
        );
        assert!(!h
            .host
            .lock()
            .enabled_ids()
            .unwrap()
            .contains(&PLUGIN.to_owned()));
    }

    #[test]
    fn a_store_panic_is_resumed_even_when_its_settlement_also_panics() {
        let (h, vault) = phone_harness();
        vault.seed("gw-a", PLUGIN, night_set());
        vault.set_panic_on_withdraw(true);
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut state = h.host.lock();
            state.registry_mutation::<()>(PLUGIN, |store, retire| {
                retire();
                store.set_enabled(PLUGIN, false).unwrap();
                panic!("the store unwound");
            })
        }));
        vault.set_panic_on_withdraw(false);
        let payload = unwound.expect_err("the store's unwind is resumed");
        assert_eq!(payload.downcast_ref::<&str>(), Some(&"the store unwound"));
        assert!(h.host.lock().phone_due);
    }

    #[test]
    fn a_clear_held_in_its_gated_withdrawal_cannot_remove_a_replacement_instances_set() {
        let (h, vault) = phone_harness();
        vault.seed("gw-a", PLUGIN, night_set());
        h.host.list(&h.activation).unwrap();
        assert!(
            !h.host.lock().phone_due,
            "due is clean, so the reload below does not wait"
        );
        let gates = gates_of(&h);
        let old = running_instance(&h);
        let broker = broker_of(&h);
        broker.set_phase(old, CallPhase::Action);
        let (pause, handle) = pause_pair();
        *vault.pause_next_withdraw.lock().unwrap() = Some(pause);
        let (clear_tx, clear_rx) = mpsc::channel();
        let clearing = Arc::clone(&broker);
        thread::spawn(move || {
            let _ = clear_tx.send(clearing.call(
                &plugin_ctx(old),
                "phone.rules.clear",
                json!({ "gatewayId": "gw-a" }),
            ));
        });
        handle
            .admitted
            .recv_timeout(HARNESS_TIMEOUT)
            .expect("the clear is inside its gated withdrawal");
        // The reload retires the old instance, then settles under the gate, so it waits behind the clear.
        let (reload_arrivals_tx, reload_arrivals_rx) = mpsc::channel();
        gates.watch_arrivals(reload_arrivals_tx);
        let (reload_tx, reload_rx) = mpsc::channel();
        let reloading = Arc::clone(&h.host);
        let activation = h.activation.clone();
        thread::spawn(move || {
            let _ = reload_tx.send(reloading.reload(&activation, PLUGIN).is_ok());
        });
        assert_eq!(
            reload_arrivals_rx
                .recv_timeout(HARNESS_TIMEOUT)
                .expect("the reload reached the gate"),
            PLUGIN
        );
        assert!(
            reload_rx.try_recv().is_err(),
            "the reload waits while the clear holds the gate"
        );
        handle.release.send(()).unwrap();
        let _ = clear_rx
            .recv_timeout(HARNESS_TIMEOUT)
            .expect("the clear finished");
        assert!(reload_rx
            .recv_timeout(HARNESS_TIMEOUT)
            .expect("the reload finished"));
        let replacement = running_instance(&h);
        assert_ne!(old, replacement, "a new instance replaced the retired one");
        broker.set_phase(replacement, CallPhase::Action);
        let (write_tx, write_rx) = mpsc::channel();
        let writing = Arc::clone(&broker);
        thread::spawn(move || {
            let _ = write_tx.send(writing.call(
                &plugin_ctx(replacement),
                "phone.rules.set",
                set_args(),
            ));
        });
        write_rx
            .recv_timeout(HARNESS_TIMEOUT)
            .expect("the replacement's write finished")
            .unwrap();
        assert_eq!(
            vault.live_sets(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())],
            "the replacement's set survives the retired instance's clear"
        );
        assert_eq!(vault.writes(), 1);
    }

    #[test]
    fn an_undecodable_set_is_withdrawn_when_phone_rules_is_lost() {
        let (h, vault) = phone_harness();
        vault.seed_inert("gw-a", PLUGIN);
        install_with(&h, MAIN_JS, "[]");
        assert_eq!(vault.calls(), 1);
        assert!(vault.live_sets().is_empty());
    }

    #[test]
    fn a_regrant_with_nothing_owed_proceeds() {
        let (h, _vault) = phone_harness();
        h.host.set_enabled(&h.activation, PLUGIN, false).unwrap();
        h.host.set_enabled(&h.activation, PLUGIN, true).unwrap();
    }

    #[test]
    fn a_regrant_is_refused_when_the_scan_fails_while_cleanup_is_due() {
        let (h, vault) = phone_harness();
        h.host.set_enabled(&h.activation, PLUGIN, false).unwrap();
        vault.set_failing_written(true);
        let error = h.host.set_enabled(&h.activation, PLUGIN, true).unwrap_err();
        assert_eq!(error.code, "plugin-phone-rules-pending");
        assert!(!h
            .host
            .lock()
            .enabled_ids()
            .unwrap()
            .contains(&PLUGIN.to_owned()));
    }

    #[test]
    fn a_regrant_is_not_refused_when_the_scan_fails_and_nothing_is_due() {
        let (h, vault) = phone_harness();
        h.host.set_enabled(&h.activation, PLUGIN, false).unwrap();
        h.host.list(&h.activation).unwrap();
        assert!(!h.host.lock().phone_due);
        vault.set_failing_written(true);
        h.host.set_enabled(&h.activation, PLUGIN, true).unwrap();
    }

    /// A grant store that can be made unreadable after the host was built from it.
    fn unreadable_grants(h: &Harness, failing: bool) -> (Activation, Arc<FlakySecrets>) {
        let flaky = Arc::new(FlakySecrets {
            inner: Arc::clone(&h.activation.secrets),
            failing: std::sync::atomic::AtomicBool::new(failing),
            failing_gets: std::sync::atomic::AtomicUsize::new(0),
        });
        let activation = Activation {
            secrets: flaky.clone(),
            ..h.activation.clone()
        };
        (activation, flaky)
    }

    #[test]
    fn an_unknown_approval_with_a_live_set_proceeds_and_keeps_the_set_when_the_commit_covers_it() {
        let (h, vault) = phone_harness();
        let (grants, flaky) = unreadable_grants(&h, false);
        h.host.retire();
        h.host.list(&grants).unwrap();
        vault.seed_inert("gw-a", PLUGIN);
        let approval = approved_package(
            &h,
            MAIN_JS,
            r#"["phone:rules","phone:sends","messages:read:all"]"#,
        );
        // The pre-check's approval read is the first grant read after the package was prepared.
        flaky.fail_next_gets(1);
        h.host
            .commit_install(approval)
            .expect("an unknown approval is not a known debt, so the regrant proceeds");
        assert_eq!(vault.calls(), 0);
        assert!(vault.withdrawn().is_empty());
        assert_eq!(
            vault.live_sets(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())]
        );
    }

    #[test]
    fn an_unknown_approval_with_a_live_set_withdraws_it_when_the_commit_lacks_a_needed_permission()
    {
        let (h, vault) = phone_harness();
        let (grants, flaky) = unreadable_grants(&h, false);
        h.host.retire();
        h.host.list(&grants).unwrap();
        vault.seed_inert("gw-a", PLUGIN);
        let approval = approved_package(&h, MAIN_JS, r#"["phone:rules","storage"]"#);
        flaky.fail_next_gets(1);
        h.host
            .commit_install(approval)
            .expect("the regrant proceeds");
        assert_eq!(
            vault.withdrawn(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())],
            "the post-commit settlement sees the committed grant lacks phone:sends and messages:read:all"
        );
        assert!(vault.live_sets().is_empty());
    }

    #[test]
    fn a_grant_without_phone_rules_withdraws_its_live_rows_without_gateway_or_stored_reads() {
        let (h, vault) = phone_harness();
        install_with(&h, MAIN_JS, "[]");
        vault.seed("gw-a", PLUGIN, night_set());
        vault.reset_reads();
        h.host.lock().clear_before_regrant(PLUGIN).unwrap();
        assert_eq!(vault.reads(), (0, 0), "no gateway and no stored-set read");
        assert!(vault.live_sets().is_empty());
        assert_eq!(
            vault.withdrawn(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())]
        );
    }

    /// The store's index file for the harness session, as the store lays it out on disk.
    fn index_file(h: &Harness) -> std::path::PathBuf {
        h.activation
            .plugins_root
            .join(binding_key(&h.session))
            .join(".registry")
            .join("index.json")
    }

    #[test]
    fn a_stale_disabled_record_withdraws_nothing_and_stays_due() {
        let (h, vault) = phone_harness();
        install_with(&h, MAIN_JS, r#"["phone:rules"]"#);
        h.host
            .set_enabled(&h.activation, PLUGIN, false)
            .expect("the plugin is disabled");
        let stale_disabled = std::fs::read(index_file(&h)).unwrap();
        let update = approved_package_version(&h, "1.1.0", MAIN_JS, r#"["phone:rules"]"#);
        h.host.commit_install(update).unwrap();
        // The newer enabled record is anchored; the old signed disable is written back over it.
        vault.seed("gw-a", PLUGIN, night_set());
        std::fs::write(index_file(&h), &stale_disabled).unwrap();
        let calls_before = vault.calls();
        let withdrawn_before = vault.withdrawn().len();
        h.host.list(&h.activation).unwrap();
        assert_eq!(
            vault.calls(),
            calls_before,
            "a stale disable is not proof, so nothing is withdrawn"
        );
        assert_eq!(vault.withdrawn().len(), withdrawn_before);
        assert_eq!(
            vault.live_sets(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())]
        );
        assert!(h.host.lock().phone_due, "the unknown state stays due");
    }

    #[test]
    fn an_interrupted_update_with_a_stale_pointer_withdraws_nothing_and_recovers_in_place() {
        let (h, vault) = phone_harness();
        vault.seed("gw-a", PLUGIN, night_set());
        // The store's pointer file for the plugin; the desktop does not depend on its name otherwise.
        let pointer = h
            .activation
            .plugins_root
            .join(binding_key(&h.session))
            .join(PLUGIN)
            .join("current.json");
        let stale = std::fs::read(&pointer).unwrap();
        let approval = approved_package_version(&h, "1.1.0", MAIN_JS, r#"["phone:rules"]"#);
        h.host.commit_install(approval).unwrap();
        let committed = std::fs::read(&pointer).unwrap();
        // The update committed its anchor and index, then the pointer switch was lost.
        std::fs::write(&pointer, &stale).unwrap();
        // The store repairs a stale pointer when it is opened, so the unknown state is observed in the
        // open session, before any rebuild.
        h.host.list(&h.activation).unwrap();
        assert_eq!(vault.calls(), 0, "an unknown approval withdraws nothing");
        assert!(vault.withdrawn().is_empty());
        assert_eq!(
            vault.live_sets(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())]
        );
        assert!(h.host.lock().phone_due, "the unknown state stays due");
        // The recovery completes the pointer switch.
        std::fs::write(&pointer, &committed).unwrap();
        h.host.list(&h.activation).unwrap();
        assert!(!h.host.lock().phone_due);
        assert_eq!(
            vault.live_sets(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())]
        );
        assert!(vault.withdrawn().is_empty());
    }

    #[test]
    fn a_regrant_is_not_refused_as_unknown_when_no_set_is_live() {
        let (h, _vault) = phone_harness();
        let (grants, flaky) = unreadable_grants(&h, false);
        h.host.retire();
        h.host.list(&grants).unwrap();
        let approval = approved_package(&h, MAIN_JS, r#"["phone:rules","storage"]"#);
        flaky
            .failing
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let result = h.host.commit_install(approval);
        flaky
            .failing
            .store(false, std::sync::atomic::Ordering::SeqCst);
        assert!(result
            .as_ref()
            .err()
            .is_none_or(|error| error.code != "plugin-phone-rules-pending"));
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_plugin_keeps_its_set_while_a_removed_plugins_set_is_withdrawn_in_the_same_pass(
    ) {
        use std::os::unix::fs::PermissionsExt;
        let (h, vault) = phone_harness();
        vault.seed("gw-a", PLUGIN, night_set());
        vault.seed("gw-a", "com.example.gone", night_set());
        let tree = h
            .host
            .lock()
            .store_ref()
            .unwrap()
            .list()
            .unwrap()
            .into_iter()
            .find(|entry| entry.manifest.id == PLUGIN)
            .unwrap()
            .tree_hash;
        let version = h
            .activation
            .plugins_root
            .join(binding_key(&h.session))
            .join(PLUGIN)
            .join("versions")
            .join(tree);
        let main = find_named_file(&version, "main.js");
        std::fs::set_permissions(&main, std::fs::Permissions::from_mode(0o000)).unwrap();
        h.host.retire();
        h.host.list(&h.activation).unwrap();
        std::fs::set_permissions(&main, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            vault.calls(),
            1,
            "only the removed plugin's set is withdrawn"
        );
        assert_eq!(
            vault.live_sets(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())]
        );
        assert!(
            h.host.lock().phone_due,
            "the unreadable plugin keeps reconciliation due"
        );
        h.host.list(&h.activation).unwrap();
        assert!(!h.host.lock().phone_due);
        assert_eq!(
            vault.live_sets(),
            vec![("gw-a".to_owned(), PLUGIN.to_owned())]
        );
    }

    #[test]
    fn a_reconciliation_that_unwinds_midway_leaves_reconciliation_due() {
        let (h, vault) = phone_harness();
        vault.seed("gw-a", "com.example.gone", night_set());
        h.host.retire();
        vault.set_panic_on_withdraw(true);
        let unwound =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| h.host.list(&h.activation)));
        vault.set_panic_on_withdraw(false);
        assert!(unwound.is_err());
        assert!(
            h.host.lock().phone_due,
            "a pass that did not complete stays due"
        );
    }

    #[test]
    fn an_empty_settings_read_does_not_touch_the_vault() {
        let h = harness();
        let probe = Arc::new(Probe::for_harness(&h));
        probe
            .fail_reads
            .store(true, std::sync::atomic::Ordering::SeqCst);
        h.host.set_test_phone(probe.clone());
        assert!(h.host.phone_rules(&h.activation).unwrap().is_empty());
        assert!(probe.free_reads.lock().unwrap().is_empty());
    }

    #[test]
    fn a_phone_cleanup_failure_is_logged_once_per_transition_into_failure() {
        let h = harness();
        let mut state = h.host.lock();
        assert!(state.record_phone_failure());
        assert!(!state.record_phone_failure());
        state.phone_sweep_completed();
        assert!(state.record_phone_failure());
    }

    fn view(conversation: Option<&str>) -> RenderContext {
        RenderContext {
            surface: SurfaceRef {
                kind: SurfaceKind::View,
                id: "inbox".to_owned(),
            },
            conversation_id: conversation.map(str::to_owned),
            message_id: None,
            message: None,
            locale: "en".to_owned(),
            theme: Theme::Light,
        }
    }

    /// A message-action context. The message is never on the context; it travels as a
    /// `PluginSafeMessage` in `safe_message`.
    fn message_action() -> RenderContext {
        RenderContext {
            surface: SurfaceRef {
                kind: SurfaceKind::MessageAction,
                id: "translate".to_owned(),
            },
            conversation_id: Some("conv-1".to_owned()),
            message_id: Some("m1".to_owned()),
            message: None,
            locale: "en".to_owned(),
            theme: Theme::Light,
        }
    }

    fn safe_message() -> Option<PluginSafeMessage> {
        let view = super::super::dto::redaction_tests::view_with_code();
        Some(PluginSafeMessage::from_view("conv-1", &view))
    }

    fn click(id: &str) -> Option<UiEvent> {
        Some(UiEvent::Click {
            id: id.to_owned(),
            item_id: None,
        })
    }

    fn stale_render() -> PluginRenderResult {
        PluginRenderResult::Error {
            code: PluginErrorCode::Unavailable,
            message: FAILED_MESSAGE.to_owned(),
        }
    }

    /// Makes the host wait at `point` until the test releases it. The worker is paused there with
    /// the guest's answer in hand, so the test can tear the host down at that exact moment.
    fn pause_at(host: &Host, point: Point) -> (Arc<Barrier>, Arc<Barrier>) {
        let paused = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let (hit_paused, hit_release) = (Arc::clone(&paused), Arc::clone(&release));
        host.set_hook(Some(Arc::new(move |hit: Point| {
            if hit == point {
                hit_paused.wait();
                hit_release.wait();
            }
        })));
        (paused, release)
    }

    #[test]
    fn teardown_fences_every_registered_instance_and_drops_the_broker() {
        let dir = tempfile::tempdir().unwrap();
        let profile = peppy_crypto::KeyProfile::new(uuid::Uuid::from_u128(9), 1).unwrap();
        let key = storage::derive_storage_key(&[5; 32], &profile, "vault-a", PLUGIN).unwrap();
        let storage = Arc::new(PluginStorage::new(
            &dir.path().join("plugin"),
            key,
            "vault-a",
            PLUGIN,
        ));
        let broker = Arc::new(Broker::new(Arc::new(FixtureDataSource::default())));
        let instance = broker
            .register(InstanceSpec {
                identity: identity(),
                permissions: Vec::new(),
                origins: Vec::new(),
                storage,
            })
            .unwrap();
        let ctx = CallContext {
            plugin_id: PLUGIN.to_owned(),
            instance,
            generation: GENERATION,
            surface: None,
            conversation_id: None,
            message_id: None,
        };
        assert!(broker.verify(&ctx, &identity()).is_ok());
        let mut state = HostState {
            broker: Some(Arc::clone(&broker)),
            ..HostState::default()
        };
        state.teardown();
        assert!(state.broker.is_none());
        assert_eq!(
            broker.verify(&ctx, &identity()).unwrap_err().code,
            HostErrorCode::Stale
        );
    }

    #[test]
    fn teardown_during_render_publishes_no_tree() {
        let h = harness();
        install(&h);
        let (paused, release) = pause_at(&h.host, Point::Guest);
        let result = thread::scope(|scope| {
            let worker = scope.spawn(|| h.host.render(&h.activation, PLUGIN, view(Some("conv-1"))));
            paused.wait();
            h.host.retire();
            release.wait();
            worker.join().unwrap()
        });
        assert_eq!(result.unwrap(), stale_render());
    }

    #[test]
    fn teardown_during_action_publishes_no_result() {
        let h = harness();
        install(&h);
        let (paused, release) = pause_at(&h.host, Point::Guest);
        let result = thread::scope(|scope| {
            let worker = scope.spawn(|| {
                h.host.action(
                    &h.activation,
                    PLUGIN,
                    view(Some("conv-1")),
                    None,
                    click("ok"),
                )
            });
            paused.wait();
            h.host.retire();
            release.wait();
            worker.join().unwrap()
        });
        assert_eq!(
            result.unwrap(),
            PluginActionResult::Error {
                code: PluginErrorCode::Unavailable,
                message: FAILED_MESSAGE.to_owned(),
            }
        );
    }

    #[test]
    fn picker_returning_after_retirement_publishes_no_preview() {
        let h = harness();
        install(&h);
        let package = h.fixture.dir.path().join("package.zip");
        // The dialog opens under the current generation; the session ends while it is up.
        let ticket = h.host.picker_ticket(&h.activation).unwrap();
        h.host.retire();
        let error = h
            .host
            .preview(&h.activation, ticket, &package, true)
            .unwrap_err();
        assert_eq!(error.code, "plugin-stale");
    }

    #[test]
    fn install_spanning_a_teardown_publishes_nothing() {
        let h = harness();
        install(&h);
        let package = h.fixture.dir.path().join("package.zip");
        let ticket = h.host.picker_ticket(&h.activation).unwrap();
        let preview = h
            .host
            .preview(&h.activation, ticket, &package, true)
            .unwrap();
        let (paused, release) = pause_at(&h.host, Point::Admitted);
        let result = thread::scope(|scope| {
            let worker = scope.spawn(|| h.host.install(&h.activation, &preview.preview_id));
            paused.wait();
            h.host.retire();
            release.wait();
            worker.join().unwrap()
        });
        assert_eq!(result.unwrap_err().code, "plugin-stale");
    }

    #[test]
    fn install_tickets_are_frozen_one_use_and_generation_bound() {
        let h = harness();
        install(&h);
        let package = h.fixture.dir.path().join("package.zip");
        h.host.remove(&h.activation, PLUGIN).unwrap();
        let picker = h.host.picker_ticket(&h.activation).unwrap();
        let preview = h
            .host
            .preview(&h.activation, picker, &package, true)
            .unwrap();
        let declined = h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .unwrap();
        assert!(declined.preview.requires_approval);
        assert_eq!(
            declined.resolve_confirmation(false).err().unwrap().code,
            "plugin-approval-declined"
        );
        assert!(h.host.list(&h.activation).unwrap().is_empty());
        assert_eq!(
            h.host
                .prepare_install(&h.activation, &preview.preview_id)
                .err()
                .unwrap()
                .code,
            "plugin-preview-expired"
        );

        let preview = h
            .host
            .preview(&h.activation, picker, &package, true)
            .unwrap();
        let first = h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .unwrap();
        assert_eq!(
            h.host
                .prepare_install(&h.activation, &preview.preview_id)
                .err()
                .unwrap()
                .code,
            "plugin-preview-expired"
        );
        h.host
            .commit_install(first.resolve_confirmation(true).unwrap())
            .unwrap();

        let picker = h.host.picker_ticket(&h.activation).unwrap();
        let same = h
            .host
            .preview(&h.activation, picker, &package, true)
            .unwrap();
        let no_growth = h
            .host
            .prepare_install(&h.activation, &same.preview_id)
            .unwrap();
        assert!(!no_growth.preview.requires_approval);
        h.host
            .commit_install(no_growth.resolve_confirmation(true).unwrap())
            .unwrap();

        let picker = h.host.picker_ticket(&h.activation).unwrap();
        let stale = h
            .host
            .preview(&h.activation, picker, &package, true)
            .unwrap();
        let ticket = h
            .host
            .prepare_install(&h.activation, &stale.preview_id)
            .unwrap();
        h.host.retire();
        assert_eq!(
            h.host
                .commit_install(ticket.resolve_confirmation(true).unwrap())
                .unwrap_err()
                .code,
            "plugin-stale"
        );
    }

    #[test]
    fn approval_text_removes_control_and_direction_overrides() {
        assert_eq!(safe_dialog_text("name\n\u{202e}suffix"), "name  suffix");
    }

    #[test]
    fn approval_text_describes_phone_permissions() {
        let h = harness();
        // Folder packages preview only as developer folders.
        let preview = developer_preview(&h, r#"["phone:rules","phone:sends"]"#);
        let text = approval_message(&preview, None);
        assert!(text.contains("Organize texts your phone receives"));
        assert!(text.contains("Hold or refuse texts your phone sends"));
    }

    #[test]
    fn install_does_not_mutate_when_session_authority_is_busy() {
        let h = harness();
        install(&h);
        let package = h.fixture.dir.path().join("package.zip");
        let picker = h.host.picker_ticket(&h.activation).unwrap();
        let preview = h
            .host
            .preview(&h.activation, picker, &package, true)
            .unwrap();
        let ticket = h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .unwrap();
        let guard = h.session.try_lock_read_authority().unwrap();
        assert_eq!(
            h.host
                .commit_install(ticket.resolve_confirmation(true).unwrap())
                .unwrap_err()
                .code,
            "plugin-stale"
        );
        drop(guard);
        assert_eq!(h.host.loaded_count(), 1);
    }

    #[test]
    fn install_ticket_is_refused_after_session_cancellation() {
        let h = harness();
        install(&h);
        let package = h.fixture.dir.path().join("package.zip");
        let picker = h.host.picker_ticket(&h.activation).unwrap();
        let preview = h
            .host
            .preview(&h.activation, picker, &package, true)
            .unwrap();
        let ticket = h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .unwrap();
        h.session.cancel_session();
        assert_eq!(
            h.host
                .commit_install(ticket.resolve_confirmation(true).unwrap())
                .unwrap_err()
                .code,
            "plugin-stale"
        );
    }

    #[test]
    fn sync_lock_unloads_every_plugin_at_the_transition() {
        let h = harness();
        install(&h);
        assert!(matches!(
            h.host.render(&h.activation, PLUGIN, view(Some("conv-1"))),
            Ok(PluginRenderResult::Ok { .. })
        ));
        assert_eq!(h.host.loaded_count(), 1);
        h.session.cancel_session();
        assert_eq!(h.host.loaded_count(), 0);
        assert!(h
            .host
            .render(&h.activation, PLUGIN, view(Some("conv-1")))
            .is_err());
        assert_eq!(
            h.host.loaded_count(),
            0,
            "a cancelled session is never rebuilt"
        );
    }

    #[test]
    fn revocation_unloads_every_plugin_at_the_transition() {
        let h = harness();
        install(&h);
        h.host
            .render(&h.activation, PLUGIN, view(Some("conv-1")))
            .unwrap();
        assert_eq!(h.host.loaded_count(), 1);
        h.session.mark_revoked();
        assert_eq!(h.host.loaded_count(), 0);
        assert!(h
            .host
            .render(&h.activation, PLUGIN, view(Some("conv-1")))
            .is_err());
    }

    #[test]
    fn open_to_an_undisclosed_conversation_is_invalid_output() {
        let h = harness();
        install(&h);
        let refused = h
            .host
            .action(
                &h.activation,
                PLUGIN,
                view(Some("conv-1")),
                None,
                click("undisclosed"),
            )
            .unwrap();
        assert_eq!(
            refused,
            PluginActionResult::Error {
                code: PluginErrorCode::InvalidOutput,
                message: FAILED_MESSAGE.to_owned(),
            }
        );
        let allowed = h
            .host
            .action(
                &h.activation,
                PLUGIN,
                view(Some("conv-1")),
                None,
                click("disclosed"),
            )
            .unwrap();
        assert_eq!(
            allowed,
            PluginActionResult::Ok {
                result: ActionResult::Open {
                    conversation_id: "conv-1".to_owned(),
                },
            }
        );
    }

    #[test]
    fn panel_event_reaches_action_and_eventless_request_reaches_run() {
        let h = harness();
        install(&h);
        let panel = h
            .host
            .action(
                &h.activation,
                PLUGIN,
                message_action(),
                safe_message(),
                click("panel"),
            )
            .unwrap();
        assert_eq!(
            panel,
            PluginActionResult::Ok {
                result: ActionResult::Notice {
                    tone: peppy_plugin_api::NoticeTone::Info,
                    text: "panel".to_owned(),
                },
            }
        );
        let run = h
            .host
            .action(
                &h.activation,
                PLUGIN,
                message_action(),
                safe_message(),
                None,
            )
            .unwrap();
        assert_eq!(
            run,
            PluginActionResult::Ok {
                result: ActionResult::Notice {
                    tone: peppy_plugin_api::NoticeTone::Info,
                    text: "run".to_owned(),
                },
            }
        );
        assert_eq!(
            h.host
                .action(&h.activation, PLUGIN, message_action(), None, None)
                .unwrap(),
            PluginActionResult::Error {
                code: PluginErrorCode::InvalidRequest,
                message: FAILED_MESSAGE.to_owned(),
            }
        );
    }

    #[test]
    fn open_is_accepted_only_for_a_conversation_on_a_page_the_guest_read() {
        const GUEST_JS: &str = r#"
peppy.register({
  views: { inbox: {
    render(ctx) { return { version: 1, root: { type: "text", text: "Inbox" } }; },
    action(ctx, event) {
      if (event.id === "on-page") {
        const page = peppy.host.call("messages.page", { conversationId: "conv-page", limit: 10 });
        return { kind: "open", conversationId: page.items[0].conversationId };
      }
      return { kind: "open", conversationId: "conv-off-page" };
    },
  } },
  messageActions: { translate: {
    run(ctx) { return { kind: "none" }; },
    action(ctx, event) { return { kind: "none" }; },
  } },
});
"#;
        let h = harness();
        h.host.set_test_data(Arc::new(FixtureDataSource {
            page_messages: true,
            ..Default::default()
        }));
        install_with(&h, GUEST_JS, r#"["messages:read:all"]"#);
        let on_page = h
            .host
            .action(
                &h.activation,
                PLUGIN,
                view(Some("conv-1")),
                None,
                click("on-page"),
            )
            .unwrap();
        assert_eq!(
            on_page,
            PluginActionResult::Ok {
                result: ActionResult::Open {
                    conversation_id: "conv-page".to_owned(),
                },
            }
        );
        let off_page = h
            .host
            .action(
                &h.activation,
                PLUGIN,
                view(Some("conv-1")),
                None,
                click("off-page"),
            )
            .unwrap();
        assert_eq!(
            off_page,
            PluginActionResult::Error {
                code: PluginErrorCode::InvalidOutput,
                message: FAILED_MESSAGE.to_owned(),
            }
        );
    }

    #[test]
    fn a_profile_mismatch_never_rebuilds_the_host() {
        let h = harness();
        install(&h);
        h.session.set_mismatch(true);
        assert_eq!(h.host.loaded_count(), 0);
        assert!(h
            .host
            .render(&h.activation, PLUGIN, view(Some("conv-1")))
            .is_err());
        assert!(h.host.list(&h.activation).is_err());
        assert_eq!(
            h.host.loaded_count(),
            0,
            "a mismatched session rebuilt the host"
        );
    }

    #[test]
    fn the_first_stop_reaches_the_caller_with_its_reason() {
        const LOOP_JS: &str = r#"
peppy.register({
  views: { inbox: {
    render(ctx) { for (;;) {} },
    action(ctx, event) { return { kind: "none" }; },
  } },
  messageActions: { translate: {
    run(ctx) { return { kind: "none" }; },
    action(ctx, event) { return { kind: "none" }; },
  } },
});
"#;
        let h = harness();
        install_source(&h, LOOP_JS);
        let result = h
            .host
            .render(&h.activation, PLUGIN, view(Some("conv-1")))
            .unwrap();
        assert_eq!(
            result,
            PluginRenderResult::Stopped {
                reason: StopReason::Timeout
            }
        );
    }

    #[test]
    fn disclosure_across_a_rebuild_never_writes_into_the_new_broker() {
        let h = harness();
        install(&h);
        let (paused, release) = pause_at(&h.host, Point::Admitted);
        let result = thread::scope(|scope| {
            let worker = scope.spawn(|| {
                h.host
                    .render(&h.activation, PLUGIN, view(Some("conv-raced")))
            });
            // The render is admitted under the first broker and paused before any disclosure.
            paused.wait();
            h.host.retire();
            // Rebuild: the new broker's first instance reuses the old instance id.
            h.host.list(&h.activation).unwrap();
            assert_eq!(h.host.loaded_count(), 1);
            release.wait();
            worker.join().unwrap()
        });
        assert_eq!(result.unwrap(), stale_render());
        assert!(
            !h.host.current_broker_discloses(1, "conv-raced"),
            "a stale admission disclosed into the rebuilt broker"
        );
    }

    #[test]
    fn disclosure_set_is_bounded_and_evicts_the_least_recently_disclosed() {
        let mut disclosed = Disclosed::default();
        for index in 0..=MAX_DISCLOSED_CONVERSATIONS {
            disclosed.insert(&format!("conv-{index}"));
        }
        assert_eq!(disclosed.len(), MAX_DISCLOSED_CONVERSATIONS);
        assert!(!disclosed.contains("conv-0"));
        assert!(disclosed.contains(&format!("conv-{MAX_DISCLOSED_CONVERSATIONS}")));
    }

    #[test]
    fn transition_hooks_are_wired_in_session() {
        // Windows checkouts may convert line endings, so the body search below works on LF text.
        let session = include_str!("../session.rs").replace("\r\n", "\n");
        let lib = include_str!("../lib.rs");
        for (name, body) in [
            ("cancel_session", "fn cancel_session(&self)"),
            ("mark_revoked", "fn mark_revoked(&self)"),
            ("set_mismatch", "fn set_mismatch(&self, mismatch: bool)"),
        ] {
            let start = session
                .find(body)
                .unwrap_or_else(|| panic!("{name} missing"));
            let end = start + session[start..].find("\n    }\n").unwrap();
            assert!(
                session[start..end].contains("plugin_fence.trip()"),
                "{name} does not fence plugins at the transition"
            );
        }
        assert!(lib.contains("plugins: Arc::new_cyclic"));
    }

    // GitHub links. The loopback stand-in serves `o/r` (and `p/r`) with package `race`.

    const LINK: &str = "https://github.com/o/r#race";
    const CANONICAL: &str = "https://github.com/o/r#race";
    const OTHER_LINK: &str = "https://github.com/p/r#race";

    fn zip_at(version: &str) -> Vec<u8> {
        plugin_zip(PLUGIN, version)
    }

    fn client_for(base: &str) -> LinkClient {
        LinkClient::for_test(base, &["127.0.0.1"])
    }

    /// A stand-in whose `o/r` has the given `(tag, zip)` releases.
    async fn github(releases: Vec<(&'static str, Vec<u8>)>) -> String {
        serve(move |base| release_routes(base, "o", &releases)).await
    }

    /// Installs a plugin ZIP from disk, as the native picker does.
    fn install_zip_file(h: &Harness, name: &str, bytes: &[u8]) {
        let path = h.fixture.dir.path().join(name);
        write_signed_zip(&path, bytes, 1);
        let ticket = h.host.picker_ticket(&h.activation).unwrap();
        let preview = h.host.preview(&h.activation, ticket, &path, true).unwrap();
        h.host.install(&h.activation, &preview.preview_id).unwrap();
    }

    fn write_signed_zip(path: &Path, bytes: &[u8], seed: u8) {
        std::fs::write(path, bytes).unwrap();
        std::fs::write(sidecar(path, ".sig"), test_signature(bytes, seed)).unwrap();
        std::fs::write(sidecar(path, ".pub"), test_public_key(seed)).unwrap();
    }

    #[test]
    fn picker_rejects_unsigned_zip() {
        let h = harness();
        let path = h.fixture.dir.path().join("unsigned.zip");
        std::fs::write(&path, zip_at("1.0.0")).unwrap();
        let ticket = h.host.picker_ticket(&h.activation).unwrap();
        assert!(h.host.preview(&h.activation, ticket, &path, true).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn picker_rejects_symlinked_signature() {
        use std::os::unix::fs::symlink;
        let h = harness();
        let path = h.fixture.dir.path().join("picked.zip");
        let bytes = zip_at("1.0.0");
        std::fs::write(&path, &bytes).unwrap();
        let signature = h.fixture.dir.path().join("real.sig");
        std::fs::write(&signature, test_signature(&bytes, 1)).unwrap();
        std::fs::write(sidecar(&path, ".pub"), test_public_key(1)).unwrap();
        symlink(signature, sidecar(&path, ".sig")).unwrap();
        let ticket = h.host.picker_ticket(&h.activation).unwrap();
        assert!(h.host.preview(&h.activation, ticket, &path, true).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn picker_sidecar_fifo_is_rejected_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("signature.sig");
        assert!(std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success());
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(read_regular_bounded(&fifo, 128).is_err());
        });
        assert!(receiver
            .recv_timeout(Duration::from_secs(2))
            .expect("FIFO read blocked"));
    }

    #[test]
    fn picker_refuses_a_teardown_after_reading_signed_bytes() {
        let h = harness();
        let path = h.fixture.dir.path().join("picked.zip");
        write_signed_zip(&path, &zip_at("1.0.0"), 1);
        let ticket = h.host.picker_ticket(&h.activation).unwrap();
        let paused = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let calls = Arc::new(AtomicUsize::new(0));
        let (test_paused, test_release, test_calls) =
            (paused.clone(), release.clone(), calls.clone());
        h.host.set_hook(Some(Arc::new(move |point| {
            if point == Point::Admitted && test_calls.fetch_add(1, Order::SeqCst) == 1 {
                test_paused.wait();
                test_release.wait();
            }
        })));
        let result = thread::scope(|scope| {
            let worker = scope.spawn(|| h.host.preview(&h.activation, ticket, &path, true));
            paused.wait();
            h.host.retire();
            release.wait();
            worker.join().unwrap()
        });
        assert_eq!(result.unwrap_err().code, "plugin-stale");
    }

    #[test]
    fn published_whatsapp_signed_zip_runs_through_native_host() {
        let zip = std::env::var_os("PEPPY_PUBLISHED_PLUGIN_ZIP");
        let signature = std::env::var_os("PEPPY_PUBLISHED_PLUGIN_SIGNATURE");
        if zip.is_none() && signature.is_none() {
            eprintln!("Published WhatsApp fixture not configured; skipping.");
            return;
        }
        let zip = zip.expect("PEPPY_PUBLISHED_PLUGIN_ZIP must be set");
        let signature = signature.expect("PEPPY_PUBLISHED_PLUGIN_SIGNATURE must be set");
        let bytes = std::fs::read(zip).expect("published ZIP must exist");
        let signature = std::fs::read(signature).expect("published signature must exist");
        let h = harness();
        let path = h.fixture.dir.path().join("published.zip");
        std::fs::write(&path, &bytes).unwrap();
        std::fs::write(sidecar(&path, ".sig"), &signature).unwrap();
        let picker = h.host.picker_ticket(&h.activation).unwrap();
        let preview = h.host.preview(&h.activation, picker, &path, true).unwrap();
        assert_eq!(preview.manifest.id, "pro.peppy.whatsapp");
        assert!(preview.requires_approval);
        let ticket = h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .unwrap();
        let official = peppy_plugin_signature::PublisherKey::from_pem(
            peppy_plugin_signature::PEPPY_PUBLISHER_KEY_PEM,
        )
        .unwrap()
        .fingerprint();
        assert_eq!(ticket.signer, official);
        let installed = h
            .host
            .commit_install(ticket.resolve_confirmation(true).unwrap())
            .unwrap();
        assert_eq!(installed.id, "pro.peppy.whatsapp");
        h.host
            .with_host(&h.activation, |state| {
                let loaded = state
                    .store_ref()?
                    .load_signed("pro.peppy.whatsapp")
                    .map_err(package_error)?;
                assert_eq!(loaded.tree_hash, preview.tree_hash);
                assert!(loaded
                    .files
                    .iter()
                    .all(|file| !file.path.starts_with("server/")));
                assert!(matches!(
                    state.slots.get("pro.peppy.whatsapp"),
                    Some(Slot::Running(_))
                ));
                Ok(())
            })
            .unwrap();

        std::fs::write(sidecar(&path, ".sig"), b"AA==").unwrap();
        assert!(h.host.preview(&h.activation, picker, &path, true).is_err());
        std::fs::write(sidecar(&path, ".sig"), &signature).unwrap();
        let mut altered = bytes;
        altered[0] ^= 1;
        std::fs::write(&path, altered).unwrap();
        assert!(h.host.preview(&h.activation, picker, &path, true).is_err());
        eprintln!(
            "Verified published WhatsApp ZIP, signed load, runtime, and both tamper refusals."
        );
    }

    #[test]
    fn developer_picker_is_fenced_by_off_then_on() {
        let h = harness();
        assert!(!h.host.developer_folders_status(&h.activation).unwrap());
        assert!(h.host.developer_picker_ticket(&h.activation).is_err());
        let enable = h.host.developer_setting_ticket(&h.activation).unwrap();
        assert!(h.host.finish_developer_enable(enable, true).unwrap());
        let picker = h.host.developer_picker_ticket(&h.activation).unwrap();
        h.host.disable_developer_folders(&h.activation).unwrap();
        let enable = h.host.developer_setting_ticket(&h.activation).unwrap();
        h.host.finish_developer_enable(enable, true).unwrap();
        assert!(h
            .host
            .preview_developer_folder(&h.activation, picker, h.fixture.dir.path())
            .is_err());
    }

    #[test]
    fn disabling_invalidates_pending_enable_confirmation() {
        let h = harness();
        let ticket = h.host.developer_setting_ticket(&h.activation).unwrap();
        h.host.disable_developer_folders(&h.activation).unwrap();
        assert!(h.host.finish_developer_enable(ticket, true).is_err());
        assert!(!h.host.developer_folders_status(&h.activation).unwrap());
    }

    #[test]
    fn developer_setting_resets_on_session_teardown() {
        let h = harness();
        let ticket = h.host.developer_setting_ticket(&h.activation).unwrap();
        h.host.finish_developer_enable(ticket, true).unwrap();
        h.host.retire();
        assert!(!h.host.developer_folders_status(&h.activation).unwrap());
    }

    #[test]
    fn developer_approval_cannot_commit_after_off_then_on() {
        let h = harness();
        let folder = h.fixture.dir.path().join("developer");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("peppy-plugin.json"), r#"{"id":"com.example.dev","name":"Dev","version":"1.0.0","apiVersion":1,"main":"main.js","permissions":[],"origins":[],"contributes":{"views":[{"id":"inbox","title":"Inbox"}],"messageActions":[{"id":"translate","title":"Translate"}]}}"#).unwrap();
        std::fs::write(folder.join("main.js"), MAIN_JS).unwrap();
        let enable = h.host.developer_setting_ticket(&h.activation).unwrap();
        h.host.finish_developer_enable(enable, true).unwrap();
        let picker = h.host.developer_picker_ticket(&h.activation).unwrap();
        let preview = h
            .host
            .preview_developer_folder(&h.activation, picker, &folder)
            .unwrap();
        let ticket = h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .unwrap();
        h.host.disable_developer_folders(&h.activation).unwrap();
        let enable = h.host.developer_setting_ticket(&h.activation).unwrap();
        h.host.finish_developer_enable(enable, true).unwrap();
        assert!(h
            .host
            .commit_install(ticket.resolve_confirmation(true).unwrap())
            .is_err());
    }

    #[test]
    fn developer_conversion_confirms_removal_of_legacy_link_and_checks() {
        let h = harness();
        let automatic = CancellationToken::new();
        h.host
            .with_host(&h.activation, |state| {
                let store = state.store_mut()?;
                let preview = store
                    .preview_zip_bytes(&zip_at("1.0.0"))
                    .map_err(package_error)?;
                store
                    .install_with_source(
                        &preview.preview_id,
                        InstallSource::Link(PluginLink {
                            url: CANONICAL.to_owned(),
                            check_updates: true,
                        }),
                        || {},
                    )
                    .map_err(package_error)?;
                state.automatic.insert(
                    PLUGIN.to_owned(),
                    Automatic {
                        serial: 1,
                        token: automatic.clone(),
                    },
                );
                let cache = state.updates.as_mut().unwrap();
                cache.record(
                    PLUGIN,
                    CANONICAL,
                    iso_utc(1_765_000_000_000),
                    Some(Available {
                        version: "1.1.0".to_owned(),
                        tag: "race-v1.1.0".to_owned(),
                    }),
                );
                cache.save().unwrap();
                Ok(())
            })
            .unwrap();
        let folder = h.fixture.dir.path().join("developer-legacy");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("peppy-plugin.json"), r#"{"id":"com.example.race","name":"Race","version":"1.0.1","apiVersion":1,"main":"main.js","permissions":[],"origins":[],"contributes":{"views":[{"id":"inbox","title":"Inbox"}]}}"#).unwrap();
        std::fs::write(folder.join("main.js"), MAIN_JS).unwrap();
        let enable = h.host.developer_setting_ticket(&h.activation).unwrap();
        h.host.finish_developer_enable(enable, true).unwrap();
        let picker = h.host.developer_picker_ticket(&h.activation).unwrap();
        let preview = h
            .host
            .preview_developer_folder(&h.activation, picker, &folder)
            .unwrap();
        let ticket = h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .unwrap();
        let message = ticket.confirmation_message();
        assert!(message.contains(CANONICAL), "{message}");
        assert!(
            message.contains("removes") && message.contains("checks"),
            "{message}"
        );
        assert!(ticket.resolve_confirmation(false).is_err());
        assert!(!automatic.is_cancelled());
        h.host
            .with_host(&h.activation, |state| {
                assert!(state
                    .updates
                    .as_ref()
                    .unwrap()
                    .check_for(PLUGIN, CANONICAL)
                    .is_some());
                let link = state
                    .store_ref()?
                    .link(PLUGIN)
                    .map_err(package_error)?
                    .unwrap();
                assert_eq!(link.url, CANONICAL);
                assert!(link.check_updates);
                Ok(())
            })
            .unwrap();
        let preview = h
            .host
            .preview_developer_folder(&h.activation, picker, &folder)
            .unwrap();
        let ticket = h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .unwrap();
        let summary = h
            .host
            .commit_install(ticket.resolve_confirmation(true).unwrap())
            .unwrap();
        assert!(matches!(summary.source, PluginSource::File));
        assert!(automatic.is_cancelled());
        h.host
            .with_host(&h.activation, |state| {
                assert!(state
                    .updates
                    .as_ref()
                    .unwrap()
                    .check_for(PLUGIN, CANONICAL)
                    .is_none());
                assert!(!state.automatic.contains_key(PLUGIN));
                assert!(state
                    .store_ref()?
                    .link(PLUGIN)
                    .map_err(package_error)?
                    .is_none());
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn disabling_developer_folders_stops_only_developer_instances() {
        let h = harness();
        install(&h);
        let folder = h.fixture.dir.path().join("developer");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("peppy-plugin.json"), r#"{"id":"com.example.dev","name":"Dev","version":"1.0.0","apiVersion":1,"main":"main.js","permissions":[],"origins":[],"contributes":{"views":[{"id":"inbox","title":"Inbox"}],"messageActions":[{"id":"translate","title":"Translate"}]}}"#).unwrap();
        std::fs::write(folder.join("main.js"), MAIN_JS).unwrap();
        let enable = h.host.developer_setting_ticket(&h.activation).unwrap();
        h.host.finish_developer_enable(enable, true).unwrap();
        let picker = h.host.developer_picker_ticket(&h.activation).unwrap();
        let preview = h
            .host
            .preview_developer_folder(&h.activation, picker, &folder)
            .unwrap();
        h.host.install(&h.activation, &preview.preview_id).unwrap();
        assert!(matches!(
            h.host.lock().slots.get("com.example.dev"),
            Some(Slot::Running(_))
        ));
        let (paused, release) = pause_at(&h.host, Point::Guest);
        let result = thread::scope(|scope| {
            let worker = scope.spawn(|| {
                h.host
                    .render(&h.activation, "com.example.dev", view(Some("conv-1")))
            });
            paused.wait();
            h.host.disable_developer_folders(&h.activation).unwrap();
            release.wait();
            worker.join().unwrap()
        });
        h.host.set_hook(None);
        assert_eq!(result.unwrap(), stale_render());
        let state = h.host.lock();
        assert!(!matches!(
            state.slots.get("com.example.dev"),
            Some(Slot::Running(_))
        ));
        assert!(matches!(state.slots.get(PLUGIN), Some(Slot::Running(_))));
        drop(state);
        let ticket = h.host.developer_setting_ticket(&h.activation).unwrap();
        h.host.finish_developer_enable(ticket, true).unwrap();
        assert!(matches!(
            h.host.lock().slots.get("com.example.dev"),
            Some(Slot::Running(_))
        ));
    }

    #[test]
    fn picker_accepts_signed_zip_and_shows_signer_change() {
        let h = harness();
        let bytes = zip_at("1.0.0");
        install_zip_file(&h, "first.zip", &bytes);
        let path = h.fixture.dir.path().join("replacement.zip");
        write_signed_zip(&path, &bytes, 2);
        let picker = h.host.picker_ticket(&h.activation).unwrap();
        let preview = h.host.preview(&h.activation, picker, &path, true).unwrap();
        let ticket = h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .unwrap();
        assert!(ticket.preview.requires_approval);
        let first = peppy_plugin_signature::PublisherKey::from_pem(&test_public_key(1))
            .unwrap()
            .fingerprint();
        let second = peppy_plugin_signature::PublisherKey::from_pem(&test_public_key(2))
            .unwrap()
            .fingerprint();
        assert_eq!(ticket.signer_before.as_deref(), Some(first.as_str()));
        assert_eq!(ticket.signer, second);
        let message = ticket.confirmation_message();
        assert!(message.contains(&format!("Previous signer: {first}")));
        assert!(message.contains(&format!("New signer: {second}")));
        assert_eq!(
            ticket.resolve_confirmation(false).err().unwrap().code,
            "plugin-approval-declined"
        );
    }

    #[test]
    fn unsigned_installed_plugin_cannot_start() {
        let h = harness();
        h.host
            .with_host(&h.activation, |state| {
                let store = state.store_mut()?;
                let preview = store
                    .preview_zip_bytes(&zip_at("1.0.0"))
                    .map_err(package_error)?;
                let entry = store.install(&preview.preview_id).map_err(package_error)?;
                assert!(state.try_start(PLUGIN).is_err());
                assert_eq!(state.summary(&entry).state, PluginState::NeedsApproval);
                Ok(())
            })
            .unwrap();
    }

    /// Resolves a link and installs its preview, as the consent dialog does.
    async fn install_from_link(h: &Harness, url: &str) -> PluginSummary {
        let preview = h
            .host
            .resolve_link(&h.activation, url, "install")
            .await
            .unwrap()
            .unwrap();
        h.host.install(&h.activation, &preview.preview_id).unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn link_preview_rejects_unsigned_release() {
        let h = harness();
        let base = serve(|base| {
            let mut routes = release_routes(base, "o", &[("race-v1.0.0", zip_at("1.0.0"))]);
            routes.retain(|(path, _)| !path.ends_with(".sig"));
            routes
        })
        .await;
        h.host.set_link_client(client_for(&base));
        assert!(h
            .host
            .resolve_link(&h.activation, LINK, "unsigned-link")
            .await
            .is_err());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn link_preview_accepts_signed_release() {
        let h = harness();
        h.host.set_link_client(client_for(
            &github(vec![("race-v1.0.0", zip_at("1.0.0"))]).await,
        ));
        let preview = h
            .host
            .resolve_link(&h.activation, LINK, "signed-link")
            .await
            .unwrap()
            .unwrap();
        let ticket = h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .unwrap();
        assert!(ticket.preview.requires_approval);
        assert!(ticket.signer_before.is_none());
        assert_eq!(
            ticket.signer,
            peppy_plugin_signature::PublisherKey::from_pem(&test_public_key(1))
                .unwrap()
                .fingerprint()
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn consent_names_first_and_retained_sources_with_check_state() {
        for checks_on in [true, false] {
            let h = harness();
            let base = github(vec![("race-v1.0.0", zip_at("1.0.0"))]).await;
            h.host.set_link_client(client_for(&base));
            let preview = h
                .host
                .resolve_link(&h.activation, LINK, "first")
                .await
                .unwrap()
                .unwrap();
            let ticket = h
                .host
                .prepare_install(&h.activation, &preview.preview_id)
                .unwrap();
            let text = ticket.confirmation_message();
            assert!(text.contains(&format!("GitHub link {CANONICAL}")), "{text}");
            assert!(
                text.contains(&format!("Future updates will come from {CANONICAL}.")),
                "{text}"
            );
            h.host
                .commit_install(ticket.resolve_confirmation(true).unwrap())
                .unwrap();
            if !checks_on {
                h.host
                    .set_update_checks(&h.activation, PLUGIN, false)
                    .unwrap();
            }
            let changed = serve(|base| {
                let mut routes = release_routes(base, "o", &[("race-v1.0.0", zip_at("1.0.0"))]);
                for (path, reply) in &mut routes {
                    if path == "/dl/o/race-v1.0.0/race.zip.sig" {
                        *reply = Reply::ok(test_signature(&zip_at("1.0.0"), 2).into_bytes());
                    } else if path == "/repos/o/r/contents/cosign.pub?ref=race-v1.0.0" {
                        *reply = Reply::ok(test_public_key(2).into_bytes());
                    }
                }
                routes
            })
            .await;
            h.host.set_link_client(client_for(&changed));
            let preview = h
                .host
                .resolve_link(&h.activation, LINK, "key-change")
                .await
                .unwrap()
                .unwrap();
            let ticket = h
                .host
                .prepare_install(&h.activation, &preview.preview_id)
                .unwrap();
            let text = ticket.confirmation_message();
            let future = if checks_on {
                format!("Future updates will come from {CANONICAL}.")
            } else {
                format!("Future updates will come from {CANONICAL}, but update checks for this plugin stay off.")
            };
            assert!(text.contains("Source (unchanged):"), "{text}");
            assert!(
                text.contains(&format!("GitHub link {CANONICAL}")) && text.contains(&future),
                "{text}"
            );
            assert!(
                text.contains(ticket.signer_before.as_ref().unwrap())
                    && text.contains(&ticket.signer)
            );

            let path = h.fixture.dir.path().join("replacement.zip");
            write_signed_zip(&path, &zip_at("1.0.1"), 2);
            let picker = h.host.picker_ticket(&h.activation).unwrap();
            let preview = h.host.preview(&h.activation, picker, &path, true).unwrap();
            let ticket = h
                .host
                .prepare_install(&h.activation, &preview.preview_id)
                .unwrap();
            let text = ticket.confirmation_message();
            assert!(text.contains("ZIP file on this computer"), "{text}");
            assert!(
                text.contains(&format!("Keeps the update link {CANONICAL}"))
                    && text.contains(&future),
                "{text}"
            );
            assert_eq!(
                text.contains("An update from that link replaces these files."),
                checks_on
            );
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn damaged_link_repair_consent_preserves_prior_identity_and_opt_out() {
        let h = harness();
        let base = serve(|base| {
            let mut routes = release_routes(base, "o", &[("race-v1.0.0", zip_at("1.0.0"))]);
            routes.extend(release_routes(
                base,
                "p",
                &[("race-v1.0.0", zip_at("1.0.0"))],
            ));
            for (path, reply) in &mut routes {
                if path == "/dl/p/race-v1.0.0/race.zip.sig" {
                    *reply = Reply::ok(test_signature(&zip_at("1.0.0"), 2).into_bytes());
                } else if path == "/repos/p/r/contents/cosign.pub?ref=race-v1.0.0" {
                    *reply = Reply::ok(test_public_key(2).into_bytes());
                }
            }
            routes
        })
        .await;
        h.host.set_link_client(client_for(&base));
        install_from_link(&h, LINK).await;
        h.host
            .set_update_checks(&h.activation, PLUGIN, false)
            .unwrap();
        h.host.set_enabled(&h.activation, PLUGIN, false).unwrap();
        let hash = summary_of(&h, PLUGIN).tree_hash;
        let main = h
            .activation
            .plugins_root
            .join(binding_key(&h.session))
            .join(PLUGIN)
            .join("versions")
            .join(hash)
            .join("main.js");
        std::fs::write(&main, b"damaged").unwrap();

        let preview = h
            .host
            .resolve_link(&h.activation, LINK, "repair-cancel")
            .await
            .unwrap()
            .unwrap();
        let ticket = h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .unwrap();
        let old = peppy_plugin_signature::PublisherKey::from_pem(&test_public_key(1))
            .unwrap()
            .fingerprint();
        assert_eq!(ticket.signer_before.as_deref(), Some(old.as_str()));
        assert_eq!(ticket.source_before.as_deref(), Some(CANONICAL));
        assert!(!ticket.source_checks);
        assert!(ticket.resolve_confirmation(false).is_err());
        assert_eq!(std::fs::read(&main).unwrap(), b"damaged");

        let preview = h
            .host
            .resolve_link(&h.activation, LINK, "repair-same")
            .await
            .unwrap()
            .unwrap();
        let ticket = h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .unwrap();
        let text = ticket.confirmation_message();
        assert!(
            text.contains(&old) && text.matches(CANONICAL).count() >= 2,
            "{text}"
        );
        let summary = h
            .host
            .commit_install(ticket.resolve_confirmation(true).unwrap())
            .unwrap();
        assert_eq!(summary.state, PluginState::Disabled);
        assert_eq!(link_url_of(&summary).as_deref(), Some(CANONICAL));
        assert_eq!(update_checks_of(&summary), Some(false));
        std::fs::write(&main, b"damaged again").unwrap();

        let preview = h
            .host
            .resolve_link(&h.activation, OTHER_LINK, "repair-switch")
            .await
            .unwrap()
            .unwrap();
        let ticket = h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .unwrap();
        let new = peppy_plugin_signature::PublisherKey::from_pem(&test_public_key(2))
            .unwrap()
            .fingerprint();
        let text = ticket.confirmation_message();
        assert!(
            text.contains(&old)
                && text.contains(&new)
                && text.contains(CANONICAL)
                && text.contains(OTHER_LINK),
            "{text}"
        );
        let summary = h
            .host
            .commit_install(ticket.resolve_confirmation(true).unwrap())
            .unwrap();
        assert_eq!(summary.state, PluginState::Disabled);
        assert_eq!(link_url_of(&summary).as_deref(), Some(OTHER_LINK));
        assert_eq!(update_checks_of(&summary), Some(false));
    }

    fn summary_of(h: &Harness, id: &str) -> PluginSummary {
        h.host
            .list(&h.activation)
            .unwrap()
            .into_iter()
            .find(|summary| summary.id == id)
            .expect("plugin is installed")
    }

    fn update_checks_of(summary: &PluginSummary) -> Option<bool> {
        match summary.source {
            PluginSource::Link { check_updates, .. } => Some(check_updates),
            PluginSource::File => None,
        }
    }

    fn link_url_of(summary: &PluginSummary) -> Option<String> {
        match &summary.source {
            PluginSource::Link { url, .. } => Some(url.clone()),
            PluginSource::File => None,
        }
    }

    fn cache_path(h: &Harness) -> PathBuf {
        h.activation
            .plugins_root
            .join(binding_key(&h.session))
            .join(updates::FILE_NAME)
    }

    fn partial_download_exists(dir: &Path) -> bool {
        std::fs::read_dir(dir).is_ok_and(|entries| {
            entries
                .flatten()
                .any(|entry| entry.file_name().to_string_lossy().starts_with(".link-"))
        })
    }

    async fn wait_until(mut condition: impl FnMut() -> bool) {
        for _ in 0..500 {
            if condition() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the condition was never reached");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn resolve_link_previews_a_new_install_with_its_link() {
        let h = harness();
        h.host.set_link_client(client_for(
            &github(vec![("race-v1.0.0", zip_at("1.0.0"))]).await,
        ));
        let preview = h
            .host
            .resolve_link(&h.activation, LINK, "req-new")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(preview.kind, InstallKind::New);
        assert_eq!(
            preview.link,
            Some(InstallLink {
                url: CANONICAL.to_owned(),
                tag: "race-v1.0.0".to_owned(),
            })
        );
        assert!(
            h.host.list(&h.activation).unwrap().is_empty(),
            "a preview installs nothing"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn resolve_link_refuses_a_request_id_longer_than_64_characters() {
        let h = harness();
        let error = h
            .host
            .resolve_link(&h.activation, LINK, &"r".repeat(65))
            .await
            .unwrap_err();
        assert_eq!(error.code, "invalid-request");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_cancelled_download_returns_none_and_leaves_no_file() {
        let base = serve(|base| {
            let mut routes = release_routes(base, "o", &[("race-v1.0.0", zip_at("1.0.0"))]);
            routes.retain(|(path, _)| path != "/dl/o/race-v1.0.0/race.zip");
            routes.push((
                "/dl/o/race-v1.0.0/race.zip".to_owned(),
                Reply::stalled(vec![0u8; 1024]),
            ));
            routes
        })
        .await;
        let h = harness();
        h.host.set_link_client(client_for(&base));
        let dir = h.activation.plugins_root.join(binding_key(&h.session));
        let (host, activation) = (Arc::clone(&h.host), h.activation.clone());
        let request =
            tokio::spawn(async move { host.resolve_link(&activation, LINK, "req-cancel").await });
        wait_until(|| partial_download_exists(&dir)).await;
        h.host.cancel_download(&h.activation, "req-cancel").unwrap();
        assert_eq!(request.await.unwrap().unwrap(), None);
        assert!(!partial_download_exists(&dir), "no partial file is left");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_release_whose_package_version_is_not_its_tag_is_refused() {
        let h = harness();
        h.host.set_link_client(client_for(
            &github(vec![("race-v1.0.0", zip_at("1.0.1"))]).await,
        ));
        let error = h
            .host
            .resolve_link(&h.activation, LINK, "req-mismatch")
            .await
            .unwrap_err();
        assert_eq!(error.code, "plugin-invalid-package");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_same_tree_release_from_a_link_is_a_source_change_and_the_preview_writes_nothing() {
        let h = harness();
        h.host.set_link_client(client_for(
            &github(vec![("race-v1.0.0", zip_at("1.0.0"))]).await,
        ));
        install_zip_file(&h, "race.zip", &zip_at("1.0.0"));
        let preview = h
            .host
            .resolve_link(&h.activation, LINK, "req-same")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            preview.kind,
            InstallKind::Update,
            "a source change, not a same"
        );
        assert!(preview.requires_approval);
        assert_eq!(
            preview.source_change_only,
            Some(true),
            "the tree is identical"
        );
        assert_eq!(
            preview.link.map(|link| link.url).as_deref(),
            Some(CANONICAL)
        );
        assert_eq!(
            link_url_of(&summary_of(&h, PLUGIN)),
            None,
            "the preview records no link"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn approving_a_same_tree_source_change_records_the_link_with_checks_on() {
        let h = harness();
        h.host.set_link_client(client_for(
            &github(vec![("race-v1.0.0", zip_at("1.0.0"))]).await,
        ));
        install_zip_file(&h, "race.zip", &zip_at("1.0.0"));
        let preview = h
            .host
            .resolve_link(&h.activation, LINK, "req-approve")
            .await
            .unwrap()
            .unwrap();
        let ticket = h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .unwrap();
        let text = approval_message(&ticket.preview, ticket.source_change().as_ref());
        assert!(
            text.contains(
                "From a folder or ZIP file\nTo https://github.com/o/r#race\nThe installed files stay the same. Future updates will come from https://github.com/o/r#race."
            ),
            "{text}"
        );
        let summary = h
            .host
            .commit_install(ticket.resolve_confirmation(true).unwrap())
            .unwrap();
        assert_eq!(link_url_of(&summary).as_deref(), Some(CANONICAL));
        assert_eq!(update_checks_of(&summary), Some(true));
        assert!(matches!(summary.source, PluginSource::Link { .. }));
        assert_eq!(summary.version, "1.0.0", "the package did not change");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn refusing_a_same_tree_source_change_records_nothing() {
        let h = harness();
        h.host.set_link_client(client_for(
            &github(vec![("race-v1.0.0", zip_at("1.0.0"))]).await,
        ));
        install_zip_file(&h, "race.zip", &zip_at("1.0.0"));
        let preview = h
            .host
            .resolve_link(&h.activation, LINK, "req-refuse")
            .await
            .unwrap()
            .unwrap();
        let ticket = h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .unwrap();
        assert_eq!(
            ticket.resolve_confirmation(false).err().unwrap().code,
            "plugin-approval-declined"
        );
        assert_eq!(
            link_url_of(&summary_of(&h, PLUGIN)),
            None,
            "nothing was recorded"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_same_link_already_recorded_with_the_same_tree_stays_a_plain_same() {
        let h = harness();
        h.host.set_link_client(client_for(
            &github(vec![("race-v1.0.0", zip_at("1.0.0"))]).await,
        ));
        install_from_link(&h, LINK).await;
        let preview = h
            .host
            .resolve_link(&h.activation, LINK, "req-again")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(preview.kind, InstallKind::Same);
        assert!(!preview.requires_approval);
        assert_eq!(
            link_url_of(&summary_of(&h, PLUGIN)).as_deref(),
            Some(CANONICAL)
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_different_link_for_an_installed_id_is_an_update_that_switches_the_source() {
        let h = harness();
        let base = serve(|base| {
            let mut routes = release_routes(base, "o", &[("race-v1.0.0", zip_at("1.0.0"))]);
            routes.extend(release_routes(
                base,
                "p",
                &[("race-v1.0.0", zip_at("1.0.0"))],
            ));
            routes
        })
        .await;
        h.host.set_link_client(client_for(&base));
        install_from_link(&h, LINK).await;

        let preview = h
            .host
            .resolve_link(&h.activation, OTHER_LINK, "req-switch")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(preview.kind, InstallKind::Update);
        assert!(preview.requires_approval);
        assert_eq!(
            preview.link.map(|link| link.url).as_deref(),
            Some(OTHER_LINK)
        );

        let summary = h.host.install(&h.activation, &preview.preview_id).unwrap();
        assert_eq!(link_url_of(&summary).as_deref(), Some(OTHER_LINK));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn installing_a_link_records_it_and_keeps_the_check_setting_of_the_link_it_replaces() {
        let h = harness();
        h.host.set_link_client(client_for(
            &github(vec![("race-v1.0.0", zip_at("1.0.0"))]).await,
        ));
        let first = install_from_link(&h, LINK).await;
        assert_eq!(link_url_of(&first).as_deref(), Some(CANONICAL));
        assert_eq!(update_checks_of(&first), Some(true));

        h.host
            .set_update_checks(&h.activation, PLUGIN, false)
            .unwrap();
        h.host.set_link_client(client_for(
            &github(vec![
                ("race-v1.0.0", zip_at("1.0.0")),
                ("race-v1.0.1", zip_at("1.0.1")),
            ])
            .await,
        ));
        let updated = install_from_link(&h, LINK).await;
        assert_eq!(updated.version, "1.0.1");
        assert_eq!(update_checks_of(&updated), Some(false));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_zip_install_over_a_link_plugin_keeps_the_link() {
        let h = harness();
        h.host.set_link_client(client_for(
            &github(vec![("race-v1.0.0", zip_at("1.0.0"))]).await,
        ));
        install_from_link(&h, LINK).await;
        let automatic = CancellationToken::new();
        {
            let mut state = h.host.lock();
            state.automatic.insert(
                PLUGIN.to_owned(),
                Automatic {
                    serial: 1,
                    token: automatic.clone(),
                },
            );
            state.updates.as_mut().unwrap().record(
                PLUGIN,
                CANONICAL,
                iso_utc(1_765_000_000_000),
                Some(Available {
                    version: "1.2.0".to_owned(),
                    tag: "race-v1.2.0".to_owned(),
                }),
            );
        }
        install_zip_file(&h, "race-1.0.1.zip", &zip_at("1.0.1"));
        let summary = summary_of(&h, PLUGIN);
        assert_eq!(summary.version, "1.0.1");
        assert_eq!(link_url_of(&summary).as_deref(), Some(CANONICAL));
        assert!(!automatic.is_cancelled());
        assert!(h
            .host
            .lock()
            .updates
            .as_ref()
            .unwrap()
            .check_for(PLUGIN, CANONICAL)
            .is_some());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn signed_local_downgrade_requires_confirmation_and_preserves_link() {
        let h = harness();
        h.host.set_link_client(client_for(
            &github(vec![("race-v2.0.0", zip_at("2.0.0"))]).await,
        ));
        install_from_link(&h, LINK).await;
        h.host
            .set_update_checks(&h.activation, PLUGIN, false)
            .unwrap();
        let original = summary_of(&h, PLUGIN);
        let path = h.fixture.dir.path().join("older.zip");
        write_signed_zip(&path, &zip_at("1.0.0"), 1);
        let picker = h.host.picker_ticket(&h.activation).unwrap();
        let preview = h.host.preview(&h.activation, picker, &path, true).unwrap();
        h.host
            .with_host(&h.activation, |state| {
                assert!(state.store_mut()?.install(&preview.preview_id).is_err());
                Ok(())
            })
            .unwrap();

        let preview = h.host.preview(&h.activation, picker, &path, true).unwrap();
        let ticket = h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .unwrap();
        assert_eq!(ticket.downgrade_from.as_deref(), Some("2.0.0"));
        assert!(ticket.preview.requires_approval);
        let text = ticket.confirmation_message();
        assert!(
            text.contains("2.0.0") && text.contains("1.0.0") && text.contains("older"),
            "{text}"
        );
        assert!(text.contains(CANONICAL), "{text}");
        assert_eq!(ticket.confirmation_action(), "Use older version");
        assert!(ticket.resolve_confirmation(false).is_err());
        let unchanged = summary_of(&h, PLUGIN);
        assert_eq!(unchanged.tree_hash, original.tree_hash);
        assert_eq!(link_url_of(&unchanged).as_deref(), Some(CANONICAL));
        assert_eq!(update_checks_of(&unchanged), Some(false));

        let preview = h.host.preview(&h.activation, picker, &path, true).unwrap();
        let stale = h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .unwrap();
        install_zip_file(&h, "newer.zip", &zip_at("2.1.0"));
        assert!(h
            .host
            .commit_install(stale.resolve_confirmation(true).unwrap())
            .is_err());
        assert_eq!(summary_of(&h, PLUGIN).version, "2.1.0");

        let preview = h.host.preview(&h.activation, picker, &path, true).unwrap();
        let ticket = h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .unwrap();
        let summary = h
            .host
            .commit_install(ticket.resolve_confirmation(true).unwrap())
            .unwrap();
        assert_eq!(summary.version, "1.0.0");
        assert_eq!(link_url_of(&summary).as_deref(), Some(CANONICAL));
        assert_eq!(update_checks_of(&summary), Some(false));
        h.host.retire();
        assert_eq!(summary_of(&h, PLUGIN).version, "1.0.0");
        h.host
            .with_host(&h.activation, |state| {
                assert_eq!(
                    state
                        .store_ref()?
                        .load_signed(PLUGIN)
                        .map_err(package_error)?
                        .manifest
                        .version,
                    "1.0.0"
                );
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn downgrade_ticket_is_fenced_when_server_epoch_advances() {
        let h = harness();
        install_zip_file(&h, "new.zip", &zip_at("2.0.0"));
        let original = summary_of(&h, PLUGIN);
        let path = h.fixture.dir.path().join("older.zip");
        write_signed_zip(&path, &zip_at("1.0.0"), 1);
        let picker = h.host.picker_ticket(&h.activation).unwrap();
        let preview = h.host.preview(&h.activation, picker, &path, true).unwrap();
        let ticket = h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .unwrap();
        let active = h.session.client.key_status().unwrap().active_epoch.unwrap();
        h.session.set_security_status(|status| {
            status.vault = Some(crate::session::VaultSummary {
                epoch: active + 1,
                fingerprint: "new-server-epoch".to_owned(),
            });
        });
        assert!(h
            .host
            .commit_install(ticket.resolve_confirmation(true).unwrap())
            .is_err());
        assert_eq!(summary_of(&h, PLUGIN).tree_hash, original.tree_hash);
        h.session.set_security_status(|status| status.vault = None);
        assert!(h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .is_err());
        assert_eq!(summary_of(&h, PLUGIN).tree_hash, original.tree_hash);
    }

    #[test]
    fn delayed_old_vault_publication_cannot_revive_downgrade() {
        let h = harness();
        install_zip_file(&h, "new.zip", &zip_at("2.0.0"));
        let original = summary_of(&h, PLUGIN);
        let old = crate::session::VaultSummary {
            epoch: 1,
            fingerprint: h.fixture.profile.fingerprint().unwrap(),
        };
        h.session.publish_vault_summary(old.clone());
        let path = h.fixture.dir.path().join("older.zip");
        write_signed_zip(&path, &zip_at("1.0.0"), 1);
        let picker = h.host.picker_ticket(&h.activation).unwrap();
        let preview = h.host.preview(&h.activation, picker, &path, true).unwrap();
        let ticket = h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .unwrap();
        let profile = KeyProfile::new(h.fixture.profile.vault_id, 2).unwrap();
        let newer = crate::session::VaultSummary {
            epoch: 2,
            fingerprint: profile.fingerprint().unwrap(),
        };
        h.session.publish_vault_summary(newer.clone());
        h.session.publish_vault_summary(old);
        assert_eq!(h.session.status.lock().unwrap().vault, Some(newer));
        assert!(h
            .host
            .commit_install(ticket.resolve_confirmation(true).unwrap())
            .is_err());
        assert!(h.host.preview(&h.activation, picker, &path, true).is_err());
        assert_eq!(summary_of(&h, PLUGIN).tree_hash, original.tree_hash);

        let root = peppy_crypto::derive_root_key(crate::tests::PHRASE, &profile).unwrap();
        let header = peppy_crypto::create_vault_check_header(&root, profile.clone()).unwrap();
        h.session
            .client
            .unlock(&profile, &header, crate::tests::PHRASE)
            .unwrap();
        h.session.activate_epoch_if_newer(2).unwrap();
        assert!(h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .is_err());
        assert!(h.host.preview(&h.activation, picker, &path, true).is_ok());
    }

    #[test]
    fn stale_verified_unlock_does_not_clear_newer_mismatch() {
        let h = harness();
        h.session
            .publish_vault_summary(crate::session::VaultSummary {
                epoch: 2,
                fingerprint: "newer".to_owned(),
            });
        h.session.set_mismatch(true);
        h.session
            .clear_mismatch_after_verified_unlock(&crate::session::VaultSummary {
                epoch: 1,
                fingerprint: "older".to_owned(),
            });
        assert!(h.session.profile_mismatched());
    }

    #[test]
    fn unprepared_downgrade_preview_is_bound_to_its_issue_epoch() {
        let h = harness();
        install_zip_file(&h, "new.zip", &zip_at("2.0.0"));
        let path = h.fixture.dir.path().join("older.zip");
        write_signed_zip(&path, &zip_at("1.0.0"), 1);
        let picker = h.host.picker_ticket(&h.activation).unwrap();
        let old = h.host.preview(&h.activation, picker, &path, true).unwrap();
        let profile = KeyProfile::new(h.fixture.profile.vault_id, 2).unwrap();
        let root = peppy_crypto::derive_root_key(crate::tests::PHRASE, &profile).unwrap();
        let header = peppy_crypto::create_vault_check_header(&root, profile.clone()).unwrap();
        h.session
            .publish_vault_summary(crate::session::VaultSummary {
                epoch: 2,
                fingerprint: profile.fingerprint().unwrap(),
            });
        h.session
            .client
            .unlock(&profile, &header, crate::tests::PHRASE)
            .unwrap();
        h.session.activate_epoch_if_newer(2).unwrap();
        assert!(h
            .host
            .prepare_install(&h.activation, &old.preview_id)
            .is_err());
        let fresh = h.host.preview(&h.activation, picker, &path, true).unwrap();
        assert!(h
            .host
            .prepare_install(&h.activation, &fresh.preview_id)
            .is_ok());
    }

    #[test]
    fn unpublished_newer_mismatch_fences_older_verification_in_both_orders() {
        let older = crate::session::VaultSummary {
            epoch: 1,
            fingerprint: "older".to_owned(),
        };
        let newer = crate::session::VaultSummary {
            epoch: 2,
            fingerprint: "newer".to_owned(),
        };
        let h = harness();
        h.session.set_mismatch_for_vault(&newer);
        h.session.clear_mismatch_after_verified_unlock(&older);
        assert!(h.session.profile_mismatched());

        let h = harness();
        h.session.clear_mismatch_after_verified_unlock(&newer);
        h.session.set_mismatch_for_vault(&older);
        assert!(!h.session.profile_mismatched());
    }

    #[test]
    fn local_epoch_activation_waits_for_authority_and_invalidates_downgrade() {
        let h = harness();
        install_zip_file(&h, "new.zip", &zip_at("2.0.0"));
        let original = summary_of(&h, PLUGIN);
        let profile = KeyProfile::new(h.fixture.profile.vault_id, 2).unwrap();
        let root = peppy_crypto::derive_root_key(crate::tests::PHRASE, &profile).unwrap();
        let header = peppy_crypto::create_vault_check_header(&root, profile.clone()).unwrap();
        h.session
            .client
            .unlock(&profile, &header, crate::tests::PHRASE)
            .unwrap();
        let path = h.fixture.dir.path().join("older.zip");
        write_signed_zip(&path, &zip_at("1.0.0"), 1);
        let picker = h.host.picker_ticket(&h.activation).unwrap();
        let preview = h.host.preview(&h.activation, picker, &path, true).unwrap();
        let ticket = h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .unwrap();
        let gate = h.session.try_lock_read_authority().unwrap();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(|| {
                started_tx.send(()).unwrap();
                done_tx.send(h.session.activate_epoch_if_newer(2)).unwrap();
            });
            started_rx.recv().unwrap();
            assert!(done_rx.recv_timeout(Duration::from_millis(100)).is_err());
            drop(gate);
            done_rx
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
        });
        assert!(h
            .host
            .commit_install(ticket.resolve_confirmation(true).unwrap())
            .is_err());
        h.session.set_security_status(|status| {
            status.vault = Some(crate::session::VaultSummary {
                epoch: 2,
                fingerprint: profile.fingerprint().unwrap(),
            });
        });
        assert!(h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .is_err());
        assert_eq!(summary_of(&h, PLUGIN).tree_hash, original.tree_hash);
    }

    #[test]
    fn downgrade_confirmation_names_removed_access() {
        let h = harness();
        let manifest = |version: &str, permissions: &str, origins: &str| {
            format!(
                r#"{{"id":"com.example.race","name":"Race","version":"{version}","apiVersion":1,"main":"main.js","permissions":{permissions},"origins":{origins},"contributes":{{"views":[{{"id":"inbox","title":"Inbox"}}]}}}}"#
            )
        };
        let current = plugin_zip_manifest(
            &manifest("2.0.0", r#"["storage"]"#, r#"["https://example.com"]"#),
            MAIN_JS,
        );
        install_zip_file(&h, "new.zip", &current);
        let old = plugin_zip_manifest(&manifest("1.0.0", "[]", "[]"), MAIN_JS);
        let path = h.fixture.dir.path().join("old.zip");
        write_signed_zip(&path, &old, 1);
        let picker = h.host.picker_ticket(&h.activation).unwrap();
        let preview = h.host.preview(&h.activation, picker, &path, true).unwrap();
        let ticket = h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .unwrap();
        let text = ticket.confirmation_message();
        assert!(
            text.contains("Removed access:")
                && text.contains("Store plugin data")
                && text.contains("https://example.com"),
            "{text}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fetch_update_refuses_a_release_of_another_plugin() {
        let h = harness();
        h.host.set_link_client(client_for(
            &github(vec![("race-v1.0.0", zip_at("1.0.0"))]).await,
        ));
        install_from_link(&h, LINK).await;
        let other = plugin_zip("com.example.other", "1.0.0");
        h.host
            .set_link_client(client_for(&github(vec![("race-v1.0.0", other)]).await));
        let error = h
            .host
            .fetch_update(&h.activation, PLUGIN, "req-id")
            .await
            .unwrap_err();
        assert_eq!(error.code, "plugin-id-mismatch");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fetch_update_refuses_a_version_that_is_not_its_tag() {
        let h = harness();
        h.host.set_link_client(client_for(
            &github(vec![("race-v1.0.0", zip_at("1.0.0"))]).await,
        ));
        install_from_link(&h, LINK).await;
        h.host.set_link_client(client_for(
            &github(vec![("race-v1.0.0", zip_at("1.0.1"))]).await,
        ));
        let error = h
            .host
            .fetch_update(&h.activation, PLUGIN, "req-version")
            .await
            .unwrap_err();
        assert_eq!(error.code, "plugin-version-mismatch");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fetch_update_on_a_file_plugin_is_not_a_link() {
        let h = harness();
        install_zip_file(&h, "race.zip", &zip_at("1.0.0"));
        let error = h
            .host
            .fetch_update(&h.activation, PLUGIN, "req-file")
            .await
            .unwrap_err();
        assert_eq!(error.code, "plugin-not-link");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fetch_update_of_the_installed_version_clears_a_stale_offer() {
        let h = harness();
        h.host.set_link_client(client_for(
            &github(vec![("race-v1.0.0", zip_at("1.0.0"))]).await,
        ));
        install_from_link(&h, LINK).await;
        {
            let mut state = h.host.lock();
            let updates = state.updates.as_mut().unwrap();
            updates.record(
                PLUGIN,
                CANONICAL,
                iso_utc(1_765_000_000_000),
                Some(Available {
                    version: "1.0.0".to_owned(),
                    tag: "race-v1.0.0".to_owned(),
                }),
            );
        }
        let preview = h
            .host
            .fetch_update(&h.activation, PLUGIN, "req-same")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(preview.kind, InstallKind::Same);
        let state = h.host.lock();
        let check = state
            .updates
            .as_ref()
            .unwrap()
            .check_for(PLUGIN, CANONICAL)
            .unwrap();
        assert!(
            check.available.is_none(),
            "the same release clears the offer"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn check_updates_records_the_newest_release_and_keeps_the_offer() {
        let h = harness();
        h.host.set_link_client(client_for(
            &github(vec![("race-v1.0.0", zip_at("1.0.0"))]).await,
        ));
        install_from_link(&h, LINK).await;
        h.host.set_link_client(client_for(
            &github(vec![
                ("race-v1.0.0", zip_at("1.0.0")),
                ("race-v1.0.1", zip_at("1.0.1")),
            ])
            .await,
        ));
        let summary = h.host.check_updates(&h.activation, PLUGIN).await.unwrap();
        assert_eq!(
            summary.update_available,
            Some(PluginUpdate {
                version: "1.0.1".to_owned(),
                tag: "race-v1.0.1".to_owned(),
            })
        );
        assert!(matches!(
            summary.source,
            PluginSource::Link {
                last_checked_at: Some(_),
                ..
            }
        ));

        h.host.retire();
        let reloaded = summary_of(&h, PLUGIN);
        assert_eq!(reloaded.update_available, summary.update_available);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn check_updates_returns_the_link_error_and_records_nothing() {
        let h = harness();
        h.host.set_link_client(client_for(
            &github(vec![("race-v1.0.0", zip_at("1.0.0"))]).await,
        ));
        install_from_link(&h, LINK).await;
        h.host
            .set_link_client(client_for(&serve(|_| Vec::new()).await));
        let error = h
            .host
            .check_updates(&h.activation, PLUGIN)
            .await
            .unwrap_err();
        assert_eq!(error.code, "plugin-repo-not-found");
        assert!(matches!(
            summary_of(&h, PLUGIN).source,
            PluginSource::Link {
                last_checked_at: None,
                ..
            }
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn check_updates_on_a_file_plugin_is_not_a_link() {
        let h = harness();
        install_zip_file(&h, "race.zip", &zip_at("1.0.0"));
        let error = h
            .host
            .check_updates(&h.activation, PLUGIN)
            .await
            .unwrap_err();
        assert_eq!(error.code, "plugin-not-link");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn turning_checks_off_clears_the_offer_and_on_runs_one_check() {
        let h = harness();
        h.host.set_link_client(client_for(
            &github(vec![("race-v1.0.0", zip_at("1.0.0"))]).await,
        ));
        install_from_link(&h, LINK).await;
        h.host.set_link_client(client_for(
            &github(vec![
                ("race-v1.0.0", zip_at("1.0.0")),
                ("race-v1.0.1", zip_at("1.0.1")),
            ])
            .await,
        ));
        {
            let mut state = h.host.lock();
            state.updates.as_mut().unwrap().record(
                PLUGIN,
                CANONICAL,
                iso_utc(1_000),
                Some(Available {
                    version: "1.0.1".to_owned(),
                    tag: "race-v1.0.1".to_owned(),
                }),
            );
        }
        let off = h
            .host
            .set_update_checks(&h.activation, PLUGIN, false)
            .unwrap();
        assert_eq!(off.update_available, None);
        assert_eq!(update_checks_of(&off), Some(false));
        assert!(h
            .host
            .lock()
            .updates
            .as_ref()
            .unwrap()
            .check_for(PLUGIN, CANONICAL)
            .unwrap()
            .available
            .is_none());

        let on = h
            .host
            .set_update_checks(&h.activation, PLUGIN, true)
            .unwrap();
        assert_eq!(update_checks_of(&on), Some(true));
        wait_until(|| summary_of(&h, PLUGIN).update_available.is_some()).await;
        assert_eq!(
            summary_of(&h, PLUGIN)
                .update_available
                .map(|update| update.version),
            Some("1.0.1".to_owned())
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn removing_a_plugin_forgets_its_update_entry() {
        let h = harness();
        h.host.set_link_client(client_for(
            &github(vec![
                ("race-v1.0.0", zip_at("1.0.0")),
                ("race-v1.0.1", zip_at("1.0.1")),
            ])
            .await,
        ));
        install_from_link(&h, LINK).await;
        h.host.check_updates(&h.activation, PLUGIN).await.unwrap();
        assert!(std::fs::read_to_string(cache_path(&h))
            .unwrap()
            .contains(PLUGIN));

        h.host.remove(&h.activation, PLUGIN).unwrap();
        assert!(h
            .host
            .lock()
            .updates
            .as_ref()
            .unwrap()
            .check_for(PLUGIN, CANONICAL)
            .is_none());
        assert!(!std::fs::read_to_string(cache_path(&h))
            .unwrap()
            .contains(PLUGIN));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_schedule_skips_plugins_checked_under_six_hours_ago() {
        let h = harness();
        h.host.set_link_client(client_for(
            &github(vec![("race-v1.0.0", zip_at("1.0.0"))]).await,
        ));
        install_from_link(&h, LINK).await;
        let generation = h.host.lock().generation;
        let hour = 60 * 60 * 1000;
        let now = 1_765_000_000_000u64;

        assert_eq!(h.host.due_checks(generation, now).len(), 1, "never checked");
        h.host.lock().updates.as_mut().unwrap().record(
            PLUGIN,
            CANONICAL,
            iso_utc(now - hour),
            None,
        );
        assert!(
            h.host.due_checks(generation, now + 4 * hour).is_empty(),
            "checked an hour before the window"
        );
        assert_eq!(h.host.due_checks(generation, now + 5 * hour).len(), 1);

        h.host
            .set_update_checks(&h.activation, PLUGIN, false)
            .unwrap();
        assert!(
            h.host.due_checks(generation, now + 5 * hour).is_empty(),
            "a plugin with checks off is never due"
        );
    }

    /// `o/r`'s newest listing never finishes. Its tagged lookups and downloads still answer.
    async fn stalled_newest() -> String {
        serve(|base| {
            let mut routes = release_routes(base, "o", &[("race-v1.0.0", zip_at("1.0.0"))]);
            routes.retain(|(path, _)| !path.ends_with("per_page=100"));
            routes.push((
                "/repos/o/r/releases?per_page=100".to_owned(),
                Reply::stalled(b"[".to_vec()),
            ));
            routes
        })
        .await
    }

    /// A GitHub stand-in whose `o` listings never answer. Every other request is counted.
    async fn stalled_then_counting(stalled: Arc<AtomicUsize>, counted: Arc<AtomicUsize>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
            let (stalled, counted) = (Arc::clone(&stalled), Arc::clone(&counted));
            async move {
                if uri.path().starts_with("/repos/o/") {
                    stalled.fetch_add(1, Order::SeqCst);
                    std::future::pending::<()>().await;
                }
                counted.fetch_add(1, Order::SeqCst);
                axum::http::StatusCode::NOT_FOUND
            }
        });
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        base
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn at_most_four_link_requests_run_and_a_busy_host_refuses_a_fifth() {
        let h = harness();
        h.host.set_link_client(client_for(&stalled_newest().await));
        let mut requests = Vec::new();
        for index in 1..=4 {
            let (host, act) = (Arc::clone(&h.host), h.activation.clone());
            let id = format!("req-{index}");
            requests.push(tokio::spawn(async move {
                host.resolve_link(&act, LINK, &id).await
            }));
        }
        wait_until(|| h.host.lock().downloads.len() == 4).await;
        let error = h
            .host
            .resolve_link(&h.activation, LINK, "req-5")
            .await
            .unwrap_err();
        assert_eq!(error.code, "plugin-busy");
        // Teardown cancels every overlapping request, and each one ends without a result.
        h.host.retire();
        for request in requests {
            assert_eq!(request.await.unwrap().unwrap(), None);
        }
        assert!(h.host.lock().downloads.is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_active_request_id_is_refused_and_a_finished_one_is_reusable() {
        let h = harness();
        h.host.set_link_client(client_for(&stalled_newest().await));
        let (host, act) = (Arc::clone(&h.host), h.activation.clone());
        let first = tokio::spawn(async move { host.resolve_link(&act, LINK, "same").await });
        wait_until(|| h.host.lock().downloads.contains_key("same")).await;
        let error = h
            .host
            .resolve_link(&h.activation, LINK, "same")
            .await
            .unwrap_err();
        assert_eq!(error.code, "invalid-request");
        h.host.cancel_download(&h.activation, "same").unwrap();
        assert_eq!(first.await.unwrap().unwrap(), None);
        assert!(!h.host.lock().downloads.contains_key("same"));

        let (host, act) = (Arc::clone(&h.host), h.activation.clone());
        let again = tokio::spawn(async move { host.resolve_link(&act, LINK, "same").await });
        wait_until(|| h.host.lock().downloads.contains_key("same")).await;
        h.host.cancel_download(&h.activation, "same").unwrap();
        assert_eq!(again.await.unwrap().unwrap(), None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_cancel_that_arrives_before_its_request_stops_it_once() {
        let h = harness();
        h.host.set_link_client(client_for(
            &github(vec![("race-v1.0.0", zip_at("1.0.0"))]).await,
        ));
        h.host.cancel_download(&h.activation, "early").unwrap();
        assert_eq!(
            h.host
                .resolve_link(&h.activation, LINK, "early")
                .await
                .unwrap(),
            None
        );
        // The remembered cancel was used up by that request.
        assert!(h
            .host
            .resolve_link(&h.activation, LINK, "early")
            .await
            .unwrap()
            .is_some());
    }

    #[test]
    fn early_cancels_are_bounded_generation_scoped_and_expire() {
        let h = harness();
        let mut state = h.host.lock();
        state.remember_early_cancel("gone", 0, 0);
        assert!(
            !state.take_early_cancel("gone", 0, EARLY_CANCEL_MS),
            "expired after 60 s"
        );
        state.remember_early_cancel("kept", 0, 0);
        assert!(
            !state.take_early_cancel("kept", 1, 1),
            "another generation is not cancelled"
        );
        for index in 0..=EARLY_CANCEL_LIMIT {
            state.remember_early_cancel(&format!("id-{index}"), 0, 1);
        }
        assert!(
            !state.take_early_cancel("id-0", 0, 1),
            "the oldest entry was dropped"
        );
        assert!(state.take_early_cancel(&format!("id-{EARLY_CANCEL_LIMIT}"), 0, 1));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn teardown_stops_a_scheduled_pass_before_its_next_target() {
        let (stalled, counted) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let normal = serve(|base| {
            let mut routes = release_routes(base, "o", &[("race-v1.0.0", zip_at("1.0.0"))]);
            routes.extend(release_routes(
                base,
                "p",
                &[("race-v1.0.0", zip_at("1.0.0"))],
            ));
            routes
        })
        .await;
        let h = harness();
        h.host.set_link_client(client_for(&normal));
        // `alpha` sorts first, so the pass reaches its stalled lookup before `race`.
        install_zip_file_as_link(&h, "com.example.alpha", LINK).await;
        h.host.set_link_client(client_for(&normal));
        install_from_link(&h, OTHER_LINK).await;

        h.host.set_link_client(client_for(
            &stalled_then_counting(Arc::clone(&stalled), Arc::clone(&counted)).await,
        ));
        let generation = h.host.lock().generation;
        let host = Arc::clone(&h.host);
        let pass = tokio::spawn(async move { host.run_background_checks(generation).await });
        wait_until(|| stalled.load(Order::SeqCst) == 1).await;
        h.host.retire();
        tokio::time::timeout(Duration::from_secs(5), pass)
            .await
            .expect("the pass ends with the session")
            .unwrap();
        assert_eq!(
            counted.load(Order::SeqCst),
            0,
            "the next target was never requested"
        );
    }

    /// Installs `id` (`alpha`) from `url`, with the zip of that id at that repository.
    async fn install_zip_file_as_link(h: &Harness, id: &str, url: &str) {
        let base =
            serve(|base| release_routes(base, "o", &[("race-v1.0.0", plugin_zip(id, "1.0.0"))]))
                .await;
        h.host.set_link_client(client_for(&base));
        install_from_link(h, url).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn switching_repositories_never_reuses_the_old_cache_even_after_reopen() {
        let h = harness();
        let base = serve(|base| {
            let mut routes = release_routes(
                base,
                "o",
                &[
                    ("race-v1.0.0", zip_at("1.0.0")),
                    ("race-v1.0.1", zip_at("1.0.1")),
                ],
            );
            routes.extend(release_routes(
                base,
                "p",
                &[("race-v1.0.0", zip_at("1.0.0"))],
            ));
            routes
        })
        .await;
        // A starts at 1.0.0, then its repository publishes 1.0.1.
        h.host.set_link_client(client_for(
            &github(vec![("race-v1.0.0", zip_at("1.0.0"))]).await,
        ));
        install_from_link(&h, LINK).await;
        h.host.set_link_client(client_for(&base));
        h.host.check_updates(&h.activation, PLUGIN).await.unwrap();
        assert!(
            summary_of(&h, PLUGIN).update_available.is_some(),
            "A offers 1.0.1"
        );

        let preview = h
            .host
            .resolve_link(&h.activation, OTHER_LINK, "switch")
            .await
            .unwrap()
            .unwrap();
        h.host.install(&h.activation, &preview.preview_id).unwrap();
        for reopened in [false, true] {
            if reopened {
                h.host.retire();
            }
            let summary = summary_of(&h, PLUGIN);
            assert_eq!(link_url_of(&summary).as_deref(), Some(OTHER_LINK));
            assert_eq!(summary.update_available, None, "B does not offer A's 1.0.1");
            assert!(
                matches!(
                    summary.source,
                    PluginSource::Link {
                        last_checked_at: None,
                        ..
                    }
                ),
                "A's check does not stand for B"
            );
            let generation = h.host.lock().generation;
            assert_eq!(h.host.due_checks(generation, now_ms()).len(), 1, "B is due");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_update_started_from_one_source_is_refused_after_the_source_switched() {
        let h = harness();
        let base = serve(|base| {
            let mut routes = release_routes(base, "o", &[("race-v1.0.0", zip_at("1.0.0"))]);
            routes.extend(release_routes(
                base,
                "p",
                &[("race-v1.0.0", zip_at("1.0.0"))],
            ));
            routes
        })
        .await;
        h.host.set_link_client(client_for(&base));
        install_from_link(&h, LINK).await;
        let preview = h
            .host
            .resolve_link(&h.activation, OTHER_LINK, "switch")
            .await
            .unwrap()
            .unwrap();
        h.host.install(&h.activation, &preview.preview_id).unwrap();

        let path = h.fixture.dir.path().join("late.zip");
        std::fs::write(&path, zip_at("1.0.1")).unwrap();
        let resolved = Resolved {
            ticket: h.host.picker_ticket(&h.activation).unwrap(),
            release: ResolvedRelease {
                tag: "race-v1.0.1".to_owned(),
                version: "1.0.1".to_owned(),
                zip_url: String::new(),
                sha256_url: None,
            },
            link: links::parse(LINK).unwrap(),
            update_of: Some(PLUGIN.to_owned()),
            expected_source: Some(CANONICAL.to_owned()),
            token: CancellationToken::new(),
        };
        assert_eq!(
            h.host
                .link_preview(
                    resolved,
                    &path,
                    SigningMetadata {
                        signature: String::new(),
                        publisher_pem: None,
                    }
                )
                .unwrap_err()
                .code,
            "plugin-stale"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_cancelled_request_records_no_link_for_a_file_plugin() {
        let h = harness();
        install_zip_file(&h, "race.zip", &zip_at("1.0.0"));
        let path = h.fixture.dir.path().join("same.zip");
        std::fs::write(&path, zip_at("1.0.0")).unwrap();
        let token = CancellationToken::new();
        token.cancel();
        let resolved = Resolved {
            ticket: h.host.picker_ticket(&h.activation).unwrap(),
            release: ResolvedRelease {
                tag: "race-v1.0.0".to_owned(),
                version: "1.0.0".to_owned(),
                zip_url: String::new(),
                sha256_url: None,
            },
            link: links::parse(LINK).unwrap(),
            update_of: None,
            expected_source: None,
            token,
        };
        assert_eq!(
            h.host
                .link_preview(
                    resolved,
                    &path,
                    SigningMetadata {
                        signature: String::new(),
                        publisher_pem: None,
                    }
                )
                .unwrap(),
            None
        );
        assert_eq!(
            link_url_of(&summary_of(&h, PLUGIN)),
            None,
            "no link was recorded"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_source_switch_approval_names_both_sources_and_refusing_changes_nothing() {
        let h = harness();
        let base = serve(|base| {
            let mut routes = release_routes(base, "o", &[("race-v1.0.0", zip_at("1.0.0"))]);
            routes.extend(release_routes(
                base,
                "p",
                &[("race-v1.0.0", zip_at("1.0.0"))],
            ));
            routes
        })
        .await;
        h.host.set_link_client(client_for(&base));
        install_from_link(&h, LINK).await;
        let preview = h
            .host
            .resolve_link(&h.activation, OTHER_LINK, "switch")
            .await
            .unwrap()
            .unwrap();
        let ticket = h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .unwrap();
        assert!(
            ticket.preview.requires_approval,
            "a switch needs approval even at the same version"
        );
        let change = ticket.source_change();
        assert_eq!(
            change,
            Some(SourceChange {
                from: Some(CANONICAL.to_owned()),
                to: OTHER_LINK.to_owned(),
                record_only: true,
                checks_on: true,
            })
        );
        let text = approval_message(&ticket.preview, change.as_ref());
        assert!(
            text.contains(
                "Source change:\nFrom https://github.com/o/r#race\nTo https://github.com/p/r#race"
            ),
            "{text}"
        );
        assert_eq!(
            ticket.resolve_confirmation(false).err().unwrap().code,
            "plugin-approval-declined"
        );
        assert_eq!(
            link_url_of(&summary_of(&h, PLUGIN)).as_deref(),
            Some(CANONICAL),
            "a refused switch changes nothing"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_folder_or_zip_plugin_moving_to_a_link_names_the_folder_source() {
        let h = harness();
        install_zip_file(&h, "race.zip", &zip_at("1.0.0"));
        h.host.set_link_client(client_for(
            &github(vec![("race-v1.0.1", zip_at("1.0.1"))]).await,
        ));
        let preview = h
            .host
            .resolve_link(&h.activation, LINK, "moved")
            .await
            .unwrap()
            .unwrap();
        let ticket = h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .unwrap();
        let text = approval_message(&ticket.preview, ticket.source_change().as_ref());
        assert!(
            text.contains("From a folder or ZIP file\nTo https://github.com/o/r#race"),
            "{text}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_prerelease_installed_from_disk_is_offered_the_stable_release_after_it() {
        let h = harness();
        h.host.set_link_client(client_for(
            &github(vec![("race-v1.0.0", zip_at("1.0.0"))]).await,
        ));
        install_from_link(&h, LINK).await;
        install_zip_file(&h, "beta.zip", &zip_at("2.0.0-beta.1"));
        assert_eq!(
            link_url_of(&summary_of(&h, PLUGIN)).as_deref(),
            Some(CANONICAL),
            "a file update keeps the link"
        );

        h.host.set_link_client(client_for(
            &github(vec![
                ("race-v1.0.0", zip_at("1.0.0")),
                ("race-v2.0.0", zip_at("2.0.0")),
            ])
            .await,
        ));
        let summary = h.host.check_updates(&h.activation, PLUGIN).await.unwrap();
        assert_eq!(
            summary.update_available.map(|update| update.version),
            Some("2.0.0".to_owned())
        );
        h.host.retire();
        assert_eq!(
            summary_of(&h, PLUGIN)
                .update_available
                .map(|update| update.version),
            Some("2.0.0".to_owned()),
            "the offer survives a reopen"
        );
    }

    /// A GitHub stand-in: `o` listings wait on `gate` and then answer 404 (counting `stalled`); `q`
    /// requests are counted.
    async fn gated_and_counting(
        gate: Arc<tokio::sync::Notify>,
        stalled: Arc<AtomicUsize>,
        counted: Arc<AtomicUsize>,
    ) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
            let (gate, stalled, counted) = (
                Arc::clone(&gate),
                Arc::clone(&stalled),
                Arc::clone(&counted),
            );
            async move {
                if uri.path().starts_with("/repos/o/") {
                    stalled.fetch_add(1, Order::SeqCst);
                    gate.notified().await;
                } else if uri.path().starts_with("/repos/q/") {
                    counted.fetch_add(1, Order::SeqCst);
                }
                axum::http::StatusCode::NOT_FOUND
            }
        });
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        base
    }

    /// `alpha` (from `o`) sorts before `race` (from `q`), so a scheduled pass waits on `alpha` first.
    /// Returns the normal stand-in, which also serves `p`.
    async fn alpha_and_race_from_q(h: &Harness) -> String {
        let normal = serve(|base| {
            let mut routes = release_routes(
                base,
                "o",
                &[("race-v1.0.0", plugin_zip("com.example.alpha", "1.0.0"))],
            );
            routes.extend(release_routes(
                base,
                "q",
                &[("race-v1.0.0", zip_at("1.0.0"))],
            ));
            routes.extend(release_routes(
                base,
                "p",
                &[("race-v1.0.0", zip_at("1.0.0"))],
            ));
            routes
        })
        .await;
        h.host.set_link_client(client_for(&normal));
        install_from_link(h, LINK).await;
        install_from_link(h, "https://github.com/q/r#race").await;
        normal
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_queued_toggle_on_check_sends_nothing_once_the_opt_in_is_off() {
        let h = harness();
        alpha_and_race_from_q(&h).await;
        let counted = Arc::new(AtomicUsize::new(0));
        let base = gated_and_counting(
            Arc::new(tokio::sync::Notify::new()),
            Arc::new(AtomicUsize::new(0)),
            Arc::clone(&counted),
        )
        .await;
        h.host.set_link_client(client_for(&base));
        h.host
            .set_update_checks(&h.activation, PLUGIN, false)
            .unwrap();
        let ticket = h.host.picker_ticket(&h.activation).unwrap();
        assert!(!h.host.run_toggled_check(ticket, PLUGIN.to_owned()).await);
        assert_eq!(
            counted.load(Order::SeqCst),
            0,
            "no request for a plugin turned off"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_source_changed_while_a_scheduled_pass_waits_is_never_requested_at_the_old_repository(
    ) {
        let h = harness();
        let normal = alpha_and_race_from_q(&h).await;
        let (gate, stalled, counted) = (
            Arc::new(tokio::sync::Notify::new()),
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        );
        let gated = gated_and_counting(
            Arc::clone(&gate),
            Arc::clone(&stalled),
            Arc::clone(&counted),
        )
        .await;
        h.host.set_link_client(client_for(&gated));
        let generation = h.host.lock().generation;
        let host = Arc::clone(&h.host);
        let pass = tokio::spawn(async move { host.run_background_checks(generation).await });
        wait_until(|| stalled.load(Order::SeqCst) == 1).await;

        // While the pass waits on `alpha`, race moves from q to p.
        h.host.set_link_client(client_for(&normal));
        install_from_link(&h, OTHER_LINK).await;
        h.host.set_link_client(client_for(&gated));
        gate.notify_one();
        tokio::time::timeout(Duration::from_secs(5), pass)
            .await
            .expect("the pass ends")
            .unwrap();
        assert_eq!(
            counted.load(Order::SeqCst),
            0,
            "the old repository was never requested"
        );
        assert_eq!(
            link_url_of(&summary_of(&h, PLUGIN)).as_deref(),
            Some(OTHER_LINK)
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_automatic_result_cannot_record_after_opt_out_even_if_not_cancelled() {
        let h = harness();
        h.host.set_link_client(client_for(
            &github(vec![("race-v1.0.0", zip_at("1.0.0"))]).await,
        ));
        install_from_link(&h, LINK).await;
        let ticket = h.host.picker_ticket(&h.activation).unwrap();
        let target = h.host.link_target(ticket, PLUGIN).unwrap();
        h.host
            .set_update_checks(&h.activation, PLUGIN, false)
            .unwrap();
        let release = ResolvedRelease {
            tag: "race-v2.0.0".to_owned(),
            version: "2.0.0".to_owned(),
            zip_url: String::new(),
            sha256_url: None,
        };
        assert!(h
            .host
            .record_check(
                ticket,
                &target,
                Ok(release),
                0,
                &CancellationToken::new(),
                true
            )
            .unwrap()
            .is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn overlapping_automatic_checks_stop_when_checks_are_turned_off() {
        let h = harness();
        let normal = github(vec![("race-v1.0.0", zip_at("1.0.0"))]).await;
        h.host.set_link_client(client_for(&normal));
        install_from_link(&h, LINK).await;
        let (gate, stalled, counted) = (
            Arc::new(tokio::sync::Notify::new()),
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        );
        let gated = gated_and_counting(gate, Arc::clone(&stalled), counted).await;
        h.host.set_link_client(client_for(&gated));
        let generation = h.host.lock().generation;
        let host = Arc::clone(&h.host);
        let pass = tokio::spawn(async move { host.run_background_checks(generation).await });
        wait_until(|| stalled.load(Order::SeqCst) == 1).await;
        let host = Arc::clone(&h.host);
        let toggle =
            tokio::spawn(
                async move { host.run_toggled_check(generation, PLUGIN.to_owned()).await },
            );
        wait_until(|| stalled.load(Order::SeqCst) == 2).await;
        h.host
            .set_update_checks(&h.activation, PLUGIN, false)
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            pass.await.unwrap();
            assert!(!toggle.await.unwrap());
        })
        .await
        .expect("both checks stop without opening the gate");
        let summary = summary_of(&h, PLUGIN);
        assert!(matches!(
            summary.source,
            PluginSource::Link {
                last_checked_at: None,
                ..
            }
        ));
        assert!(summary.update_available.is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn overlapping_automatic_checks_stop_when_the_source_changes() {
        let h = harness();
        let normal = serve(|base| {
            let mut routes = release_routes(base, "o", &[("race-v1.0.0", zip_at("1.0.0"))]);
            routes.extend(release_routes(
                base,
                "p",
                &[("race-v1.0.0", zip_at("1.0.0"))],
            ));
            routes
        })
        .await;
        h.host.set_link_client(client_for(&normal));
        install_from_link(&h, LINK).await;
        let (gate, stalled, counted) = (
            Arc::new(tokio::sync::Notify::new()),
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        );
        let gated = gated_and_counting(gate, Arc::clone(&stalled), counted).await;
        h.host.set_link_client(client_for(&gated));
        let generation = h.host.lock().generation;
        let old_target = h.host.link_target(generation, PLUGIN).unwrap();
        let host = Arc::clone(&h.host);
        let pass = tokio::spawn(async move { host.run_background_checks(generation).await });
        wait_until(|| stalled.load(Order::SeqCst) == 1).await;
        let host = Arc::clone(&h.host);
        let toggle =
            tokio::spawn(
                async move { host.run_toggled_check(generation, PLUGIN.to_owned()).await },
            );
        wait_until(|| stalled.load(Order::SeqCst) == 2).await;
        h.host.set_link_client(client_for(&normal));
        install_from_link(&h, OTHER_LINK).await;
        h.host.set_link_client(client_for(&gated));
        tokio::time::timeout(Duration::from_secs(5), async {
            pass.await.unwrap();
            assert!(!toggle.await.unwrap());
        })
        .await
        .expect("both old-source checks stop without opening the gate");
        assert!(h
            .host
            .automatic_check(generation, &old_target)
            .await
            .unwrap()
            .is_none());
        assert_eq!(stalled.load(Order::SeqCst), 2);
        assert_eq!(
            link_url_of(&summary_of(&h, PLUGIN)).as_deref(),
            Some(OTHER_LINK)
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn turning_checks_off_stops_a_check_already_in_flight() {
        let h = harness();
        alpha_and_race_from_q(&h).await;
        let (gate, stalled, counted) = (
            Arc::new(tokio::sync::Notify::new()),
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicUsize::new(0)),
        );
        let gated = gated_and_counting(
            Arc::clone(&gate),
            Arc::clone(&stalled),
            Arc::clone(&counted),
        )
        .await;
        h.host.set_link_client(client_for(&gated));
        let generation = h.host.lock().generation;
        let host = Arc::clone(&h.host);
        let pass = tokio::spawn(async move { host.run_background_checks(generation).await });
        wait_until(|| stalled.load(Order::SeqCst) == 1).await;

        // Turning `alpha` off ends its waiting request without the gate opening. The pass then goes
        // on to `race`, which is still on.
        h.host
            .set_update_checks(&h.activation, "com.example.alpha", false)
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), pass)
            .await
            .expect("the pass ends without the gate")
            .unwrap();
        assert_eq!(
            counted.load(Order::SeqCst),
            1,
            "race, still on, was checked"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_same_version_release_with_different_code_is_a_replacement_not_a_record_change() {
        let h = harness();
        install_zip_file(&h, "race.zip", &zip_at("1.0.0"));
        let changed_main = PLUGIN_MAIN.replace("Inbox", "Changed");
        let base = serve(|base| {
            release_routes(
                base,
                "o",
                &[(
                    "race-v1.0.0",
                    plugin_zip_with_main(PLUGIN, "1.0.0", &changed_main),
                )],
            )
        })
        .await;
        h.host.set_link_client(client_for(&base));
        let preview = h
            .host
            .resolve_link(&h.activation, LINK, "req-replace")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(preview.source_change_only, None, "the tree differs");
        assert!(preview.requires_approval);
        let ticket = h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .unwrap();
        let text = approval_message(&ticket.preview, ticket.source_change().as_ref());
        assert!(
            text.contains(
                "This replaces the installed files with the release's files. Future updates will come from https://github.com/o/r#race."
            ),
            "{text}"
        );
        assert!(!text.contains("stay the same"), "{text}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_record_only_change_under_an_opted_out_link_does_not_promise_checks() {
        let h = harness();
        let base = serve(|base| {
            let mut routes = release_routes(
                base,
                "o",
                &[("race-v1.0.0", plugin_zip("com.example.alpha", "1.0.0"))],
            );
            routes.extend(release_routes(
                base,
                "p",
                &[("race-v1.0.0", plugin_zip("com.example.alpha", "1.0.0"))],
            ));
            routes
        })
        .await;
        h.host.set_link_client(client_for(&base));
        install_from_link(&h, LINK).await;
        h.host
            .set_update_checks(&h.activation, "com.example.alpha", false)
            .unwrap();
        let preview = h
            .host
            .resolve_link(&h.activation, OTHER_LINK, "req-off")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(preview.source_change_only, Some(true));
        let ticket = h
            .host
            .prepare_install(&h.activation, &preview.preview_id)
            .unwrap();
        let text = approval_message(&ticket.preview, ticket.source_change().as_ref());
        assert!(
            text.contains(
                "The installed files stay the same. Future updates will come from https://github.com/p/r#race, but update checks for this plugin stay off."
            ),
            "{text}"
        );
    }
}
