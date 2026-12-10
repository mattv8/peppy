#[path = "cache.rs"]
mod cache;
#[path = "feed.rs"]
mod feed;
#[path = "install.rs"]
pub mod install;
#[path = "installed.rs"]
pub mod installed;
#[path = "policy.rs"]
mod policy;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::UpdaterExt;

use crate::distribution::Distribution;
use crate::error::{BridgeError, BridgeResult};

use self::policy::{defer_is_active, parse_channel, strictly_newer, RetrySchedule, LATER_SECS};
pub(crate) use self::policy::{should_start_update_loops, STARTUP_DELAY_SECS};
use super::{
    types::{UpdateChannel, UpdatePhase, UpdateStatus, UNSUPPORTED_PACKAGE_KIND},
    STATE_EVENT,
};

const VISIBLE_HEARTBEAT_MAX_AGE: Duration = Duration::from_secs(90);
const IDLE_RESTART_DELAY: Duration = Duration::from_secs(5 * 60);

#[derive(Clone)]
pub struct UpdateManager(Arc<Mutex<Inner>>);

struct Inner {
    status: UpdateStatus,
    operation: Operation,
    activity: HashMap<String, Activity>,
    root: Option<PathBuf>,
    staged: Option<StagedUpdate>,
    installed: Option<String>,
    attempted_version: Option<String>,
    retry_schedule: RetrySchedule,
    last_progress_emit: Instant,
    persistence: Arc<Mutex<()>>,
    app: Option<AppHandle>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    Idle,
    Checking,
    Installing,
}

#[derive(Clone, Copy)]
struct Activity {
    heartbeat: Instant,
    input: Instant,
}

struct WebviewFact {
    label: String,
    visible: bool,
}

#[derive(Clone)]
pub struct StagedUpdate {
    pub update: tauri_plugin_updater::Update,
    pub path: PathBuf,
}

impl StagedUpdate {
    /// Reads and verifies the payload. It takes no updater lock and removes nothing; failure
    /// handling lives in `UpdateManager::verify_staged`.
    pub fn verified_bytes(&self) -> BridgeResult<Vec<u8>> {
        let metadata = std::fs::metadata(&self.path)
            .map_err(|_| BridgeError::new("update-cache", "Update payload is unavailable."))?;
        if metadata.len() > cache::MAX_PAYLOAD_BYTES {
            return Err(BridgeError::new(
                "update-payload",
                "Update payload exceeds the size limit.",
            ));
        }
        let bytes = std::fs::read(&self.path)
            .map_err(|_| BridgeError::new("update-cache", "Could not read update payload."))?;
        self.update.verify(&bytes).map_err(|_| {
            BridgeError::new("update-signature", "Cached update verification failed.")
        })?;
        Ok(bytes)
    }
}

impl UpdateManager {
    pub fn new(current_version: String) -> Self {
        let channel = parse_channel(option_env!("PEPPY_UPDATE_CHANNEL"));
        let key_present =
            option_env!("PEPPY_UPDATE_PUBLIC_KEY").is_some_and(|key| !key.trim().is_empty());
        let status = if Distribution::detect() == Distribution::AppStore
            || channel == UpdateChannel::Disabled
            || !key_present
        {
            UpdateStatus::disabled(current_version)
        } else {
            UpdateStatus::idle(current_version, channel)
        };
        Self(Arc::new(Mutex::new(Inner {
            status,
            operation: Operation::Idle,
            activity: HashMap::new(),
            root: None,
            staged: None,
            installed: None,
            attempted_version: None,
            retry_schedule: RetrySchedule::new(),
            last_progress_emit: Instant::now(),
            persistence: Arc::new(Mutex::new(())),
            app: None,
        })))
    }

    pub fn initialize(&self, app: &AppHandle, root: &Path) -> BridgeResult<()> {
        if self.status().distribution == Distribution::AppStore {
            return Ok(());
        }
        let (mut settings, settings_error) = match cache::load_settings(root) {
            Ok(settings) => (settings, false),
            Err(_) => (
                cache::Settings {
                    automatic: false,
                    deferred_until: None,
                    attempted_version: None,
                },
                true,
            ),
        };
        let current_version = app.package_info().version.to_string();
        let channel = self.status().channel;
        let cached = cache::load_cached(root).ok().flatten();
        if settings.attempted_version.as_deref() == Some(current_version.as_str()) {
            settings.attempted_version = None;
            let _ = cache::save_settings(root, &settings);
        }

        {
            let mut inner = self.0.lock().map_err(|_| BridgeError::host_state())?;
            inner.root = Some(root.to_path_buf());
            inner.app = Some(app.clone());
            inner.status.current_version = current_version.clone();
            if channel != UpdateChannel::Disabled {
                inner.status.automatic = settings.automatic;
                inner.status.deferred_until = settings
                    .deferred_until
                    .clone()
                    .filter(|value| defer_is_active(value));
            }
            inner.attempted_version = settings.attempted_version.clone();
            if settings_error {
                inner.status.phase = UpdatePhase::Error;
                inner.status.message =
                    Some("Update settings are invalid; automatic updates are disabled.".into());
            }
        }

        let Some((cached, path)) = cached else {
            return Ok(());
        };
        let status = self.status();
        if cached.channel != channel.as_str()
            || cached.package_kind != status.package_kind
            || !strictly_newer(&current_version, &cached.version, channel)
        {
            let _ = cache::remove_cached(root);
            return Ok(());
        }

        let key = option_env!("PEPPY_UPDATE_PUBLIC_KEY").unwrap_or_default();
        let restored = app
            .updater_builder()
            .pubkey(key)
            .target(match qualified_target(&status.package_kind) {
                Ok(target) => target,
                Err(_) => {
                    let _ = cache::remove_cached(root);
                    return Ok(());
                }
            })
            .build()
            .and_then(|updater| updater.restore_update(cached.manifest));
        let Ok(restored) = restored else {
            let _ = cache::remove_cached(root);
            return Ok(());
        };
        let Some(update) = restored else {
            let _ = cache::remove_cached(root);
            return Ok(());
        };
        if update.version != cached.version
            || (StagedUpdate {
                update: update.clone(),
                path: path.clone(),
            })
            .verified_bytes()
            .is_err()
        {
            let _ = cache::remove_cached(root);
            return Ok(());
        }
        let mut inner = self.0.lock().map_err(|_| BridgeError::host_state())?;
        inner.staged = Some(StagedUpdate {
            update: update.clone(),
            path,
        });
        inner.status.phase = UpdatePhase::Ready;
        inner.status.available_version = Some(update.version.clone());
        inner.status.release_notes_url = Some(release_notes(&update.version));
        inner.status.progress_percent = Some(100);
        inner.status.can_restart = true;
        inner.status.message = Some("Update downloaded and verified; restart when ready.".into());
        Ok(())
    }

