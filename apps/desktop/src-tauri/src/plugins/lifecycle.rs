//! The one managed plugin host. After unlock it loads the enabled, approved plugins of the active
//! session. Lock, sync lock, sign-out, binding change, revocation and epoch mismatch tear it down
//! at the transition (`Fence::trip`), before the session is reported as ended.
//!
//! Each load epoch owns a fresh broker, whose generation starts at 0, so every call uses
//! generation 0. The host's own `generation` counts teardowns. Every admission captures it with
//! the instance; a result is published only while both are still current, checked after the guest
//! returns and again after the image rewrite.
use super::assets;
use super::broker::{Broker, Identity, InstanceSpec};
use super::data_source::{PluginDataSource, SessionDataSource};
use super::dto::PluginSafeMessage;
use super::storage::{self, PluginStorage};
use crate::error::{core_error, BridgeError, BridgeResult};
use crate::secure_store::{self, SecretStore};
use crate::session::Session;
use peppy_client_core::KeyProfile;
use peppy_plugin_api::{
    ActionResult, CallContext, HostDispatcher, InstallPreview, PluginActionResult, PluginErrorCode,
    PluginRenderResult, PluginState, PluginSummary, RenderContext, StopReason, SurfaceKind,
    UiEvent,
};
use peppy_plugin_package::{InstalledEntry, PackageError, PackageFile, PluginStore};
use peppy_plugin_runtime::{PluginSandbox, RuntimeFailure, SandboxSpec};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use zeroize::Zeroizing;

/// Every call uses this generation: each broker epoch starts at 0.
const GENERATION: u64 = 0;
/// The only message a renderer receives for a failed plugin call. Plugin and validator text stay
/// on the native side.
const FAILED_MESSAGE: &str = "The plugin could not complete this request.";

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
}

type Hook = Arc<dyn Fn(Point) + Send + Sync>;

pub(crate) struct Host {
    this: Weak<Host>,
    state: Mutex<HostState>,
    hook: Mutex<Option<Hook>>,
}

