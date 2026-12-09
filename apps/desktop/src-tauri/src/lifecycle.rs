//! Native-owned draft-safe lifecycle request coordinator.
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};
use tauri::{Emitter, EventTarget, Manager};
use tokio::sync::oneshot;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Quit,
    Close,
    Collapse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Window(Action),
    Quit,
    Switch,
    Update,
}

impl Operation {
    fn action(self) -> Action {
        match self {
            Self::Window(action) => action,
            Self::Quit => Action::Quit,
            // Switching is an internal reason for flushing. The UI only needs
            // the existing close/save behavior; native owns the later teardown.
            Self::Switch => Action::Close,
            Self::Update => Action::Close,
        }
    }
}

pub fn close_operation(is_main: bool, tray_available: bool, is_panel: bool) -> Operation {
    if is_main && !tray_available {
        Operation::Quit
    } else if is_panel {
        Operation::Window(Action::Collapse)
    } else {
        Operation::Window(Action::Close)
    }
}

pub const CLOSE_NOTICE_TITLE: &str = "Peppy is still running";
pub const CLOSE_NOTICE_MACOS: &str = "Closing this window doesn't quit Peppy. It keeps running in the menu bar so you still get your messages. To quit, choose Quit Peppy from the Peppy icon in the menu bar.";
pub const CLOSE_NOTICE_OTHER: &str = "Closing this window doesn't quit Peppy. It keeps running in the notification area so you still get your messages. To quit, right-click the Peppy icon in the notification area and choose Quit Peppy. If you don't see it, click the arrow to show hidden icons.";

fn should_show_close_notice(already_shown: bool, tray_available: bool, quitting: bool) -> bool {
    !already_shown && tray_available && !quitting
}

pub(crate) fn show_close_notice_once(app: &tauri::AppHandle) {
    let state = app.state::<crate::AppState>();
    if !should_show_close_notice(
        state
            .config()
            .map(|config| config.close_notice_shown)
            .unwrap_or(true),
        crate::TRAY_ACTIVE.load(std::sync::atomic::Ordering::Relaxed),
        state
            .quit_requested
            .load(std::sync::atomic::Ordering::Acquire),
    ) {
        return;
    }
    let message = if cfg!(target_os = "macos") {
        CLOSE_NOTICE_MACOS
    } else {
        CLOSE_NOTICE_OTHER
    };
    if crate::dialogs::inform(app, CLOSE_NOTICE_TITLE, message) {
        let _ = state.update_config(|config| config.close_notice_shown = true);
    }
}

#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    pub id: String,
    pub action: Action,
    #[serde(skip_serializing)]
    pub labels: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion {
    pub operation: Operation,
    pub labels: BTreeSet<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureKind {
    Rejected,
    SendUnfinished,
    TimedOut,
    EmitFailed,
    ApplyFailed,
}

/// Send acceptance may be unknown here, so this copy must not claim the message failed or was unsent.
const SEND_UNFINISHED_MESSAGE: &str = "A message may still be sending or may have been submitted. Check the conversation for its status, then try again.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub operation: Operation,
    pub request_id: String,
    pub labels: BTreeSet<String>,
    pub restore_labels: BTreeSet<String>,
    pub failed_label: Option<String>,
    pub kind: FailureKind,
}

impl Failure {
    fn message(&self) -> &'static str {
        match self.kind {
            FailureKind::Rejected => "Draft saving failed. Peppy remains available.",
            FailureKind::SendUnfinished => SEND_UNFINISHED_MESSAGE,
            FailureKind::TimedOut => "Draft saving timed out. Peppy remains available.",
            FailureKind::EmitFailed => "A window closed before Peppy could request draft saving.",
            FailureKind::ApplyFailed => "The requested window action could not be completed.",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Progress {
    Pending,
    Complete(Completion),
    Failed(Failure),
}

pub struct Started {
    pub request: Request,
    pub done: oneshot::Receiver<Result<Completion, Failure>>,
}

#[derive(Default)]
pub struct Coordinator {
    pending: Option<Pending>,
}

struct Pending {
    request: Request,
    operation: Operation,
    remaining: BTreeSet<String>,
    deadline: Instant,
    done: oneshot::Sender<Result<Completion, Failure>>,
}

impl Coordinator {
    #[cfg(test)]
    pub fn begin_at(
        &mut self,
        operation: Operation,
        labels: impl IntoIterator<Item = String>,
        timeout: Duration,
        now: Instant,
    ) -> Result<Started, &'static str> {
        self.begin_at_with_id(
            operation,
            labels,
            timeout,
            now,
            uuid::Uuid::new_v4().to_string(),
        )
    }

    fn begin_at_with_id(
        &mut self,
        operation: Operation,
        labels: impl IntoIterator<Item = String>,
        timeout: Duration,
        now: Instant,
        id: String,
    ) -> Result<Started, &'static str> {
        if self.pending.is_some() {
            return Err("A lifecycle request is already in progress.");
        }
        let labels: BTreeSet<_> = labels.into_iter().collect();
        let request = Request {
            id,
            action: operation.action(),
            labels: labels.clone(),
        };
        let (sender, done) = oneshot::channel();
        if labels.is_empty() {
            let _ = sender.send(Ok(Completion { operation, labels }));
        } else {
            self.pending = Some(Pending {
                request: request.clone(),
                operation,
                remaining: labels,
                deadline: now + timeout,
                done: sender,
            });
        }
        Ok(Started { request, done })
    }