    pub fn status(&self) -> UpdateStatus {
        let mut inner = self.0.lock().expect("update state poisoned");
        if !defer_is_active_option(inner.status.deferred_until.as_deref()) {
            inner.status.deferred_until = None;
            if inner.status.phase == UpdatePhase::Deferred {
                restore_available_phase(&mut inner);
            }
        }
        inner.status.clone()
    }

    pub fn set_automatic(&self, enabled: bool) -> BridgeResult<UpdateStatus> {
        if self.status().distribution == Distribution::AppStore {
            return Ok(self.status());
        }
        self.persist_preference(
            |settings| settings.automatic = enabled,
            |inner| {
                if inner.status.channel != UpdateChannel::Disabled {
                    inner.status.automatic = enabled;
                }
            },
        )
    }

    pub fn defer(&self) -> BridgeResult<UpdateStatus> {
        let inner = self.0.lock().map_err(|_| BridgeError::host_state())?;
        let has_update = inner.staged.is_some() || inner.installed.is_some();
        drop(inner);
        if !has_update {
            return Ok(self.status());
        }
        let deferred_until = timestamp_after(Duration::from_secs(LATER_SECS));
        self.persist_preference(
            |settings| settings.deferred_until = Some(deferred_until.clone()),
            |inner| {
                inner.status.phase = UpdatePhase::Deferred;
                inner.status.deferred_until = Some(deferred_until.clone());
                inner.status.can_restart = true;
            },
        )
    }

    pub fn report_activity(&self, label: &str, active: bool) {
        let mut inner = self.0.lock().expect("update state poisoned");
        let now = Instant::now();
        let activity = inner.activity.entry(label.into()).or_insert(Activity {
            heartbeat: now,
            input: now,
        });
        activity.heartbeat = now;
        if active {
            activity.input = now;
        }
    }

    pub async fn check(&self, app: &AppHandle) -> BridgeResult<UpdateStatus> {
        self.check_with_mode(app, false).await
    }

    pub async fn check_automatic(&self, app: &AppHandle) -> BridgeResult<UpdateStatus> {
        self.check_with_mode(app, true).await
    }

    async fn check_with_mode(
        &self,
        app: &AppHandle,
        automatic: bool,
    ) -> BridgeResult<UpdateStatus> {
        let (channel, root, current_version) = {
            let mut inner = self.0.lock().map_err(|_| BridgeError::host_state())?;
            if inner.installed.is_some()
                || inner.status.channel == UpdateChannel::Disabled
                || !begin_check(&mut inner)
            {
                return Ok(inner.status.clone());
            }
            (
                inner.status.channel,
                inner.root.clone(),
                inner.status.current_version.clone(),
            )
        };
        self.emit(app);
        let result = self
            .check_and_stage(app, channel, root, &current_version, automatic)
            .await;
        self.finish_check(result, app)
    }

    async fn check_and_stage(
        &self,
        app: &AppHandle,
        channel: UpdateChannel,
        root: Option<PathBuf>,
        current_version: &str,
        automatic: bool,
    ) -> BridgeResult<Option<StagedUpdate>> {
        let target = qualified_target(&self.status().package_kind)?;
        let manifest = feed::manifest(channel).await?;
        let key = option_env!("PEPPY_UPDATE_PUBLIC_KEY").unwrap_or_default();
        let update = app
            .updater_builder()
            .pubkey(key)
            .target(target)
            .timeout(Duration::from_secs(30))
            .build()
            .and_then(|updater| updater.restore_update(manifest))
            .map_err(|_| {
                BridgeError::new("update-feed", "Update manifest could not be verified.")
            })?;
        let Some(update) = update else {
            return Ok(None);
        };
        if !strictly_newer(current_version, &update.version, channel)
            || (automatic && suppresses_attempt(&self.attempted_version(), &update.version))
            || self
                .staged()
                .is_some_and(|staged| staged.update.version == update.version)
        {
            return Ok(None);
        }
        let root = root
            .ok_or_else(|| BridgeError::new("update-cache", "Update cache is not initialized."))?;
        if self.installed_pending().is_some() {
            return Ok(None);
        }
        self.set_downloading(app)?;
        let manager = self.clone();
        let handle = app.clone();
        let verified_path = feed::download_payload(&update, &root, move |received, total| {
            manager.update_progress(&handle, received, total);
        })
        .await?;
        let cached = cache::CachedUpdate {
            version: update.version.clone(),
            channel: channel.as_str().into(),
            package_kind: self.status().package_kind,
            manifest: update.raw_json.clone(),
            payload: String::new(),
        };
        let persistence = self
            .0
            .lock()
            .map_err(|_| BridgeError::host_state())?
            .persistence
            .clone();
        let _guard = persistence.lock().map_err(|_| BridgeError::host_state())?;
        let path = cache::commit_cached(&root, &cached, &verified_path)?;
        Ok(Some(StagedUpdate { update, path }))
    }

    fn finish_check(
        &self,
        result: BridgeResult<Option<StagedUpdate>>,
        app: &AppHandle,
    ) -> BridgeResult<UpdateStatus> {
        let mut inner = self.0.lock().map_err(|_| BridgeError::host_state())?;
        inner.operation = Operation::Idle;
        if inner.installed.is_some() {
            restore_available_phase(&mut inner);
            inner.status.progress_percent = None;
            let remove_cached = matches!(&result, Ok(Some(_)))
                .then(|| inner.root.clone())
                .flatten();
            let status = inner.status.clone();
            drop(inner);
            if let Some(root) = remove_cached {
                let _ = cache::remove_cached(&root);
            }
            self.emit(app);
            return Ok(status);
        }
        inner.status.last_checked_at = Some(timestamp_now());
        match result {
            Ok(Some(staged)) => {
                let version = staged.update.version.clone();
                inner.staged = Some(staged);
                inner.status.phase = UpdatePhase::Ready;
                inner.status.available_version = Some(version.clone());
                inner.status.release_notes_url = Some(release_notes(&version));
                inner.status.progress_percent = Some(100);
                inner.status.can_restart = true;
                inner.status.message =
                    Some("Update downloaded and verified; restart when ready.".into());
                inner.retry_schedule.record_success();
            }
            Ok(None) => {
                if inner.staged.is_none() {
                    inner.status.reset_to_idle();
                } else {
                    restore_available_phase(&mut inner);
                }
                inner.retry_schedule.record_success();
            }
            Err(error) => {
                mark_check_failure(&mut inner);
                drop(inner);
                self.emit(app);
                return Err(error);
            }
        }
        let status = inner.status.clone();
        drop(inner);
        self.emit(app);
        Ok(status)
    }