#[derive(Default)]
struct HostState {
    /// Test seam: the data source the broker reads from, in place of the live session.
    #[cfg(test)]
    test_data: Option<Arc<dyn PluginDataSource>>,
    /// Counts teardowns. An admission or ticket is valid only for the generation it captured.
    generation: u64,
    session: Option<Weak<Session>>,
    keys: Option<Keys>,
    broker: Option<Arc<Broker>>,
    store: Option<PluginStore>,
    slots: BTreeMap<String, Slot>,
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
    identity: Identity,
    sandbox: Arc<PluginSandbox>,
    files: Arc<Vec<PackageFile>>,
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
        *self.hook.lock().unwrap_or_else(PoisonError::into_inner) = hook;
    }

    #[cfg(test)]
    pub(crate) fn set_test_data(&self, data: Arc<dyn PluginDataSource>) {
        self.lock().test_data = Some(data);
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

    /// Brings the host up for `activation`'s session and runs `op` under the same lock.
    fn with_host<T>(
        &self,
        activation: &Activation,
        op: impl FnOnce(&mut HostState) -> BridgeResult<T>,
    ) -> BridgeResult<T> {
        let mut state = self.lock();
        state.ensure(activation, &self.this)?;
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
        self.guarded(ticket, |state| {
            let store = state.store_mut()?;
            let preview = if zip {
                store.preview_zip(path)
            } else {
                store.preview_folder(path)
            };
            preview.map_err(package_error)
        })
    }

    pub(crate) fn install(
        &self,
        activation: &Activation,
        preview_id: &str,
    ) -> BridgeResult<PluginSummary> {
        self.mutate(activation, |state| {
            let entry = state
                .store_mut()?
                .install(preview_id)
                .map_err(package_error)?;
            state.stop(&entry.manifest.id);
            if entry.enabled && entry.approved {
                state.start(&entry.manifest.id);
            }
            Ok(state.summary(&entry))
        })
    }

    pub(crate) fn set_enabled(
        &self,
        activation: &Activation,
        plugin_id: &str,
        enabled: bool,
    ) -> BridgeResult<PluginSummary> {
        self.mutate(activation, |state| {
            state
                .store_mut()?
                .set_enabled(plugin_id, enabled)
                .map_err(package_error)?;
            state.stop(plugin_id);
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
            state.stop(plugin_id);
            if entry.enabled && entry.approved {
                state.start(plugin_id);
            }
            Ok(state.summary(&entry))
        })
    }

    pub(crate) fn remove(&self, activation: &Activation, plugin_id: &str) -> BridgeResult<()> {
        self.mutate(activation, |state| {
            state.entry(plugin_id)?;
            state.stop(plugin_id);
            state
                .store_mut()?
                .remove(plugin_id)
                .map_err(package_error)?;
            let plugin_dir = state.plugin_dir(plugin_id)?;
            storage::delete_plugin_folder(&plugin_dir)
                .map_err(|_| BridgeError::new("plugin-storage", "Plugin storage is unavailable."))
        })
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
        let result = admission.running.sandbox.render(GENERATION, context);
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
        let result = match event {
            Some(event) => sandbox.action(GENERATION, context, event),
            None => sandbox.run(GENERATION, context),
        };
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
        if self.is_for(&activation.session) {
            return Ok(());
        }
        self.teardown();
        activation.session.plugin_fence.bind(this.clone());
        let binding = binding_key(&activation.session);
        let root = secure_store::plugin_storage_root(&*activation.secrets)?;
        let profile = activation
            .session
            .client
            .active_key_profile()
            .map_err(core_error)?;
        let grant = *storage::derive_grant_key(&root, &binding);
        let store =
            PluginStore::open(&activation.plugins_root, &binding, grant).map_err(package_error)?;
        self.session = Some(Arc::downgrade(&activation.session));
        self.broker = Some(Arc::new(Broker::new(self.data_source(activation))));
        self.keys = Some(Keys {
            plugins_root: activation.plugins_root.clone(),
            binding,
            root,
            profile,
        });
        self.store = Some(store);
        for plugin_id in self.enabled_ids()? {
            self.start(&plugin_id);
        }
        Ok(())
    }

    /// Fences every instance, drops the sandboxes and forgets the session. Every teardown moves the
    /// generation on, so no admission made before it can publish.
    fn teardown(&mut self) {
        self.generation += 1;
        if let Some(broker) = self.broker.take() {
            broker.invalidate_all();
        }
        self.slots.clear();
        self.store = None;
        self.keys = None;
        self.session = None;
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
        let installed = store.load(plugin_id).map_err(|_| StartFailure::Failed)?;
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
                identity,
                sandbox: Arc::new(sandbox),
                files: Arc::new(installed.files),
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
        let (state, stop_reason, error_message) = if !entry.enabled {
            (PluginState::Disabled, None, None)
        } else if !entry.approved {
            (PluginState::NeedsApproval, None, None)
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
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::broker::{Disclosed, Identity, MAX_DISCLOSED_CONVERSATIONS};
    use super::super::data_source::test_support::FixtureDataSource;
    use super::super::dto::PluginSafeMessage;
    use super::*;
    use crate::secure_store::MemoryStore;
    use crate::tests::{fixture_at, open, unlock, Fixture};
    use peppy_plugin_api::{CallContext, HostErrorCode, SurfaceKind, SurfaceRef, Theme, UiEvent};
    use std::sync::Barrier;
    use std::thread;

    const PLUGIN: &str = "com.example.race";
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

    fn install(h: &Harness) {
        install_source(h, MAIN_JS);
    }

    fn install_source(h: &Harness, main: &str) {
        install_with(h, main, "[]");
    }

    fn install_with(h: &Harness, main: &str, permissions: &str) {
        let package = h.fixture.dir.path().join("package");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(
            package.join("peppy-plugin.json"),
            format!(r#"{{"id":"com.example.race","name":"Race","version":"1.0.0","apiVersion":1,"main":"main.js","permissions":{permissions},"origins":[],"contributes":{{"views":[{{"id":"inbox","title":"Inbox"}}],"messageActions":[{{"id":"translate","title":"Translate"}}]}}}}"#),
        )
        .unwrap();
        std::fs::write(package.join("main.js"), main).unwrap();
        let ticket = h.host.picker_ticket(&h.activation).unwrap();
        let preview = h
            .host
            .preview(&h.activation, ticket, &package, false)
            .unwrap();
        h.host.install(&h.activation, &preview.preview_id).unwrap();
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
        let package = h.fixture.dir.path().join("package");
        // The dialog opens under the current generation; the session ends while it is up.
        let ticket = h.host.picker_ticket(&h.activation).unwrap();
        h.host.retire();
        let error = h
            .host
            .preview(&h.activation, ticket, &package, false)
            .unwrap_err();
        assert_eq!(error.code, "plugin-stale");
    }

    #[test]
    fn install_spanning_a_teardown_publishes_nothing() {
        let h = harness();
        install(&h);
        let package = h.fixture.dir.path().join("package");
        let ticket = h.host.picker_ticket(&h.activation).unwrap();
        let preview = h
            .host
            .preview(&h.activation, ticket, &package, false)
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
}