    pub fn acknowledge_at(
        &mut self,
        id: &str,
        label: &str,
        ok: bool,
        now: Instant,
        reason: Option<&str>,
    ) -> Result<Progress, &'static str> {
        let pending = self
            .pending
            .as_ref()
            .ok_or("No lifecycle request is pending.")?;
        if pending.request.id != id || !pending.request.labels.contains(label) {
            return Err("This lifecycle acknowledgement is not authorized.");
        }
        if !pending.remaining.contains(label) {
            return Err("This lifecycle acknowledgement was already received.");
        }
        if now >= pending.deadline {
            let failure = self
                .take_failure(FailureKind::TimedOut, None)
                .expect("the checked request is pending");
            return Ok(Progress::Failed(failure));
        }
        if !ok {
            let failure = self
                .take_failure(
                    if reason == Some("send") {
                        FailureKind::SendUnfinished
                    } else {
                        FailureKind::Rejected
                    },
                    Some(label.to_owned()),
                )
                .expect("the checked request is pending");
            return Ok(Progress::Failed(failure));
        }

        let pending = self
            .pending
            .as_mut()
            .expect("the checked request is pending");
        pending.remaining.remove(label);
        if !pending.remaining.is_empty() {
            return Ok(Progress::Pending);
        }
        let pending = self.pending.take().expect("the checked request is pending");
        let completion = Completion {
            operation: pending.operation,
            labels: pending.request.labels,
        };
        let _ = pending.done.send(Ok(completion.clone()));
        Ok(Progress::Complete(completion))
    }

    pub fn expire(&mut self, id: &str, now: Instant) -> Option<Failure> {
        let pending = self.pending.as_ref()?;
        if pending.request.id != id || now < pending.deadline {
            return None;
        }
        self.take_failure(FailureKind::TimedOut, None)
    }

    pub fn cancel(
        &mut self,
        id: &str,
        kind: FailureKind,
        failed_label: Option<String>,
    ) -> Option<Failure> {
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.request.id == id)
        {
            self.take_failure(kind, failed_label)
        } else {
            None
        }
    }

    #[cfg(test)]
    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    fn update_flush_pending(&self, label: &str) -> bool {
        self.pending.as_ref().is_some_and(|pending| {
            pending.operation == Operation::Update && pending.remaining.contains(label)
        })
    }

    fn collapse_pending(&self, label: &str) -> bool {
        self.pending.as_ref().is_some_and(|pending| {
            pending.operation == Operation::Window(Action::Collapse)
                && pending.remaining.contains(label)
        })
    }

    fn take_failure(&mut self, kind: FailureKind, failed_label: Option<String>) -> Option<Failure> {
        let pending = self.pending.take()?;
        let failure = Failure {
            operation: pending.operation,
            request_id: pending.request.id,
            labels: pending.request.labels,
            restore_labels: pending.remaining,
            failed_label,
            kind,
        };
        let _ = pending.done.send(Err(failure.clone()));
        Some(failure)
    }
}

#[derive(Default)]
pub struct TopologyGate {
    active: Option<(String, Operation)>,
    creators: usize,
}

impl TopologyGate {
    fn reserve(&mut self, id: String, operation: Operation) -> Result<(), &'static str> {
        if self.active.is_some() || self.creators > 0 {
            return Err("A lifecycle topology change or window creation is already in progress.");
        }
        self.active = Some((id, operation));
        Ok(())
    }

    fn release(&mut self, id: &str) -> bool {
        if self.active.as_ref().is_some_and(|(active, _)| active == id) {
            self.active = None;
            true
        } else {
            false
        }
    }

    fn updating(&self) -> bool {
        matches!(self.active, Some((_, Operation::Update)))
    }

    #[cfg(test)]
    fn blocked(&self) -> bool {
        self.active.is_some()
    }
}

pub const REQUEST_EVENT: &str = "peppy://lifecycle-request";
pub const FINISHED_EVENT: &str = "peppy://lifecycle-finished";

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Finished {
    id: String,
    ok: bool,
}

pub struct WindowPermit {
    app: tauri::AppHandle,
}

impl Drop for WindowPermit {
    fn drop(&mut self) {
        if let Ok(mut gate) = self.app.state::<crate::AppState>().lifecycle_gate.lock() {
            gate.creators = gate.creators.saturating_sub(1);
        }
    }
}

pub fn permit_window_creation(app: &tauri::AppHandle) -> crate::error::BridgeResult<WindowPermit> {
    let state = app.state::<crate::AppState>();
    let mut gate = state
        .lifecycle_gate
        .lock()
        .map_err(|_| crate::error::BridgeError::host_state())?;
    if gate.active.is_some() {
        return Err(crate::error::BridgeError::new(
            "lifecycle-busy",
            "Peppy is finishing a quit or account change.",
        ));
    }
    gate.creators += 1;
    Ok(WindowPermit { app: app.clone() })
}

pub struct SwitchPermit {
    app: tauri::AppHandle,
    id: String,
    labels: BTreeSet<String>,
    armed: bool,
}

/// Holds update restart exclusion after every current draft has acknowledged its flush. Dropping
/// an unfinished permit restores the captured windows and permits ordinary work again.
pub struct UpdatePermit {
    app: tauri::AppHandle,
    id: String,
    labels: BTreeSet<String>,
    safety: Option<crate::update_safety::RestartGuard>,
    armed: bool,
}

impl UpdatePermit {
    /// Transfers exclusion to an install guard. The guard must live until installation either
    /// fails (then drop restores normal operation) or commits to process termination.
    pub fn commit(mut self) -> UpdateInstallGuard {
        self.armed = false;
        UpdateInstallGuard {
            app: self.app.clone(),
            id: self.id.clone(),
            labels: self.labels.clone(),
            safety: self.safety.take(),
            armed: true,
        }
    }
}