    pub fn staged(&self) -> Option<StagedUpdate> {
        self.0.lock().ok()?.staged.clone()
    }

    /// Verifies the staged payload before an install. On failure it retires only this exact
    /// stage; disk cleanup runs after the state mutex is released, under the persistence guard.
    pub fn verify_staged(&self, stage: &StagedUpdate) -> BridgeResult<Vec<u8>> {
        let result = stage.verified_bytes();
        if result.is_err() {
            self.retire_stage(stage);
        }
        result
    }

    fn retire_stage(&self, stage: &StagedUpdate) {
        let Some(persistence) = self.0.lock().ok().map(|inner| inner.persistence.clone()) else {
            return;
        };
        let Ok(_persistence) = persistence.lock() else {
            return;
        };
        let (root, app) = {
            let Ok(mut inner) = self.0.lock() else {
                return;
            };
            if !inner
                .staged
                .as_ref()
                .is_some_and(|staged| staged.path == stage.path)
            {
                return;
            }
            inner.staged = None;
            inner.status.phase = UpdatePhase::Error;
            inner.status.can_restart = false;
            inner.status.available_version = None;
            inner.status.release_notes_url = None;
            inner.status.progress_percent = None;
            inner.status.message =
                Some("Update verification failed; check for updates to download it again.".into());
            (inner.root.clone(), inner.app.clone())
        };
        if let Some(root) = root {
            let _ = cache::remove_staged_path(&root, &stage.path);
        }
        if let Some(app) = app {
            self.emit(&app);
        }
    }
    pub fn installed_pending(&self) -> Option<String> {
        self.0.lock().ok()?.installed.clone()
    }
    pub fn automatic(&self) -> bool {
        self.status().automatic
    }
    pub fn check_due(&self) -> bool {
        self.automatic()
            && self
                .0
                .lock()
                .map(|inner| inner.operation == Operation::Idle && inner.installed.is_none())
                .unwrap_or(false)
    }
    pub fn next_check_delay(&self) -> Duration {
        self.0
            .lock()
            .map(|inner| inner.retry_schedule.next_delay())
            .unwrap_or(Duration::from_secs(policy::CHECK_INTERVAL_SECS))
    }

    pub fn should_auto_restart(&self, app: &AppHandle) -> bool {
        self.restart_eligible_with_webviews(
            || webview_facts(app),
            |inner| {
                inner.staged.is_some()
                    && inner.status.automatic
                    && inner.operation == Operation::Idle
                    && !defer_is_active_option(inner.status.deferred_until.as_deref())
                    && inner.attempted_version.as_deref()
                        != inner.status.available_version.as_deref()
            },
        )
    }

    #[cfg(any(target_os = "macos", test))]
    pub fn should_auto_restart_installed(&self, app: &AppHandle) -> bool {
        self.restart_eligible_with_webviews(|| webview_facts(app), installed_restart_eligible)
    }

    #[cfg(any(target_os = "macos", test))]
    pub fn activation_should_restart(&self, version: &str) -> bool {
        self.0
            .lock()
            .map(|inner| {
                inner.operation != Operation::Installing
                    && !defer_is_active_option(inner.status.deferred_until.as_deref())
                    && !suppresses_attempt(&inner.attempted_version, version)
            })
            .unwrap_or(false)
    }

    #[cfg(any(target_os = "macos", test))]
    pub fn note_installed(&self, version: &str) -> bool {
        let version = version.trim();
        if version.is_empty() {
            return false;
        }
        let root = {
            let inner = match self.0.lock() {
                Ok(inner) => inner,
                Err(_) => return false,
            };
            if inner.operation == Operation::Installing
                || (matches!(
                    inner.status.phase,
                    UpdatePhase::Installed | UpdatePhase::Deferred
                ) && inner.installed.as_deref() == Some(version))
            {
                return false;
            }
            inner.root.clone()
        };
        if let Some(root) = root {
            let _ = cache::remove_cached(&root);
        }
        let Ok(mut inner) = self.0.lock() else {
            return false;
        };
        if inner.operation == Operation::Installing {
            return false;
        }
        inner.staged = None;
        inner.installed = Some(version.into());
        inner.status.phase = UpdatePhase::Installed;
        inner.status.available_version = Some(version.into());
        inner.status.progress_percent = None;
        inner.status.message = Some(format!(
            "Version {version} is installed. Restart Peppy to use it."
        ));
        inner.status.release_notes_url =
            (inner.status.channel != UpdateChannel::Disabled).then(|| release_notes(version));
        inner.status.can_restart = true;
        true
    }

    #[cfg(target_os = "linux")]
    pub fn should_restart_external(&self, app: &AppHandle, installed_version: &str) -> bool {
        self.restart_eligible_with_webviews(
            || webview_facts(app),
            |inner| external_restart_eligible(inner, installed_version),
        )
    }

    pub fn set_installing(&self, expected_version: &str) -> BridgeResult<()> {
        let (_root, _version) = {
            let mut inner = self.0.lock().map_err(|_| BridgeError::host_state())?;
            let version = inner
                .staged
                .as_ref()
                .ok_or_else(|| {
                    BridgeError::new("update-not-ready", "No verified update is ready.")
                })?
                .update
                .version
                .clone();
            if version != expected_version {
                return Err(BridgeError::new(
                    "update-not-ready",
                    "The verified update changed; try restarting it again.",
                ));
            }
            if inner.operation != Operation::Idle {
                return Err(BridgeError::new(
                    "update-busy",
                    "An update operation is already in progress.",
                ));
            }
            let root = inner.root.clone().ok_or_else(|| {
                BridgeError::new("update-cache", "Update cache is not initialized.")
            })?;
            inner.operation = Operation::Installing;
            (root, version)
        };
        let mut inner = self.0.lock().map_err(|_| BridgeError::host_state())?;
        if inner.operation != Operation::Installing {
            return Err(BridgeError::new(
                "update-busy",
                "An update operation is already in progress.",
            ));
        }
        inner.status.phase = UpdatePhase::Installing;
        inner.status.message = Some("Installing verified update…".into());
        Ok(())
    }

    pub fn set_restarting_installed(&self, expected_version: &str) -> BridgeResult<()> {
        let mut inner = self.0.lock().map_err(|_| BridgeError::host_state())?;
        if inner.operation != Operation::Idle
            || inner.installed.as_deref() != Some(expected_version)
        {
            return Err(BridgeError::new(
                "update-busy",
                "The installed update is no longer ready to restart.",
            ));
        }
        inner.operation = Operation::Installing;
        inner.status.phase = UpdatePhase::Installing;
        inner.status.message = Some("Restarting installed update…".into());
        Ok(())
    }