#[must_use = "hold this guard until installation fails or process termination commits"]
pub struct UpdateInstallGuard {
    app: tauri::AppHandle,
    id: String,
    labels: BTreeSet<String>,
    safety: Option<crate::update_safety::RestartGuard>,
    armed: bool,
}

impl UpdateInstallGuard {
    /// The installer has committed and process termination follows immediately. Deliberately keep
    /// the reservations alive until process exit so no UI can become editable before termination.
    pub fn finish(mut self) {
        self.armed = false;
        std::mem::forget(self);
    }
}

impl Drop for UpdateInstallGuard {
    fn drop(&mut self) {
        if self.armed && release_topology(&self.app, &self.id) {
            self.safety.take();
            restore_update_state(&self.app, &self.labels, &self.id);
            replay_pending_quit(&self.app);
        }
    }
}

impl Drop for UpdatePermit {
    fn drop(&mut self) {
        if self.armed && release_topology(&self.app, &self.id) {
            self.safety.take();
            restore_update_state(&self.app, &self.labels, &self.id);
            replay_pending_quit(&self.app);
        }
    }
}

impl SwitchPermit {
    pub async fn finish(mut self) -> crate::error::BridgeResult<()> {
        crate::close_media_viewers(&self.app, None, None);
        crate::heads_runtime::reset(&self.app).await?;
        for label in &self.labels {
            if crate::tray::composer_conversation(label).is_some() {
                if let Some(window) = self.app.get_webview_window(label) {
                    window.destroy().map_err(|_| {
                        crate::error::BridgeError::new(
                            "window",
                            "Could not close a prior-account composer window.",
                        )
                    })?;
                }
            }
        }
        let _ = release_topology(&self.app, &self.id);
        emit_finished(&self.app, &self.labels, &self.id, true);
        self.armed = false;
        Ok(())
    }
}

impl Drop for SwitchPermit {
    fn drop(&mut self) {
        if self.armed && release_topology(&self.app, &self.id) {
            emit_finished(&self.app, &self.labels, &self.id, false);
        }
    }
}

fn reserve_topology(
    app: &tauri::AppHandle,
    id: String,
    operation: Operation,
) -> crate::error::BridgeResult<()> {
    app.state::<crate::AppState>()
        .lifecycle_gate
        .lock()
        .map_err(|_| crate::error::BridgeError::host_state())?
        .reserve(id, operation)
        .map_err(|message| crate::error::BridgeError::new("lifecycle-busy", message))
}

fn release_topology(app: &tauri::AppHandle, id: &str) -> bool {
    app.state::<crate::AppState>()
        .lifecycle_gate
        .lock()
        .ok()
        .is_some_and(|mut gate| gate.release(id))
}

fn emit_finished(app: &tauri::AppHandle, labels: &BTreeSet<String>, id: &str, ok: bool) {
    let payload = Finished {
        id: id.to_owned(),
        ok,
    };
    for label in labels {
        let _ = app.emit_to(
            EventTarget::webview_window(label),
            FINISHED_EVENT,
            payload.clone(),
        );
    }
}

const TIMEOUT: Duration = Duration::from_secs(10);

/// Sends a request to exactly one actual webview. Used by native head callbacks
/// as well as composer close handling; a window label is never client input.
pub fn request_window(
    app: &tauri::AppHandle,
    label: &str,
    action: Action,
) -> crate::error::BridgeResult<()> {
    let _ = begin(app, Operation::Window(action), [label.to_owned()])?;
    Ok(())
}

/// Waits for the webview's draft-save acknowledgement. Native application of
/// the action runs on the main thread before subsequently queued UI work;
/// the acknowledgement alone does not guarantee that window destruction succeeds.
pub(crate) async fn request_window_and_wait(
    app: &tauri::AppHandle,
    label: &str,
    action: Action,
) -> crate::error::BridgeResult<()> {
    let started = begin(app, Operation::Window(action), [label.to_owned()])?;
    started
        .done
        .await
        .map_err(|_| crate::error::BridgeError::host_state())?
        .map_err(|failure| crate::error::BridgeError::new("lifecycle", failure.message()))?;
    Ok(())
}

pub fn request_quit(app: &tauri::AppHandle) -> crate::error::BridgeResult<()> {
    let state = app.state::<crate::AppState>();
    if state
        .quit_requested
        .swap(true, std::sync::atomic::Ordering::AcqRel)
    {
        return Ok(());
    }
    let id = uuid::Uuid::new_v4().to_string();
    if let Err(error) = reserve_topology(app, id.clone(), Operation::Quit) {
        if app
            .state::<crate::AppState>()
            .lifecycle_gate
            .lock()
            .ok()
            .is_some_and(|gate| gate.updating())
        {
            // An update flush/installer owns topology. Retain the user's quit
            // intent and replay it only after its workers and reservation end.
            return Ok(());
        }
        state
            .quit_requested
            .store(false, std::sync::atomic::Ordering::Release);
        return Err(error);
    }
    let labels = app
        .webview_windows()
        .keys()
        .filter(|label| crate::media_viewer_conversation(label).is_none())
        .cloned()
        .collect::<Vec<_>>();
    let started = match begin_with_id(app, Operation::Quit, labels, id.clone()) {
        Ok(started) => started,
        Err(error) => {
            let _ = release_topology(app, &id);
            state
                .quit_requested
                .store(false, std::sync::atomic::Ordering::Release);
            return Err(error);
        }
    };
    if started.request.labels.is_empty() {
        finish_quit(app);
    }
    Ok(())
}

fn replay_pending_quit(app: &tauri::AppHandle) {
    let state = app.state::<crate::AppState>();
    if state
        .quit_requested
        .swap(false, std::sync::atomic::Ordering::AcqRel)
    {
        let _ = request_quit(app);
    }
}

/// Acquires a topology permit before target capture and keeps it through the
/// caller's actual config/session mutation. Dropping an unfinished permit
/// safely releases the gate and unfreezes every surviving target.
pub async fn prepare_switch(app: &tauri::AppHandle) -> crate::error::BridgeResult<SwitchPermit> {
    let id = uuid::Uuid::new_v4().to_string();
    reserve_topology(app, id.clone(), Operation::Switch)?;
    let labels = app
        .webview_windows()
        .keys()
        .filter(|label| crate::media_viewer_conversation(label).is_none())
        .cloned()
        .collect::<Vec<_>>();
    let started = match begin_with_id(app, Operation::Switch, labels, id.clone()) {
        Ok(started) => started,
        Err(error) => {
            let _ = release_topology(app, &id);
            return Err(error);
        }
    };
    let request_labels = started.request.labels.clone();
    let completion = started
        .done
        .await
        .map_err(|_| {
            if release_topology(app, &id) {
                emit_finished(app, &request_labels, &id, false);
            }
            crate::error::BridgeError::host_state()
        })?
        .map_err(|failure| crate::error::BridgeError::new("lifecycle", failure.message()));
    match completion {
        Ok(completion) => Ok(SwitchPermit {
            app: app.clone(),
            id,
            labels: completion.labels,
            armed: true,
        }),
        Err(error) => {
            if release_topology(app, &id) {
                emit_finished(app, &request_labels, &id, false);
            }
            Err(error)
        }
    }
}

/// Acquires both update exclusion and the topology permit, then flushes every current webview
/// draft. It never exits: callers must drain mutation workers and verify installer prerequisites
/// before transferring it to [`UpdatePermit::commit`].
pub async fn prepare_update(
    app: &tauri::AppHandle,
    wait_for_operations: bool,
) -> crate::error::BridgeResult<UpdatePermit> {
    let safety_gate = &app.state::<crate::AppState>().update_safety;
    let safety = if wait_for_operations {
        safety_gate.reserve_async().await
    } else {
        safety_gate.reserve_now()
    }
    .map_err(|message| crate::error::BridgeError::new("update-busy", message))?;
    let id = uuid::Uuid::new_v4().to_string();
    if let Err(error) = reserve_topology(app, id.clone(), Operation::Update) {
        drop(safety);
        return Err(error);
    }
    let labels = app
        .webview_windows()
        .keys()
        .filter(|label| crate::media_viewer_conversation(label).is_none())
        .cloned()
        .collect::<Vec<_>>();
    let started = match begin_with_id(app, Operation::Update, labels, id.clone()) {
        Ok(started) => started,
        Err(error) => {
            abort_update_preparation(app, safety, &id, &BTreeSet::new());
            return Err(error);
        }
    };
    let request_labels = started.request.labels.clone();
    let completion = match started.done.await {
        Ok(completion) => completion,
        Err(_) => {
            abort_update_preparation(app, safety, &id, &request_labels);
            return Err(crate::error::BridgeError::host_state());
        }
    };
    match completion {
        Ok(completion) => Ok(UpdatePermit {
            app: app.clone(),
            id,
            labels: completion.labels,
            safety: Some(safety),
            armed: true,
        }),
        Err(failure) => {
            abort_update_preparation(app, safety, &id, &request_labels);
            Err(crate::error::BridgeError::new(
                "lifecycle",
                failure.message(),
            ))
        }
    }
}

/// Releases every update reservation before replaying a quit that was queued
/// behind it. Keeping this in one path prevents the sticky quit flag from
/// turning later user quit requests into no-ops after a failed preparation.
fn abort_update_preparation(
    app: &tauri::AppHandle,
    safety: crate::update_safety::RestartGuard,
    id: &str,
    labels: &BTreeSet<String>,
) {
    if release_topology(app, id) {
        emit_finished(app, labels, id, false);
    }
    drop(safety);
    replay_pending_quit(app);
}

/// True only while this captured webview still owes the update transaction a draft flush. Native
/// save-draft admission may use this narrow exception while restart reservation is held; it must
/// never create or replace a session, and acknowledgement immediately removes eligibility.
pub fn update_flush_pending(app: &tauri::AppHandle, label: &str) -> bool {
    app.state::<crate::AppState>()
        .lifecycle
        .lock()
        .ok()
        .is_some_and(|coordinator| coordinator.update_flush_pending(label))
}

/// True while this webview still owes an answer to a collapse request, so it is about to be hidden.
pub fn collapse_pending(app: &tauri::AppHandle, label: &str) -> bool {
    app.state::<crate::AppState>()
        .lifecycle
        .lock()
        .ok()
        .is_some_and(|coordinator| coordinator.collapse_pending(label))
}

fn begin(
    app: &tauri::AppHandle,
    operation: Operation,
    labels: impl IntoIterator<Item = String>,
) -> crate::error::BridgeResult<Started> {
    begin_with_id(app, operation, labels, uuid::Uuid::new_v4().to_string())
}