    /// Record only the irreversible installer attempt. Preparation, drain and
    /// authorization failures leave the verified payload available on relaunch.
    pub fn record_install_attempt(&self, expected_version: &str) -> BridgeResult<()> {
        let persistence = self
            .0
            .lock()
            .map_err(|_| BridgeError::host_state())?
            .persistence
            .clone();
        let _persistence = persistence.lock().map_err(|_| BridgeError::host_state())?;
        let (root, settings) = {
            let inner = self.0.lock().map_err(|_| BridgeError::host_state())?;
            let staged = inner.staged.as_ref().ok_or_else(|| {
                BridgeError::new("update-not-ready", "No verified update is ready.")
            })?;
            if inner.operation != Operation::Installing || staged.update.version != expected_version
            {
                return Err(BridgeError::new(
                    "update-busy",
                    "The update install is no longer current.",
                ));
            }
            let root = inner.root.clone().ok_or_else(|| {
                BridgeError::new("update-cache", "Update cache is not initialized.")
            })?;
            (
                root,
                cache::Settings {
                    automatic: inner.status.automatic,
                    deferred_until: inner.status.deferred_until.clone(),
                    attempted_version: Some(expected_version.into()),
                },
            )
        };
        cache::save_settings(&root, &settings)?;
        let mut inner = self.0.lock().map_err(|_| BridgeError::host_state())?;
        if inner.operation != Operation::Installing
            || inner
                .staged
                .as_ref()
                .map(|staged| staged.update.version.as_str())
                != Some(expected_version)
        {
            return Err(BridgeError::new(
                "update-busy",
                "The update install is no longer current.",
            ));
        }
        inner.attempted_version = settings.attempted_version;
        Ok(())
    }

    pub fn set_authorization_required(&self) {
        if let Ok(mut inner) = self.0.lock() {
            // A Polkit denial is terminal for this installer attempt. Keep the
            // verified payload ready for an explicit retry, but release the
            // lease so the user is not permanently blocked behind Installing.
            inner.operation = Operation::Idle;
            inner.status.phase = UpdatePhase::AuthorizationRequired;
            inner.status.can_restart = inner.staged.is_some();
            inner.status.message =
                Some("This system-package update requires PackageKit authorization.".into());
        }
    }

    pub fn finish_external_update(&self, installed_version: &str) -> BridgeResult<()> {
        let (root, persistence) = {
            let inner = self.0.lock().map_err(|_| BridgeError::host_state())?;
            (inner.root.clone(), inner.persistence.clone())
        };
        let _persistence = persistence.lock().map_err(|_| BridgeError::host_state())?;
        let settings = {
            let inner = self.0.lock().map_err(|_| BridgeError::host_state())?;
            cache::Settings {
                automatic: inner.status.automatic,
                deferred_until: inner.status.deferred_until.clone(),
                attempted_version: Some(installed_version.into()),
            }
        };
        if let Some(root) = root {
            cache::save_settings(&root, &settings)?;
            cache::remove_cached(&root)?;
        }
        let mut inner = self.0.lock().map_err(|_| BridgeError::host_state())?;
        inner.staged = None;
        inner.installed = None;
        inner.operation = Operation::Idle;
        inner.attempted_version = Some(installed_version.into());
        inner.status.reset_to_idle();
        Ok(())
    }

    pub fn install_failed(&self, message: &str) {
        if let Ok(mut inner) = self.0.lock() {
            inner.operation = Operation::Idle;
            if inner.installed.is_some() {
                restore_available_phase(&mut inner);
            } else {
                inner.status.phase = UpdatePhase::Error;
            }
            inner.status.message = Some(message.into());
            inner.status.can_restart = inner.staged.is_some() || inner.installed.is_some();
        }
    }

    pub fn set_installing_message(&self, message: &str) {
        if let Ok(mut inner) = self.0.lock() {
            if inner.operation == Operation::Installing {
                inner.status.phase = UpdatePhase::Installing;
                inner.status.message = Some(message.into());
            }
        }
    }

    pub(crate) fn emit(&self, app: &AppHandle) {
        let _ = app.emit(STATE_EVENT, ());
    }

    fn restart_eligible_with_webviews(
        &self,
        collect_webview_facts: impl FnOnce() -> Vec<WebviewFact>,
        eligible: impl FnOnce(&Inner) -> bool,
    ) -> bool {
        // Window queries may wait for the UI thread, which also reports activity through this lock.
        let webview_facts = collect_webview_facts();
        let mut inner = self.0.lock().expect("update state poisoned");
        inner
            .activity
            .retain(|label, _| webview_facts.iter().any(|fact| fact.label == *label));
        let now = Instant::now();
        eligible(&inner) && !webviews_block_restart(&inner.activity, &webview_facts, now)
    }

    fn set_downloading(&self, app: &AppHandle) -> BridgeResult<()> {
        let mut inner = self.0.lock().map_err(|_| BridgeError::host_state())?;
        if inner.installed.is_some() {
            return Ok(());
        }
        inner.status.phase = UpdatePhase::Downloading;
        inner.status.progress_percent = None;
        drop(inner);
        self.emit(app);
        Ok(())
    }

    fn update_progress(&self, app: &AppHandle, received: u64, total: Option<u64>) {
        let mut should_emit = false;
        if let Ok(mut inner) = self.0.lock() {
            if inner.installed.is_some() {
                return;
            }
            let progress = total
                .filter(|total| *total > 0)
                .map(|total| ((received.saturating_mul(100) / total).min(100)) as u8);
            should_emit = progress != inner.status.progress_percent
                || (progress.is_none()
                    && inner.last_progress_emit.elapsed() >= Duration::from_secs(1));
            inner.status.progress_percent = progress;
            if should_emit {
                inner.last_progress_emit = Instant::now();
            }
        }
        if should_emit {
            self.emit(app);
        }
    }

    fn attempted_version(&self) -> Option<String> {
        self.0.lock().ok()?.attempted_version.clone()
    }

    pub fn clear_attempted(&self) -> BridgeResult<()> {
        self.persist_preference(
            |settings| settings.attempted_version = None,
            |inner| inner.attempted_version = None,
        )
        .map(|_| ())
    }

    fn persist_preference(
        &self,
        mutate_settings: impl FnOnce(&mut cache::Settings),
        commit: impl FnOnce(&mut Inner),
    ) -> BridgeResult<UpdateStatus> {
        let persistence = self
            .0
            .lock()
            .map_err(|_| BridgeError::host_state())?
            .persistence
            .clone();
        let _persistence = persistence.lock().map_err(|_| BridgeError::host_state())?;
        let (root, mut settings) = {
            let inner = self.0.lock().map_err(|_| BridgeError::host_state())?;
            let root = inner.root.clone().ok_or_else(|| {
                BridgeError::new("update-cache", "Update cache is not initialized.")
            })?;
            (
                root,
                cache::Settings {
                    automatic: inner.status.automatic,
                    deferred_until: inner.status.deferred_until.clone(),
                    attempted_version: inner.attempted_version.clone(),
                },
            )
        };
        mutate_settings(&mut settings);
        cache::save_settings(&root, &settings)?;
        let mut inner = self.0.lock().map_err(|_| BridgeError::host_state())?;
        commit(&mut inner);
        Ok(inner.status.clone())
    }
}

fn webviews_block_restart(
    activity: &HashMap<String, Activity>,
    webviews: &[WebviewFact],
    now: Instant,
) -> bool {
    webviews.iter().any(|webview| {
        activity
            .get(&webview.label)
            .map(|activity| {
                now.duration_since(activity.input) < IDLE_RESTART_DELAY
                    || (webview.visible
                        && now.duration_since(activity.heartbeat) > VISIBLE_HEARTBEAT_MAX_AGE)
            })
            .unwrap_or(webview.visible)
    })
}

fn webview_facts(app: &AppHandle) -> Vec<WebviewFact> {
    let webviews = app.webview_windows();
    webviews
        .into_iter()
        .map(|(label, window)| WebviewFact {
            label,
            visible: window.is_visible().unwrap_or(true),
        })
        .collect()
}

fn begin_check(inner: &mut Inner) -> bool {
    if inner.operation != Operation::Idle {
        return false;
    }
    inner.operation = Operation::Checking;
    inner.status.phase = UpdatePhase::Checking;
    inner.status.message = None;
    true
}

fn mark_check_failure(inner: &mut Inner) {
    inner.operation = Operation::Idle;
    if inner.staged.is_none() {
        inner.status.phase = UpdatePhase::Error;
        inner.status.message = Some("Could not check for updates. Try again later.".into());
    }
    if inner.staged.is_some() {
        restore_available_phase(inner);
    }
    inner.retry_schedule.record_failure();
}

fn restore_available_phase(inner: &mut Inner) {
    inner.status.phase = if defer_is_active_option(inner.status.deferred_until.as_deref()) {
        UpdatePhase::Deferred
    } else if inner.installed.is_some() {
        UpdatePhase::Installed
    } else {
        UpdatePhase::Ready
    };
}

fn suppresses_attempt(attempted_version: &Option<String>, candidate_version: &str) -> bool {
    attempted_version.as_deref() == Some(candidate_version)
}

#[cfg(any(target_os = "macos", test))]
fn installed_restart_eligible(inner: &Inner) -> bool {
    inner.installed.as_deref().is_some_and(|version| {
        inner.status.automatic
            && inner.operation == Operation::Idle
            && !defer_is_active_option(inner.status.deferred_until.as_deref())
            && !suppresses_attempt(&inner.attempted_version, version)
    })
}

#[cfg(any(target_os = "linux", test))]
fn external_restart_eligible(inner: &Inner, installed_version: &str) -> bool {
    inner.status.automatic
        && inner.operation == Operation::Idle
        && !defer_is_active_option(inner.status.deferred_until.as_deref())
        && strictly_newer(
            &inner.status.current_version,
            installed_version,
            inner.status.channel,
        )
        && !suppresses_attempt(&inner.attempted_version, installed_version)
}