fn begin_with_id(
    app: &tauri::AppHandle,
    operation: Operation,
    labels: impl IntoIterator<Item = String>,
    id: String,
) -> crate::error::BridgeResult<Started> {
    let started = {
        let state = app.state::<crate::AppState>();
        let mut coordinator = state
            .lifecycle
            .lock()
            .map_err(|_| crate::error::BridgeError::host_state())?;
        coordinator
            .begin_at_with_id(operation, labels, TIMEOUT, Instant::now(), id)
            .map_err(|message| crate::error::BridgeError::new("lifecycle-busy", message))?
    };

    for label in &started.request.labels {
        let emitted = app.get_webview_window(label).is_some()
            && app
                .emit_to(
                    EventTarget::webview_window(label),
                    REQUEST_EVENT,
                    started.request.clone(),
                )
                .is_ok();
        if !emitted {
            let failure = app
                .state::<crate::AppState>()
                .lifecycle
                .lock()
                .map_err(|_| crate::error::BridgeError::host_state())?
                .cancel(
                    &started.request.id,
                    FailureKind::EmitFailed,
                    Some(label.clone()),
                );
            if let Some(failure) = failure {
                restore_after_failure(app, &failure);
            }
            return Err(crate::error::BridgeError::new(
                "lifecycle",
                "Could not request draft saving.",
            ));
        }
    }

    if !started.request.labels.is_empty() {
        let handle = app.clone();
        let id = started.request.id.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(TIMEOUT).await;
            let failure = {
                let state = handle.state::<crate::AppState>();
                let mut coordinator = match state.lifecycle.lock() {
                    Ok(coordinator) => coordinator,
                    Err(poisoned) => poisoned.into_inner(),
                };
                coordinator.expire(&id, Instant::now())
            };
            if let Some(failure) = failure {
                restore_after_failure(&handle, &failure);
            }
        });
    }
    Ok(started)
}

/// Whether a window's acknowledgement counts as accepted. A revoked window has no scope to save into
/// and cannot send anything, so its refusal, with or without the `send` reason, never vetoes any
/// lifecycle action. A window that is not revoked keeps every refusal as a veto.
fn acknowledgement_accepted(revoked: bool, ok: bool) -> bool {
    ok || revoked
}

pub fn acknowledge(
    app: &tauri::AppHandle,
    label: &str,
    id: &str,
    ok: bool,
    reason: Option<&str>,
) -> crate::error::BridgeResult<()> {
    let progress = {
        let state = app.state::<crate::AppState>();
        let mut coordinator = state
            .lifecycle
            .lock()
            .map_err(|_| crate::error::BridgeError::host_state())?;
        let accepted = acknowledgement_accepted(crate::is_revoked_window(&state, label), ok);
        coordinator
            .acknowledge_at(id, label, accepted, Instant::now(), reason)
            .map_err(|message| crate::error::BridgeError::new("lifecycle", message))?
    };
    match progress {
        Progress::Pending => Ok(()),
        Progress::Complete(completion) => {
            if let Err(error) = apply_completion(app, completion.clone()) {
                let failure = Failure {
                    operation: completion.operation,
                    request_id: id.to_owned(),
                    restore_labels: completion.labels.clone(),
                    labels: completion.labels,
                    failed_label: Some(label.to_owned()),
                    kind: FailureKind::ApplyFailed,
                };
                restore_after_failure(app, &failure);
                Err(error)
            } else {
                if matches!(completion.operation, Operation::Window(_)) {
                    emit_finished(app, &completion.labels, id, true);
                }
                Ok(())
            }
        }
        Progress::Failed(failure) => {
            restore_after_failure(app, &failure);
            Ok(())
        }
    }
}

fn apply_completion(
    app: &tauri::AppHandle,
    completion: Completion,
) -> crate::error::BridgeResult<()> {
    match completion.operation {
        Operation::Quit => {
            crate::close_media_viewers(app, None, None);
            finish_quit(app);
        }
        Operation::Switch => {
            // The waiter owns account-switch teardown so callers cannot mutate
            // binding state until it has observed successful completion.
        }
        Operation::Update => {
            // Update preparation owns final exit; acknowledgements only persist drafts.
        }
        Operation::Window(action) => {
            for label in completion.labels {
                let Some(window) = app.get_webview_window(&label) else {
                    crate::close_media_viewers_for_parent(app, &label);
                    continue;
                };
                if label == crate::tray::MAIN {
                    crate::startup::background_main(app)?;
                    show_close_notice_once(app);
                } else {
                    match action {
                        Action::Close => window.destroy().map_err(|_| {
                            crate::error::BridgeError::new(
                                "window",
                                "Could not close the composer window.",
                            )
                        })?,
                        Action::Collapse => window.hide().map_err(|_| {
                            crate::error::BridgeError::new(
                                "window",
                                "Could not collapse the conversation panel.",
                            )
                        })?,
                        Action::Quit => unreachable!("quit uses its own operation"),
                    }
                }
                if label != crate::tray::MAIN {
                    crate::close_media_viewers_for_parent(app, &label);
                }
            }
        }
    }
    Ok(())
}

fn finish_quit(app: &tauri::AppHandle) {
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        handle.state::<crate::AppState>().close_session().await;
        crate::heads_runtime::clear_on_exit(&handle);
        let state = handle.state::<crate::AppState>();
        state
            .allow_exit
            .store(true, std::sync::atomic::Ordering::Release);
        handle.exit(0);
    });
}

fn failure_dialog(failure: &Failure) -> Option<(&'static str, &'static str)> {
    if failure.kind == FailureKind::SendUnfinished {
        if matches!(failure.operation, Operation::Window(_)) {
            return None;
        }
        return Some(("Peppy stayed open", failure.message()));
    }
    Some(("Drafts were not closed", failure.message()))
}

fn restore_after_failure(app: &tauri::AppHandle, failure: &Failure) {
    if failure.operation == Operation::Update {
        let _ = release_topology(app, &failure.request_id);
        restore_update_state(app, &failure.labels, &failure.request_id);
        return;
    }
    if failure.operation == Operation::Quit {
        app.state::<crate::AppState>()
            .quit_requested
            .store(false, std::sync::atomic::Ordering::Release);
    }
    let _ = release_topology(app, &failure.request_id);
    let mut restored = false;
    for label in &failure.restore_labels {
        if label == crate::tray::MAIN {
            crate::tray::show_main(app);
            restored = true;
        } else if let Some(window) = app.get_webview_window(label) {
            let _ = crate::window_chrome::recover_window(&window);
            restored = true;
        }
    }
    if !restored {
        crate::tray::show_main(app);
    }
    emit_finished(app, &failure.labels, &failure.request_id, false);
    if let Some((title, message)) = failure_dialog(failure) {
        crate::dialogs::inform(app, title, message);
    }
    let _ = app.emit(crate::STATE_EVENT, ());
}

fn restore_update_state(app: &tauri::AppHandle, labels: &BTreeSet<String>, id: &str) {
    emit_finished(app, labels, id, false);
    let _ = app.emit(crate::STATE_EVENT, ());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(milliseconds: u64) -> Instant {
        Instant::now() + Duration::from_millis(milliseconds)
    }

    /// What a refusal does, through the coordinator and the same decision `acknowledge` feeds it.
    fn refusal_outcome(operation: Operation, revoked: bool, reason: Option<&str>) -> Progress {
        let mut coordinator = Coordinator::default();
        let started = coordinator
            .begin_at(operation, ["composer-a".to_owned()], TIMEOUT, at(0))
            .unwrap();
        let accepted = acknowledgement_accepted(revoked, false);
        coordinator
            .acknowledge_at(&started.request.id, "composer-a", accepted, at(1), reason)
            .unwrap()
    }

    const ALL_OPERATIONS: [Operation; 5] = [
        Operation::Window(Action::Close),
        Operation::Window(Action::Collapse),
        Operation::Quit,
        Operation::Switch,
        Operation::Update,
    ];

    #[test]
    fn revoked_window_refusal_never_vetoes_any_lifecycle_action() {
        for operation in ALL_OPERATIONS {
            for reason in [None, Some("send"), Some("other")] {
                assert!(
                    matches!(
                        refusal_outcome(operation, true, reason),
                        Progress::Complete(_)
                    ),
                    "{operation:?} reason {reason:?} must not be vetoed by a revoked window"
                );
            }
        }
    }

    #[test]
    fn unrevoked_refusal_keeps_every_veto_as_before() {
        for operation in ALL_OPERATIONS {
            assert!(
                matches!(refusal_outcome(operation, false, None), Progress::Failed(_)),
                "{operation:?} without a reason keeps its veto"
            );
        }
        for operation in [Operation::Window(Action::Close), Operation::Quit] {
            assert!(matches!(
                refusal_outcome(operation, false, Some("send")),
                Progress::Failed(failure) if failure.kind == FailureKind::SendUnfinished
            ));
        }
    }

    #[test]
    fn failure_dialog_distinguishes_send_failures() {
        for operation in [
            Operation::Window(Action::Close),
            Operation::Quit,
            Operation::Switch,
        ] {
            for kind in [
                FailureKind::Rejected,
                FailureKind::SendUnfinished,
                FailureKind::TimedOut,
                FailureKind::EmitFailed,
                FailureKind::ApplyFailed,
            ] {
                let failure = Failure {
                    operation,
                    request_id: String::new(),
                    labels: BTreeSet::new(),
                    restore_labels: BTreeSet::new(),
                    failed_label: None,
                    kind,
                };
                let expected = if kind == FailureKind::SendUnfinished {
                    if matches!(operation, Operation::Window(_)) {
                        None
                    } else {
                        Some(("Peppy stayed open", SEND_UNFINISHED_MESSAGE))
                    }
                } else {
                    Some(("Drafts were not closed", failure.message()))
                };
                assert_eq!(failure_dialog(&failure), expected);
            }
        }
    }

    #[test]
    fn send_unfinished_copy_is_accurate_and_non_final() {
        let message = SEND_UNFINISHED_MESSAGE;
        for final_wording in [
            "was not sent",
            "wasn't sent",
            "not sent",
            "failed",
            "did not send",
            "is still sending or was not sent",
        ] {
            assert!(
                !message.contains(final_wording),
                "send-unknown copy must not claim final non-delivery: {final_wording}"
            );
        }
        assert!(message.contains("may still be sending"));
        assert!(message.contains("may have been submitted"));
        assert!(message.contains("Check the conversation for its status"));
        assert!(message.contains("then try again"));
    }

    #[test]
    fn collapse_pending_only_tracks_unanswered_collapse_targets() {
        let now = at(0);
        let mut coordinator = Coordinator::default();
        assert!(!coordinator.collapse_pending("main"));
        let started = coordinator
            .begin_at(
                Operation::Window(Action::Collapse),
                ["main".to_owned(), "panel".to_owned()],
                TIMEOUT,
                now,
            )
            .unwrap();
        assert!(coordinator.collapse_pending("main"));
        assert!(coordinator.collapse_pending("panel"));
        assert!(!coordinator.collapse_pending("other"));
        assert_eq!(
            coordinator
                .acknowledge_at(&started.request.id, "main", true, now, None)
                .unwrap(),
            Progress::Pending
        );
        assert!(!coordinator.collapse_pending("main"));
        assert!(coordinator.collapse_pending("panel"));
        coordinator.cancel(&started.request.id, FailureKind::Rejected, None);
        let started = coordinator
            .begin_at(
                Operation::Window(Action::Close),
                ["main".to_owned()],
                TIMEOUT,
                now,
            )
            .unwrap();
        assert!(!coordinator.collapse_pending("main"));
        coordinator.cancel(&started.request.id, FailureKind::Rejected, None);
    }

    #[test]
    fn negative_acknowledgement_classifies_send_reason() {
        for (reason, kind) in [
            (Some("send"), FailureKind::SendUnfinished),
            (Some("other"), FailureKind::Rejected),
            (None, FailureKind::Rejected),
        ] {
            let now = at(0);
            let mut coordinator = Coordinator::default();
            let started = coordinator
                .begin_at(Operation::Quit, ["main".to_owned()], TIMEOUT, now)
                .unwrap();
            let Progress::Failed(failure) = coordinator
                .acknowledge_at(&started.request.id, "main", false, now, reason)
                .unwrap()
            else {
                panic!("expected failure")
            };
            assert_eq!(failure.kind, kind);
        }
    }

    #[tokio::test]
    async fn completion_preserves_original_targets_and_operation() {
        let now = at(0);
        let mut coordinator = Coordinator::default();
        let mut started = coordinator
            .begin_at(
                Operation::Window(Action::Close),
                ["composer-a".to_owned(), "composer-b".to_owned()],
                Duration::from_secs(1),
                now,
            )
            .unwrap();

        assert_eq!(
            coordinator
                .acknowledge_at(&started.request.id, "composer-b", true, now, None)
                .unwrap(),
            Progress::Pending
        );
        assert_eq!(
            started.done.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        );
        let Progress::Complete(completion) = coordinator
            .acknowledge_at(&started.request.id, "composer-a", true, now, None)
            .unwrap()
        else {
            panic!("the final acknowledgement must complete the transaction");
        };
        assert_eq!(completion.operation, Operation::Window(Action::Close));
        assert_eq!(
            completion.labels,
            BTreeSet::from(["composer-a".to_owned(), "composer-b".to_owned()])
        );
        assert_eq!(started.done.await.unwrap().unwrap(), completion);
    }

    #[tokio::test]
    async fn failure_aborts_waiter_without_waiting_for_other_windows() {
        let now = at(0);
        let mut coordinator = Coordinator::default();
        let started = coordinator
            .begin_at(
                Operation::Switch,
                ["main".to_owned(), "composer-a".to_owned()],
                Duration::from_secs(1),
                now,
            )
            .unwrap();

        let Progress::Failed(failure) = coordinator
            .acknowledge_at(&started.request.id, "composer-a", false, now, None)
            .unwrap()
        else {
            panic!("a negative acknowledgement must abort the transaction");
        };
        assert_eq!(failure.kind, FailureKind::Rejected);
        assert_eq!(failure.failed_label.as_deref(), Some("composer-a"));
        assert_eq!(started.done.await.unwrap().unwrap_err(), failure);
        assert!(!coordinator.is_pending());
    }

    #[tokio::test]
    async fn overdue_ack_is_rejected_before_timer_wakes() {
        let now = at(0);
        let mut coordinator = Coordinator::default();
        let started = coordinator
            .begin_at(
                Operation::Quit,
                ["main".to_owned()],
                Duration::from_millis(10),
                now,
            )
            .unwrap();

        let Progress::Failed(failure) = coordinator
            .acknowledge_at(
                &started.request.id,
                "main",
                true,
                now + Duration::from_millis(11),
                None,
            )
            .unwrap()
        else {
            panic!("an overdue acknowledgement must fail the transaction");
        };
        assert_eq!(failure.kind, FailureKind::TimedOut);
        assert_eq!(started.done.await.unwrap().unwrap_err(), failure);
    }

    #[tokio::test]
    async fn stale_timer_cannot_expire_a_new_request() {
        let now = at(0);
        let mut coordinator = Coordinator::default();
        let first = coordinator
            .begin_at(
                Operation::Window(Action::Close),
                ["main".to_owned()],
                Duration::from_millis(10),
                now,
            )
            .unwrap();
        coordinator.cancel(&first.request.id, FailureKind::EmitFailed, None);
        let second = coordinator
            .begin_at(
                Operation::Quit,
                ["main".to_owned()],
                Duration::from_secs(1),
                now,
            )
            .unwrap();

        assert!(coordinator
            .expire(&first.request.id, now + Duration::from_millis(11))
            .is_none());
        assert!(coordinator.is_pending());
        assert_eq!(
            coordinator
                .acknowledge_at(&second.request.id, "main", true, now, None)
                .unwrap(),
            Progress::Complete(Completion {
                operation: Operation::Quit,
                labels: BTreeSet::from(["main".to_owned()]),
            })
        );
    }

    #[test]
    fn rejects_busy_unknown_and_duplicate_acknowledgements() {
        let now = at(0);
        let mut coordinator = Coordinator::default();
        let started = coordinator
            .begin_at(
                Operation::Quit,
                ["main".to_owned(), "composer-a".to_owned()],
                Duration::from_secs(1),
                now,
            )
            .unwrap();
        assert!(coordinator
            .begin_at(
                Operation::Quit,
                ["main".to_owned()],
                Duration::from_secs(1),
                now,
            )
            .is_err());
        assert!(coordinator
            .acknowledge_at("old", "main", true, now, None)
            .is_err());
        assert!(coordinator
            .acknowledge_at(&started.request.id, "unknown", true, now, None)
            .is_err());
        assert_eq!(
            coordinator
                .acknowledge_at(&started.request.id, "main", true, now, None)
                .unwrap(),
            Progress::Pending
        );
        assert!(coordinator
            .acknowledge_at(&started.request.id, "main", true, now, None)
            .is_err());
    }

    #[tokio::test]
    async fn emit_failure_cancels_the_pending_transaction() {
        let now = at(0);
        let mut coordinator = Coordinator::default();
        let started = coordinator
            .begin_at(
                Operation::Window(Action::Close),
                ["composer-a".to_owned()],
                TIMEOUT,
                now,
            )
            .unwrap();
        let failure = coordinator
            .cancel(
                &started.request.id,
                FailureKind::EmitFailed,
                Some("composer-a".to_owned()),
            )
            .unwrap();
        assert_eq!(failure.kind, FailureKind::EmitFailed);
        assert_eq!(started.done.await.unwrap().unwrap_err(), failure);
        assert!(!coordinator.is_pending());
    }

    #[test]
    fn failure_restores_only_unacknowledged_targets() {
        let now = at(0);
        let mut coordinator = Coordinator::default();
        let started = coordinator
            .begin_at(
                Operation::Quit,
                ["main".to_owned(), "composer-a".to_owned()],
                Duration::from_secs(1),
                now,
            )
            .unwrap();
        assert_eq!(
            coordinator
                .acknowledge_at(&started.request.id, "main", true, now, None)
                .unwrap(),
            Progress::Pending
        );
        let Progress::Failed(failure) = coordinator
            .acknowledge_at(&started.request.id, "composer-a", false, now, None)
            .unwrap()
        else {
            panic!("negative acknowledgement must fail");
        };
        assert_eq!(failure.labels.len(), 2);
        assert_eq!(
            failure.restore_labels,
            BTreeSet::from(["composer-a".to_owned()])
        );
    }

    #[test]
    fn topology_gate_rejects_switch_during_window_creation_and_new_windows_during_switch() {
        let mut gate = TopologyGate {
            creators: 1,
            ..Default::default()
        };
        assert!(gate.reserve("switch".into(), Operation::Switch).is_err());
        gate.creators = 0;
        gate.reserve("switch".into(), Operation::Switch).unwrap();
        assert!(gate.blocked());
        assert!(gate.reserve("quit".into(), Operation::Quit).is_err());
        assert!(gate.release("switch"));
        assert!(!gate.blocked());
    }

    #[test]
    fn topology_gate_rejects_a_second_update_admission_until_the_first_releases() {
        let mut gate = TopologyGate::default();
        gate.reserve("first-update".into(), Operation::Update)
            .unwrap();
        assert!(gate
            .reserve("second-update".into(), Operation::Update)
            .is_err());
        assert!(gate.release("first-update"));
        assert!(gate
            .reserve("second-update".into(), Operation::Update)
            .is_ok());
    }

    #[test]
    fn native_close_policy_distinguishes_main_panel_and_composer() {
        assert_eq!(
            close_operation(true, true, false),
            Operation::Window(Action::Close)
        );
        assert_eq!(close_operation(true, false, false), Operation::Quit);
        assert_eq!(
            close_operation(false, true, true),
            Operation::Window(Action::Collapse)
        );
        assert_eq!(
            close_operation(false, true, false),
            Operation::Window(Action::Close)
        );
    }

    #[test]
    fn close_notice_copy_and_flag_are_pinned() {
        assert_eq!(CLOSE_NOTICE_TITLE, "Peppy is still running");
        assert!(CLOSE_NOTICE_MACOS.contains("menu bar"));
        assert!(CLOSE_NOTICE_OTHER.contains("notification area"));
        assert!(should_show_close_notice(false, true, false));
        assert!(!should_show_close_notice(true, true, false));
        assert!(!should_show_close_notice(false, false, false));
        assert!(!should_show_close_notice(false, true, true));
    }

    #[tokio::test]
    async fn empty_switch_completes_immediately() {
        let now = at(0);
        let mut coordinator = Coordinator::default();
        let started = coordinator
            .begin_at(Operation::Switch, Vec::<String>::new(), TIMEOUT, now)
            .unwrap();
        assert_eq!(
            started.done.await.unwrap().unwrap(),
            Completion {
                operation: Operation::Switch,
                labels: BTreeSet::new(),
            }
        );
        assert!(!coordinator.is_pending());
    }

    #[tokio::test]
    async fn update_flush_rejects_one_window_without_completing_the_other() {
        let now = at(0);
        let mut coordinator = Coordinator::default();
        let started = coordinator
            .begin_at(
                Operation::Update,
                ["main".to_owned(), "composer-a".to_owned()],
                TIMEOUT,
                now,
            )
            .unwrap();
        assert_eq!(
            coordinator
                .acknowledge_at(&started.request.id, "main", true, now, None)
                .unwrap(),
            Progress::Pending
        );
        let Progress::Failed(failure) = coordinator
            .acknowledge_at(&started.request.id, "composer-a", false, now, None)
            .unwrap()
        else {
            panic!("a negative update draft acknowledgement must abort preparation");
        };
        assert_eq!(failure.operation, Operation::Update);
        assert_eq!(
            failure.restore_labels,
            BTreeSet::from(["composer-a".to_owned()])
        );
        assert!(started.done.await.unwrap().is_err());
    }

    #[test]
    fn update_flush_eligibility_ends_after_that_window_acknowledges() {
        let now = at(0);
        let mut coordinator = Coordinator::default();
        let started = coordinator
            .begin_at(
                Operation::Update,
                ["main".to_owned(), "composer-a".to_owned()],
                TIMEOUT,
                now,
            )
            .unwrap();
        assert!(coordinator.update_flush_pending("main"));
        assert!(!coordinator.update_flush_pending("unknown"));
        assert_eq!(
            coordinator
                .acknowledge_at(&started.request.id, "main", true, now, None)
                .unwrap(),
            Progress::Pending
        );
        assert!(!coordinator.update_flush_pending("main"));
        assert!(coordinator.update_flush_pending("composer-a"));
    }
}