fn defer_is_active_option(value: Option<&str>) -> bool {
    value.is_some_and(defer_is_active)
}
fn release_notes(version: &str) -> String {
    format!("https://github.com/mattv8/peppy/releases/tag/v{version}")
}
fn qualified_target(package_kind: &str) -> BridgeResult<String> {
    if package_kind == UNSUPPORTED_PACKAGE_KIND {
        return Err(BridgeError::new(
            "update-target",
            "This update target is unsupported.",
        ));
    }
    let base = tauri_plugin_updater::target()
        .ok_or_else(|| BridgeError::new("update-target", "This update target is unsupported."))?;
    Ok(format!("{base}-{package_kind}"))
}
fn timestamp_now() -> String {
    unix_timestamp(SystemTime::now())
}
fn timestamp_after(delay: Duration) -> String {
    unix_timestamp(SystemTime::now() + delay)
}
fn unix_timestamp(time: SystemTime) -> String {
    time::OffsetDateTime::from_unix_timestamp(
        time.duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs() as i64)
            .unwrap_or_default(),
    )
    .ok()
    .and_then(|time| {
        time.format(&time::format_description::well_known::Rfc3339)
            .ok()
    })
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use ed25519_dalek::Signer as _;

    #[test]
    fn unsupported_package_cannot_select_an_update_target() {
        assert!(qualified_target("unsupported").is_err());
    }

    fn state() -> Inner {
        Inner {
            status: UpdateStatus::idle("1.0.0".into(), UpdateChannel::Stable),
            operation: Operation::Idle,
            activity: HashMap::new(),
            root: None,
            staged: None,
            installed: None,
            attempted_version: None,
            retry_schedule: RetrySchedule::new(),
            last_progress_emit: Instant::now(),
            persistence: Arc::new(Mutex::new(())),
            app: None,
        }
    }

    fn fact(label: &str, visible: bool) -> WebviewFact {
        WebviewFact {
            label: label.into(),
            visible,
        }
    }

    #[test]
    fn unknown_visible_webview_blocks_an_automatic_restart() {
        assert!(webviews_block_restart(
            &HashMap::new(),
            &[fact("main", true)],
            Instant::now(),
        ));
    }

    #[test]
    fn stale_or_recent_visible_webview_blocks_but_hidden_webview_does_not() {
        let now = Instant::now();
        let stale = Activity {
            heartbeat: now - VISIBLE_HEARTBEAT_MAX_AGE - Duration::from_secs(1),
            input: now - IDLE_RESTART_DELAY - Duration::from_secs(1),
        };
        let recent = Activity {
            heartbeat: now,
            input: now - Duration::from_secs(1),
        };
        assert!(webviews_block_restart(
            &HashMap::from([("main".into(), stale)]),
            &[fact("main", true)],
            now,
        ));
        assert!(webviews_block_restart(
            &HashMap::from([("main".into(), recent)]),
            &[fact("main", true)],
            now,
        ));
        assert!(webviews_block_restart(
            &HashMap::from([("main".into(), recent)]),
            &[fact("main", false)],
            now,
        ));
    }

    #[test]
    fn restart_eligibility_collects_webview_facts_before_locking_and_cleans_activity() {
        let manager = UpdateManager(Arc::new(Mutex::new(state())));
        manager.0.lock().unwrap().activity.insert(
            "stale".into(),
            Activity {
                heartbeat: Instant::now(),
                input: Instant::now(),
            },
        );
        let reporter = manager.clone();

        let restart_eligible = manager.restart_eligible_with_webviews(
            move || {
                // Check first so a lock-order regression fails instead of hanging in report_activity.
                assert!(
                    reporter.0.try_lock().is_ok(),
                    "webview fact collection must not hold the updater mutex"
                );
                reporter.report_activity("main", true);
                vec![fact("main", false)]
            },
            |_| true,
        );

        assert!(!restart_eligible);
        let inner = manager.0.lock().unwrap();
        assert!(!inner.activity.contains_key("stale"));
        assert!(inner.activity.contains_key("main"));
    }

    #[test]
    fn release_notes_are_version_bound() {
        assert_eq!(
            release_notes("1.2.3-staging.1"),
            "https://github.com/mattv8/peppy/releases/tag/v1.2.3-staging.1"
        );
    }

    #[test]
    fn network_check_failure_releases_operation_and_records_error() {
        let mut inner = state();
        let jitter = inner.retry_schedule.next_delay() - Duration::from_secs(6 * 60 * 60);
        assert!(begin_check(&mut inner));
        mark_check_failure(&mut inner);
        assert_eq!(inner.operation, Operation::Idle);
        assert_eq!(inner.status.phase, UpdatePhase::Error);
        assert_eq!(
            inner.status.message.as_deref(),
            Some("Could not check for updates. Try again later.")
        );
        assert_eq!(
            inner.retry_schedule.next_delay(),
            Duration::from_secs(15 * 60) + jitter
        );
    }

    #[test]
    fn operation_admission_is_exclusive_across_check_and_install() {
        let mut inner = state();
        assert!(begin_check(&mut inner));
        assert!(!begin_check(&mut inner));
        assert_ne!(inner.operation, Operation::Idle);
        mark_check_failure(&mut inner);
        assert_eq!(inner.operation, Operation::Idle);
    }

    #[test]
    fn failed_attempt_suppresses_only_the_same_target_version() {
        let attempted = Some("1.0.1".into());
        assert!(suppresses_attempt(&attempted, "1.0.1"));
        assert!(!suppresses_attempt(&attempted, "1.0.2"));
        assert!(!suppresses_attempt(&None, "1.0.1"));
    }

    #[test]
    fn external_restart_requires_a_new_unattempted_version_without_a_staged_payload() {
        let mut inner = state();
        assert!(external_restart_eligible(&inner, "1.0.1"));
        inner.attempted_version = Some("1.0.1".into());
        assert!(!external_restart_eligible(&inner, "1.0.1"));
        assert!(!external_restart_eligible(&inner, "1.0.0"));
    }

    #[test]
    fn installed_state_supersedes_staged_updates_and_blocks_checks() {
        let manager = UpdateManager(Arc::new(Mutex::new(state())));
        assert!(manager.note_installed("1.0.1"));
        let status = manager.status();
        assert_eq!(status.phase, UpdatePhase::Installed);
        assert_eq!(status.available_version.as_deref(), Some("1.0.1"));
        assert!(status.can_restart);
        assert!(!manager.check_due());
        assert!(!manager.note_installed("1.0.1"));
    }

    #[test]
    fn installed_check_completion_restores_installed_phase() {
        let mut inner = state();
        inner.installed = Some("1.0.1".into());
        inner.status.phase = UpdatePhase::Downloading;
        inner.status.progress_percent = Some(50);
        restore_available_phase(&mut inner);
        assert_eq!(inner.status.phase, UpdatePhase::Installed);
        // NOTE(PD-04): restore_available_phase currently leaves progress stale.
    }

    #[test]
    fn installed_restart_eligibility_requires_idle_automatic_unattempted_state() {
        let mut inner = state();
        inner.installed = Some("0.9.0".into());
        assert!(installed_restart_eligible(&inner));
        inner.attempted_version = Some("0.9.0".into());
        assert!(!installed_restart_eligible(&inner));
        inner.attempted_version = None;
        inner.operation = Operation::Checking;
        assert!(!installed_restart_eligible(&inner));
    }

    #[test]
    fn activation_restart_respects_attempt_suppression_and_installing() {
        let manager = UpdateManager(Arc::new(Mutex::new(state())));
        assert!(manager.activation_should_restart("1.0.1"));
        let mut inner = manager.0.lock().unwrap();
        inner.attempted_version = Some("1.0.1".into());
        drop(inner);
        assert!(!manager.activation_should_restart("1.0.1"));
        let mut inner = manager.0.lock().unwrap();
        inner.attempted_version = None;
        inner.operation = Operation::Idle;
        inner.status.deferred_until = Some(timestamp_after(Duration::from_secs(LATER_SECS)));
        drop(inner);
        assert!(!manager.activation_should_restart("1.0.1"));
        let mut inner = manager.0.lock().unwrap();
        inner.status.deferred_until = None;
        inner.operation = Operation::Installing;
        drop(inner);
        assert!(!manager.activation_should_restart("1.0.1"));
    }

    #[test]
    fn failed_install_keeps_installed_restart_available() {
        let manager = UpdateManager(Arc::new(Mutex::new(state())));
        manager.note_installed("1.0.1");
        manager.install_failed("restart failed");
        let status = manager.status();
        assert_eq!(status.phase, UpdatePhase::Installed);
        assert_eq!(status.message.as_deref(), Some("restart failed"));
        assert!(status.can_restart);
    }

    #[test]
    fn waiting_for_background_work_keeps_the_install_claim() {
        let manager = UpdateManager(Arc::new(Mutex::new(state())));
        {
            let mut inner = manager.0.lock().unwrap();
            inner.operation = Operation::Installing;
            inner.status.phase = UpdatePhase::Installing;
        }

        manager.set_installing_message("Waiting for background work before restarting the update.");

        let inner = manager.0.lock().unwrap();
        assert_eq!(inner.operation, Operation::Installing);
        assert_eq!(inner.status.phase, UpdatePhase::Installing);
        assert_eq!(
            inner.status.message.as_deref(),
            Some("Waiting for background work before restarting the update.")
        );
    }

    #[test]
    fn expired_installed_defer_restores_installed_phase() {
        let mut inner = state();
        inner.installed = Some("1.0.1".into());
        inner.status.phase = UpdatePhase::Deferred;
        inner.status.deferred_until = None;
        restore_available_phase(&mut inner);
        assert_eq!(inner.status.phase, UpdatePhase::Installed);
    }

    #[test]
    fn defer_accepts_an_installed_version() {
        let temp = tempfile::tempdir().unwrap();
        let mut inner = state();
        inner.root = Some(temp.path().to_path_buf());
        inner.installed = Some("1.0.1".into());
        inner.status.phase = UpdatePhase::Installed;
        inner.status.available_version = Some("1.0.1".into());
        let manager = UpdateManager(Arc::new(Mutex::new(inner)));
        assert_eq!(manager.defer().unwrap().phase, UpdatePhase::Deferred);
        {
            let mut inner = manager.0.lock().unwrap();
            inner.status.deferred_until = None;
        }
        assert_eq!(manager.status().phase, UpdatePhase::Installed);
    }

    #[test]
    fn clear_attempted_persists_settings() {
        let temp = tempfile::tempdir().unwrap();
        let mut inner = state();
        inner.root = Some(temp.path().to_path_buf());
        inner.attempted_version = Some("1.0.1".into());
        let manager = UpdateManager(Arc::new(Mutex::new(inner)));
        manager.clear_attempted().unwrap();
        assert_eq!(manager.attempted_version(), None);
        assert_eq!(
            cache::load_settings(temp.path()).unwrap().attempted_version,
            None
        );
    }

    #[test]
    fn finish_external_update_clears_installed_version() {
        let temp = tempfile::tempdir().unwrap();
        let mut inner = state();
        inner.root = Some(temp.path().to_path_buf());
        inner.installed = Some("1.0.1".into());
        let manager = UpdateManager(Arc::new(Mutex::new(inner)));
        manager.finish_external_update("1.0.1").unwrap();
        assert_eq!(manager.installed_pending(), None);
    }

    #[test]
    fn note_installed_removes_cached_payload() {
        let temp = tempfile::tempdir().unwrap();
        let pending = cache::directory(temp.path()).join("pending.json");
        std::fs::create_dir_all(pending.parent().unwrap()).unwrap();
        std::fs::write(&pending, "{}").unwrap();
        let mut inner = state();
        inner.root = Some(temp.path().to_path_buf());
        let manager = UpdateManager(Arc::new(Mutex::new(inner)));
        assert!(manager.note_installed("1.0.1"));
        assert!(!pending.exists());
    }

    const TEST_UPDATE_PUBLIC_KEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IEE0OUVGNDc0NkZBNkU2RDcKUldUWDVxWnZkUFNlcERHV2cyYno4bjZBclFuQk13Z1FLMWdlVm9zb3JjYkx6Y3VuRCtLSitjWWU=";
    const TEST_UPDATE_SIGNATURE: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVUWDVxWnZkUFNlcFBGMnpzanZQL0wvVFF0QkxSbldSdmFxKzRvbUsxVUV1Z3RRcC9VU3JHaUkxdjc2MnNEeTNpZDNhb3I3YlJDOUVUeWVvdDZsTUhIcldvWjVoalVNMVFjPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzkxNjQ5MDUxCWZpbGU6cGF5bG9hZAl2ZXJzaW9uOjIuMC4wCkREcTJDTE9FbDVjUW1DMmVKUkhsblpQVlZpT1pzdTFDanBQS1FvZWk0QS9YQmZrRHFHTzBCK1FNcmNySGdFUTVxVjNtbmU3NXRkRldoSnBxVVhoOUFBPT0=";

    fn signed_update_manifest(signature: &str) -> serde_json::Value {
        serde_json::json!({
            "version": "2.0.0",
            "platforms": {
                "test-target": {
                    "url": "https://example.invalid/package",
                    "signature": signature,
                }
            }
        })
    }

    fn staged_update_with(path: PathBuf, public_key: &str, signature: &str) -> StagedUpdate {
        let mut context = tauri::test::mock_context(tauri::test::noop_assets());
        context.config_mut().plugins.0.insert(
            "updater".into(),
            serde_json::json!({ "pubkey": public_key }),
        );
        let app = tauri::test::mock_builder()
            .plugin(
                tauri_plugin_updater::Builder::new()
                    .pubkey(public_key)
                    .build(),
            )
            .build(context)
            .unwrap();
        let updater = app
            .handle()
            .updater_builder()
            .target("test-target")
            .endpoints(vec!["https://example.invalid/update".parse().unwrap()])
            .unwrap()
            .build()
            .unwrap();
        let update = updater
            .restore_update(signed_update_manifest(signature))
            .unwrap()
            .unwrap();
        StagedUpdate { update, path }
    }

    fn signed_staged_update(path: PathBuf) -> StagedUpdate {
        let staged = staged_update_with(path, TEST_UPDATE_PUBLIC_KEY, TEST_UPDATE_SIGNATURE);
        assert_eq!(staged.verified_bytes().unwrap(), b"test");
        staged
    }

    /// A minisign key pair built at test time, so a test can sign with a key the updater does not
    /// trust. The encoding matches the checked-in fixture: an `Ed` algorithm tag, an 8-byte key id,
    /// the Ed25519 key or signature, and the trusted comment with its global signature.
    struct MinisignFixture {
        key: ed25519_dalek::SigningKey,
        key_id: [u8; 8],
    }

    impl MinisignFixture {
        fn new(seed: [u8; 32], key_id: [u8; 8]) -> Self {
            Self {
                key: ed25519_dalek::SigningKey::from_bytes(&seed),
                key_id,
            }
        }

        fn public_key(&self) -> String {
            let mut key = b"Ed".to_vec();
            key.extend_from_slice(&self.key_id);
            key.extend_from_slice(&self.key.verifying_key().to_bytes());
            let text = format!(
                "untrusted comment: minisign public key\n{}\n",
                STANDARD.encode(key)
            );
            STANDARD.encode(text)
        }

        fn signature(&self, payload: &[u8]) -> String {
            let signature = self.key.sign(payload).to_bytes();
            // The comment names the version the manifest announces, which the updater requires.
            // minisign's global signature covers the comment text after its prefix.
            let trusted_comment = "timestamp:0\tfile:payload\tversion:2.0.0";
            let mut global = signature.to_vec();
            global.extend_from_slice(trusted_comment.as_bytes());
            let global = self.key.sign(&global).to_bytes();
            let mut bin = b"Ed".to_vec();
            bin.extend_from_slice(&self.key_id);
            bin.extend_from_slice(&signature);
            let text = format!(
                "untrusted comment: signature\n{}\ntrusted comment: {trusted_comment}\n{}\n",
                STANDARD.encode(bin),
                STANDARD.encode(global)
            );
            STANDARD.encode(text)
        }
    }

    #[test]
    fn failed_verification_preserves_replacement_and_active_download() {
        let temp = tempfile::tempdir().unwrap();
        let dir = cache::directory(temp.path());
        let old_dir = dir
            .join("generations")
            .join(uuid::Uuid::new_v4().to_string());
        let new_dir = dir
            .join("generations")
            .join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&old_dir).unwrap();
        std::fs::create_dir_all(&new_dir).unwrap();
        let old_path = old_dir.join("payload");
        let new_path = new_dir.join("payload");
        std::fs::write(&old_path, b"test").unwrap();
        std::fs::write(&new_path, b"replacement").unwrap();
        let stage = signed_staged_update(old_path.clone());
        std::fs::write(&old_path, b"tampered").unwrap();
        let partial = dir.join(format!(".payload-{}.partial", uuid::Uuid::new_v4()));
        std::fs::write(&partial, b"download").unwrap();
        let pending = cache::CachedUpdate {
            version: "2.0.1".into(),
            channel: "stable".into(),
            package_kind: "app".into(),
            manifest: serde_json::json!({}),
            payload: new_path
                .strip_prefix(&dir)
                .unwrap()
                .to_str()
                .unwrap()
                .into(),
        };
        std::fs::write(
            dir.join("pending.json"),
            serde_json::to_vec(&pending).unwrap(),
        )
        .unwrap();
        let mut inner = state();
        inner.root = Some(temp.path().to_path_buf());
        inner.staged = Some(stage.clone());
        inner.operation = Operation::Checking;
        let manager = UpdateManager(Arc::new(Mutex::new(inner)));
        assert!(manager.verify_staged(&stage).is_err());
        assert!(!old_dir.exists());
        assert!(new_path.exists());
        assert!(partial.exists());
        assert!(dir.join("pending.json").exists());
    }

    #[test]
    fn failed_preinstall_verification_retires_only_the_matching_stage() {
        let temp = tempfile::tempdir().unwrap();
        let old_path = temp.path().join("old");
        let new_path = temp.path().join("new");
        std::fs::write(&old_path, b"test").unwrap();
        std::fs::write(&new_path, b"test").unwrap();
        let mut inner = state();
        inner.staged = Some(signed_staged_update(old_path.clone()));
        inner.attempted_version = Some("previous-attempt".into());
        let manager = UpdateManager(Arc::new(Mutex::new(inner)));
        let old = manager.staged().unwrap();
        std::fs::write(&old_path, b"tampered").unwrap();
        assert!(manager.verify_staged(&old).is_err());
        assert!(manager.staged().is_none());
        assert!(!manager.status().can_restart);
        assert_eq!(
            manager.0.lock().unwrap().attempted_version.as_deref(),
            Some("previous-attempt")
        );

        manager.0.lock().unwrap().staged = Some(signed_staged_update(new_path.clone()));
        assert!(manager.verify_staged(&old).is_err());
        assert_eq!(manager.staged().unwrap().path, new_path);
    }

    #[test]
    fn staged_update_rejects_tampered_payload() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("payload");
        std::fs::write(&path, b"test").unwrap();
        let staged = signed_staged_update(path.clone());
        std::fs::write(path, b"tampered").unwrap();

        let error = staged.verified_bytes().unwrap_err();
        assert_eq!(error.code, "update-signature");
        assert_eq!(error.message, "Cached update verification failed.");
    }

    #[test]
    fn staged_update_rejects_payload_signed_by_an_untrusted_key() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("payload");
        std::fs::write(&path, b"test").unwrap();
        let other = MinisignFixture::new([9; 32], *b"OTHERKEY");
        let signature = other.signature(b"test");

        // The same bytes and signature verify under the other key's public key, so the rejection
        // below is caused by the key mismatch and not by a malformed fixture.
        let control = staged_update_with(path.clone(), &other.public_key(), &signature);
        assert_eq!(control.verified_bytes().unwrap(), b"test");

        let staged = staged_update_with(path, TEST_UPDATE_PUBLIC_KEY, &signature);
        let error = staged.verified_bytes().unwrap_err();
        assert_eq!(error.code, "update-signature");
        assert_eq!(error.message, "Cached update verification failed.");
    }

    #[test]
    fn install_record_write_failure_clears_restart_state_and_allows_a_repaired_retry() {
        let temp = tempfile::tempdir().unwrap();
        let cache_root = cache::directory(temp.path());
        let pending = cache_root.join("pending.json");
        let source = temp.path().join("verified-payload");
        std::fs::write(&source, "test").unwrap();
        let payload = cache::commit_cached(
            temp.path(),
            &cache::CachedUpdate {
                version: "2.0.0".into(),
                channel: "stable".into(),
                package_kind: "app".into(),
                manifest: signed_update_manifest(TEST_UPDATE_SIGNATURE),
                payload: String::new(),
            },
            &source,
        )
        .unwrap();

        let mut inner = state();
        inner.root = Some(temp.path().to_path_buf());
        inner.staged = Some(signed_staged_update(payload.clone()));
        let manager = UpdateManager(Arc::new(Mutex::new(inner)));
        manager.set_installing("2.0.0").unwrap();
        install::write_restart_marker(temp.path(), "2.0.0", false).unwrap();
        std::fs::create_dir(cache_root.join("settings.json")).unwrap();
        let emitted = std::cell::Cell::new(0);

        let error = crate::record_install_attempt_or_cleanup(
            &manager,
            temp.path(),
            || manager.record_install_attempt("2.0.0"),
            || emitted.set(emitted.get() + 1),
        )
        .unwrap_err();

        assert_eq!(error.code, "update-cache");
        assert!(!cache_root.join("restart.json").exists());
        assert!(pending.exists());
        assert!(payload.exists());
        assert_eq!(emitted.get(), 1);
        assert_eq!(manager.status().phase, UpdatePhase::Error);
        assert!(manager.status().can_restart);
        assert!(manager.staged().is_some());
        assert_eq!(manager.0.lock().unwrap().operation, Operation::Idle);

        std::fs::remove_dir(cache_root.join("settings.json")).unwrap();
        manager.set_installing("2.0.0").unwrap();
        crate::record_install_attempt_or_cleanup(
            &manager,
            temp.path(),
            || manager.record_install_attempt("2.0.0"),
            || panic!("a successful retry must not emit a failure state"),
        )
        .unwrap();

        let inner = manager.0.lock().unwrap();
        assert_eq!(inner.operation, Operation::Installing);
        assert_eq!(inner.attempted_version.as_deref(), Some("2.0.0"));
        drop(inner);
        assert_eq!(
            cache::load_settings(temp.path())
                .unwrap()
                .attempted_version
                .as_deref(),
            Some("2.0.0")
        );
        assert!(pending.exists());
        assert!(payload.exists());
        assert!(manager.staged().is_some());
    }
}
