//! Always-on desktop diagnostics log, the counterpart of Android's `DiagnosticsLog`. Records are
//! numbers only (no identifiers, content or values derived from user data), bounded and validated; the writer
//! lives in `recorder.rs`. Other modules record through `record`, which costs one atomic load while
//! no log is installed. Sharing is separate: see `upload.rs`.

pub(crate) mod drafts;
pub(crate) mod otlp;
mod recorder;
pub(crate) mod spool;
#[cfg(test)]
mod tests;
pub(crate) mod upload;

use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use peppy_client_core::{DatabaseFault, DatabaseFaultKind, LiveTypingCause};
use serde::Serialize;
use tauri::Manager;

use crate::error::{BridgeError, BridgeResult};
use crate::sync::blocking;
use recorder::{DiagnosticsLog, Failure, StagedExport, Status, MAX_TOTAL_BYTES};

pub const EVENT_DIAGNOSTIC_STATE: u32 = 24;
pub const EVENT_LIVE_TYPING: u32 = 29;
pub const EVENT_LIVE_SOCKET: u32 = 30;
pub const EVENT_TYPING_SEND: u32 = 31;
pub const EVENT_TYPING_INBOUND: u32 = 32;
pub const EVENT_HEAD_TYPING: u32 = 33;
pub const EVENT_DATABASE_FAULT: u32 = 36;
pub const EVENT_SESSION_START: u32 = 38;

pub const FIELD_DELAY_MS: u32 = 4;
pub const FIELD_ATTEMPT: u32 = 5;
pub const FIELD_COUNT: u32 = 19;
pub const FIELD_OUTCOME: u32 = 28;
pub const FIELD_REASON: u32 = 29;
pub const FIELD_DROPPED: u32 = 34;
pub const FIELD_ENABLED: u32 = 35;
pub const FIELD_SQLITE_CODE: u32 = 70;
pub const FIELD_SITE: u32 = 71;
pub const FIELD_LINE: u32 = 72;
pub const FIELD_AGE_MS: u32 = 73;
pub const FIELD_WALL_CLOCK_MS: u32 = 75;

/// `reason` values of event 30 (`live_socket`).
pub mod live_socket_reason {
    pub const CONNECTING: i64 = 1;
    pub const HELLO_OK: i64 = 2;
    pub const HELLO_REJECTED: i64 = 3;
    pub const CONNECT_FAILED: i64 = 4;
    pub const CLOSED: i64 = 5;
    /// Carries `FIELD_DELAY_MS` and `FIELD_ATTEMPT`.
    pub const BACKOFF: i64 = 6;
    pub const CONTEXT_WAKE: i64 = 7;
    pub const TYPING_ENABLED: i64 = 8;
    pub const TYPING_NO_CONTEXT: i64 = 9;
    pub const TYPING_DISABLED: i64 = 10;
    pub const SUSPEND_DETECTED: i64 = 11;
}

/// `outcome` values of event 31 (`typing_send`).
pub mod typing_send_outcome {
    pub const SEALED: i64 = 1;
    pub const NOT_SEALED: i64 = 2;
    pub const NO_TARGET: i64 = 3;
    pub const TRANSMIT_REFUSED: i64 = 4;
    pub const NOT_CURRENT: i64 = 5;
}

/// `outcome` values of event 32 (`typing_inbound`).
pub mod typing_inbound_outcome {
    pub const DISPLAY_STARTED: i64 = 1;
    pub const DISPLAY_STOPPED: i64 = 2;
    pub const REPLY_SENT: i64 = 3;
    /// Carries `FIELD_COUNT`.
    pub const FOLLOW_UPS_SENT: i64 = 4;
    pub const NOTHING: i64 = 5;
    pub const NOT_CURRENT: i64 = 6;
    pub const REPLY_REFUSED: i64 = 7;
}

/// `outcome` values of event 33 (`head_typing`).
pub mod head_typing_outcome {
    pub const HIDDEN: i64 = 0;
    pub const SHOWN: i64 = 1;
}

const DIRECTORY: &str = "diagnostics";
/// The retired recording switch. Read once to migrate Auto-share state, then removed.
const LEGACY_PREFERENCE_FILE: &str = "enabled";
/// Marks the Auto-share stream that the stored grant belongs to. Exists only while Auto-share is on.
const AUTO_SHARE_STREAM_FILE: &str = "auto_share_stream";
/// Prefix of a current marker. A marker without it was written before the prefix existed.
const AUTO_SHARE_STREAM_PREFIX: &str = "v2:";

static ACTIVE: OnceLock<DiagnosticsLog> = OnceLock::new();
static SESSION: OnceLock<u64> = OnceLock::new();
static STARTED: OnceLock<Instant> = OnceLock::new();

/// Records seen by a test capture on this thread: the event code and its `(field, value)` pairs.
#[cfg(test)]
pub(crate) type Captured = Vec<(u32, Vec<(u32, i64)>)>;

#[cfg(test)]
thread_local! {
    static CAPTURE: std::cell::RefCell<Option<Captured>> = const { std::cell::RefCell::new(None) };
    static CAPTURE_LINES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Keeps this thread's capture on. Dropping it, including while a test panics, turns the capture off.
#[cfg(test)]
pub(crate) struct CaptureGuard;

#[cfg(test)]
impl Drop for CaptureGuard {
    fn drop(&mut self) {
        CAPTURE.with(|slot| *slot.borrow_mut() = None);
        CAPTURE_LINES.with(|slot| slot.borrow_mut().clear());
    }
}

/// Turns recording on for the current thread only, so other tests see it off.
#[cfg(test)]
pub(crate) fn start_capture() -> CaptureGuard {
    CAPTURE.with(|slot| *slot.borrow_mut() = Some(Vec::new()));
    CAPTURE_LINES.with(|slot| slot.borrow_mut().clear());
    drafts::reset_capture_throttle();
    CaptureGuard
}

/// Ends this thread's capture and returns the actual formatted records.
#[cfg(test)]
pub(crate) fn finish_capture_lines(guard: CaptureGuard) -> Vec<String> {
    let lines = CAPTURE_LINES.with(|slot| std::mem::take(&mut *slot.borrow_mut()));
    drop(guard);
    lines
}

/// Ends the capture and returns what it recorded.
#[cfg(test)]
pub(crate) fn finish_capture(guard: CaptureGuard) -> Captured {
    let records = CAPTURE
        .with(|slot| slot.borrow_mut().take())
        .unwrap_or_default();
    drop(guard);
    records
}

/// Whether recording is on. One atomic load when no log is installed or it is off.
pub fn enabled() -> bool {
    #[cfg(test)]
    if CAPTURE.with(|slot| slot.borrow().is_some()) {
        return true;
    }
    ACTIVE.get().is_some_and(DiagnosticsLog::enabled)
}

fn recording_generation() -> Option<u64> {
    #[cfg(test)]
    if CAPTURE.with(|slot| slot.borrow().is_some()) {
        return Some(0);
    }
    ACTIVE
        .get()
        .filter(|log| log.enabled())
        .map(DiagnosticsLog::generation)
}

/// Records the last SQLite failure converted on this thread, if one was present.
pub fn record_database_fault(fault: Option<DatabaseFault>) {
    if !enabled() {
        return;
    }
    let Some(fault) = fault else {
        record(EVENT_DATABASE_FAULT, &[(FIELD_REASON, 0)]);
        return;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0);
    let mut fields = vec![(FIELD_REASON, fault.kind as i64)];
    if let Some(code) = fault.sqlite_extended_code {
        fields.push((FIELD_SQLITE_CODE, i64::from(code)));
    }
    fields.extend([
        (FIELD_SITE, i64::from(fault.site)),
        (FIELD_LINE, i64::from(fault.line)),
        (
            FIELD_AGE_MS,
            now.saturating_sub(fault.recorded_at_ms).max(0),
        ),
    ]);
    record(EVENT_DATABASE_FAULT, &fields);
}

/// Records `event` with `fields` (`(field code, value)` pairs). Returns immediately when recording
/// is off; never blocks or panics.
pub fn record(event: u32, fields: &[(u32, i64)]) {
    record_traced(event, 0, fields);
}

fn record_traced(event: u32, trace: u64, fields: &[(u32, i64)]) {
    #[cfg(test)]
    if CAPTURE.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(records) = slot.as_mut() else {
            return false;
        };
        records.push((event, fields.to_vec()));
        CAPTURE_LINES.with(|lines| {
            lines.borrow_mut().push(format_traced_record(
                event,
                session_token(),
                elapsed_ms(),
                trace,
                fields,
            ));
        });
        true
    }) {
        return;
    }
    if let Some(log) = ACTIVE.get() {
        record_traced_to(log, event, trace, fields);
    }
}

#[cfg(test)]
fn record_to(log: &DiagnosticsLog, event: u32, fields: &[(u32, i64)]) {
    record_traced_to(log, event, 0, fields);
}

fn record_traced_to(log: &DiagnosticsLog, event: u32, trace: u64, fields: &[(u32, i64)]) {
    if !log.enabled() {
        return;
    }
    log.accept(format_traced_record(
        event,
        session_token(),
        elapsed_ms(),
        trace,
        fields,
    ));
}

#[cfg(test)]
fn format_record(event: u32, session: u64, timestamp_ms: u64, fields: &[(u32, i64)]) -> String {
    format_traced_record(event, session, timestamp_ms, 0, fields)
}

fn format_traced_record(
    event: u32,
    session: u64,
    timestamp_ms: u64,
    trace: u64,
    fields: &[(u32, i64)],
) -> String {
    let mut line =
        format!("event={event} session={session} timestamp_ms={timestamp_ms} trace={trace}");
    for (code, value) in fields {
        let _ = write!(line, " {code}={value}");
    }
    line
}

/// Random per-process token: correlates records within one run and is included in exports.
fn session_token() -> u64 {
    *SESSION.get_or_init(|| (uuid::Uuid::new_v4().as_u128() as u64 >> 1).max(1))
}

/// Monotonic milliseconds since the first call (pinned to startup by `install`).
fn elapsed_ms() -> u64 {
    let started = *STARTED.get_or_init(Instant::now);
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Creates the recorder under the app's local data directory and starts it. Recording is always
/// on and reads no setting; the writer creates files on its first record.
pub fn install(app: &tauri::AppHandle) {
    if ACTIVE.get().is_some() {
        return;
    }
    let Ok(local) = app.path().app_local_data_dir() else {
        return;
    };
    let _ = elapsed_ms();
    let log = DiagnosticsLog::new(
        local.join(DIRECTORY),
        header(&app.package_info().version.to_string()),
    );
    start_recording(&log);
    log.spawn_worker();
    let _ = ACTIVE.set(log);
}

/// Turns recording on and records the session start. Recording has no user setting.
pub(super) fn start_recording(log: &DiagnosticsLog) {
    log.set_enabled(true);
    record_session_start(log);
}

pub(super) fn record_session_start(log: &DiagnosticsLog) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0);
    record_traced_to(log, EVENT_SESSION_START, 0, &[(FIELD_WALL_CLOCK_MS, now)]);
}

/// Reads the legacy preference, then removes it whatever the outcome. `None` when absent, `Some(true)`
/// for the bytes `1`, and `Some(false)` for any other content.
pub(super) fn take_legacy_preference(directory: &Path) -> Option<bool> {
    let legacy = fs::read(directory.join(LEGACY_PREFERENCE_FILE))
        .ok()
        .map(|bytes| bytes == b"1");
    let _ = remove_legacy_preference(directory);
    legacy
}

pub(super) fn legacy_preference_present(directory: &Path) -> bool {
    directory.join(LEGACY_PREFERENCE_FILE).exists()
}

pub(super) fn remove_legacy_preference(directory: &Path) -> io::Result<()> {
    match fs::remove_file(directory.join(LEGACY_PREFERENCE_FILE)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// The Auto-share stream named by the marker. A `legacy` marker has no version prefix and is
/// trusted only together with the legacy preference.
pub(super) struct ArmedStream {
    pub(super) stream_id: String,
    pub(super) legacy: bool,
}

/// Records the stream that the stored Auto-share grant belongs to.
pub(super) fn write_auto_share_stream(directory: &Path, stream_id: &str) -> io::Result<()> {
    fs::create_dir_all(directory)?;
    let marker = format!("{AUTO_SHARE_STREAM_PREFIX}{stream_id}");
    crate::fsutil::write_private_atomic(&directory.join(AUTO_SHARE_STREAM_FILE), marker.as_bytes())
}

/// The stream recorded by `write_auto_share_stream`, or `None` when it is absent or unreadable.
pub(super) fn read_auto_share_stream(directory: &Path) -> Option<ArmedStream> {
    let text = fs::read_to_string(directory.join(AUTO_SHARE_STREAM_FILE)).ok()?;
    if let Some(stream_id) = text.strip_prefix(AUTO_SHARE_STREAM_PREFIX) {
        return Some(ArmedStream {
            stream_id: stream_id.to_owned(),
            legacy: false,
        });
    }
    Some(ArmedStream {
        stream_id: text,
        legacy: true,
    })
}

pub(super) fn remove_auto_share_stream_if_present(directory: &Path) -> io::Result<()> {
    match fs::remove_file(directory.join(AUTO_SHARE_STREAM_FILE)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Header line of every export, written by the desktop app. Lists the events, fields and reason
/// tables that the Android header also uses, so both exports read the same way.
fn header(version: &str) -> String {
    let mut header = format!("schema=2 platform=desktop version={}", version);
    header.push_str(" events=24:diagnostic_state,29:live_typing(reason=cause,count=delta),30:live_socket,31:typing_send,32:typing_inbound,33:head_typing,36:database_fault(reason=kind),37:draft,38:session_start");
    header.push_str(
        " fields=4:delay_ms,5:attempt,19:count,28:outcome,29:reason,34:dropped,35:enabled,70:sqlite_code,71:site,72:line,73:age_ms,74:draft_stage,75:wall_clock_ms",
    );
    header.push_str(" live_socket_reasons=1:connecting,2:hello_ok,3:hello_rejected,4:connect_failed,5:closed,6:backoff,7:context_wake,8:typing_enabled,9:typing_no_context,10:typing_disabled,11:suspend_detected");
    header.push_str(
        " typing_send_outcomes=1:sealed,2:not_sealed,3:no_target,4:transmit_refused,5:not_current",
    );
    header.push_str(" typing_inbound_outcomes=1:display_started,2:display_stopped,3:reply_sent,4:follow_ups_sent,5:nothing,6:not_current,7:reply_refused");
    header.push_str(" head_typing_outcomes=0:hidden,1:shown");
    drafts::append_legend(&mut header);
    append_core_cause_table(&mut header);
    header.push_str(" database_fault_kinds=0:none");
    for kind in DatabaseFaultKind::ALL {
        let _ = write!(header, ",{}:{}", kind as u16, kind.name());
    }
    header
}

/// Appends `live_typing_causes=code:name,...` in code order, from every cause the core exposes.
fn append_core_cause_table(header: &mut String) {
    header.push_str(" live_typing_causes=");
    for (index, cause) in LiveTypingCause::ALL.iter().enumerate() {
        if index > 0 {
            header.push(',');
        }
        let _ = write!(header, "{}:{}", *cause as u16, cause.name());
    }
}

#[cfg(test)]
mod header_tests {
    use super::*;

    #[test]
    fn session_start_records_wall_clock() {
        let directory = tempfile::tempdir().unwrap();
        let log = DiagnosticsLog::new(directory.path().to_path_buf(), header("test"));
        log.set_auto_share_active(true);
        log.set_enabled(true);
        record_session_start(&log);
        log.process_pending();
        let lines = log.peek_spool_batch();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].starts_with("event=38 "));
        assert!(lines[0].contains(" 75="));
    }

    #[test]
    fn live_typing_causes_lists_every_core_cause_in_code_order() {
        let header = header("test");
        let listed = header
            .split_once(" live_typing_causes=")
            .map(|(_, rest)| rest.split(' ').next().unwrap_or_default())
            .expect("header carries the core cause table");
        let expected: Vec<String> = LiveTypingCause::ALL
            .iter()
            .map(|cause| format!("{}:{}", *cause as u16, cause.name()))
            .collect();
        assert_eq!(listed, expected.join(","));
        let codes: Vec<u16> = LiveTypingCause::ALL
            .iter()
            .map(|cause| *cause as u16)
            .collect();
        assert!(codes.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(listed.starts_with("1:seal_started,2:seal_stopped,"));
    }

    #[test]
    fn fields_lists_exactly_the_field_codes_desktop_writes() {
        let header = header("test");
        let fields = header
            .split_once(" fields=")
            .map(|(_, rest)| rest.split(' ').next().unwrap_or_default())
            .expect("header carries the field table");
        assert_eq!(
            fields,
            "4:delay_ms,5:attempt,19:count,28:outcome,29:reason,34:dropped,35:enabled,70:sqlite_code,71:site,72:line,73:age_ms,74:draft_stage,75:wall_clock_ms"
        );
    }

    #[test]
    fn database_fault_kinds_lists_every_core_kind_in_code_order() {
        let header = header("test");
        assert!(header.contains("36:database_fault(reason=kind)"));
        let listed = header
            .split_once(" database_fault_kinds=")
            .unwrap()
            .1
            .split(' ')
            .next()
            .unwrap();
        let expected = std::iter::once("0:none".to_owned())
            .chain(
                DatabaseFaultKind::ALL
                    .iter()
                    .map(|kind| format!("{}:{}", *kind as u16, kind.name())),
            )
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(listed, expected);
        assert_eq!(listed, "0:none,1:sqlite_failure,2:no_rows,3:decode,4:other");
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsState {
    pub retained_bytes: u64,
    pub limit_bytes: u64,
    pub dropped_events: u64,
    pub storage_error: bool,
    pub can_send_report: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ingest_host: Option<String>,
    pub can_auto_share: bool,
    pub auto_share_enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_share_expires_at_ms: Option<i64>,
    /// Wall-clock bounds of the retained records. Absent unless they are accurately anchored.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oldest_event_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub newest_event_at_ms: Option<i64>,
}

impl From<Status> for DiagnosticsState {
    fn from(status: Status) -> Self {
        Self {
            retained_bytes: status.retained_bytes,
            limit_bytes: MAX_TOTAL_BYTES,
            dropped_events: status.dropped,
            storage_error: status.storage_error,
            can_send_report: false,
            ingest_host: None,
            can_auto_share: false,
            auto_share_enabled: false,
            auto_share_expires_at_ms: None,
            oldest_event_at_ms: None,
            newest_event_at_ms: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsReportResult {
    pub report_id: String,
    pub received_events: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum ExportOutcome {
    Saved,
    Cancelled,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsExportResult {
    outcome: ExportOutcome,
}

fn active() -> BridgeResult<&'static DiagnosticsLog> {
    ACTIVE
        .get()
        .ok_or_else(|| BridgeError::new("diagnostics-unavailable", "Diagnostics is unavailable."))
}

pub(super) fn storage_error() -> BridgeError {
    BridgeError::new(
        "diagnostics-storage",
        "The diagnostic log could not be written. Check free space and try again.",
    )
}

fn export_error(failure: Failure) -> BridgeError {
    match failure {
        Failure::Storage => storage_error(),
        Failure::Destination => BridgeError::new(
            "diagnostics-export",
            "The diagnostic log could not be saved to that location.",
        ),
    }
}

/// `peppy-diagnostics-YYYYMMDDTHHMMSSZ.log.txt`, in UTC.
fn export_file_name() -> String {
    let now = time::OffsetDateTime::now_utc();
    format!(
        "peppy-diagnostics-{:04}{:02}{:02}T{:02}{:02}{:02}Z.log.txt",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    )
}

/// Removes a staged snapshot the user did not save, off the async workers.
async fn discard_staged(log: &'static DiagnosticsLog, staged: StagedExport) {
    let _ = blocking(move || {
        log.discard_staged(staged);
        Ok(())
    })
    .await;
}

#[tauri::command]
pub async fn get_diagnostics_state(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, crate::AppState>,
) -> BridgeResult<DiagnosticsState> {
    let _operation = crate::admit_update_operation(&state)?;
    crate::require_main(window.label())?;
    let is_hosted = upload::session_grant_context(&state)
        .await
        .is_some_and(|ctx| ctx.is_hosted);
    Ok(upload::global()
        .state(active()?, &*state.store, is_hosted)
        .await)
}

#[tauri::command]
pub async fn clear_diagnostics_log(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, crate::AppState>,
) -> BridgeResult<DiagnosticsState> {
    let _operation = crate::admit_update_operation(&state)?;
    crate::require_main(window.label())?;
    let is_hosted = upload::session_grant_context(&state)
        .await
        .is_some_and(|ctx| ctx.is_hosted);
    upload::global()
        .clear_logs(active()?, &*state.store, is_hosted)
        .await
}

/// Uploads the retained records once, tagged with the selected category. No credentials are sent.
#[tauri::command]
pub async fn send_diagnostics_report(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, crate::AppState>,
    category: peppy_hosted_api::diagnostics::DiagnosticCategory,
) -> BridgeResult<DiagnosticsReportResult> {
    let _operation = crate::admit_update_operation(&state)?;
    crate::require_main(window.label())?;
    upload::global().send_report(active()?, category).await
}

/// Turns the 7-day Hosted Auto-share on or off. Turning it on mints a grant; recording is unchanged.
#[tauri::command]
pub async fn set_diagnostics_auto_share(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, crate::AppState>,
    enabled: bool,
) -> BridgeResult<DiagnosticsState> {
    let _operation = crate::admit_update_operation(&state)?;
    crate::require_main(window.label())?;
    upload::global()
        .set_auto_share(
            active()?,
            &*state.store,
            || upload::session_grant_context(&state),
            enabled,
        )
        .await
}

/// Ends Auto-share for sign-out or a lost session. Discards queued uploads and the grant, keeps the
/// retained records, and keeps recording. Writes nothing when no grant is stored.
pub async fn wipe_auto_share_on_lifecycle_end(store: &dyn crate::secure_store::SecretStore) {
    match ACTIVE.get() {
        Some(log) => upload::global().wipe_on_lifecycle_end(log, store).await,
        None => wipe_grant_without_log(store),
    }
}

/// Explicit device removal (unenrollment, device revocation, vault replacement): ends Auto-share
/// and clears the retained records. Recording continues for the next context.
pub(crate) async fn wipe_on_device_removal(store: &dyn crate::secure_store::SecretStore) {
    match ACTIVE.get() {
        Some(log) => upload::global().wipe_on_device_removal(log, store).await,
        None => wipe_grant_without_log(store),
    }
}

/// Removes a stored grant when no log is installed. Leaves empty storage untouched.
fn wipe_grant_without_log(store: &dyn crate::secure_store::SecretStore) {
    if matches!(
        upload::stored_grant_presence(store),
        upload::StoredGrantPresence::Present
    ) {
        let _ = store.delete(upload::GRANT_ACCOUNT);
    }
}

/// Interval between spool flush attempts. A failed flush waits for the next tick or its backoff.
const FLUSH_INTERVAL: Duration = Duration::from_secs(600);

/// Hydrates the stored Auto-share grant once, then drains one bounded spool batch every ten
/// minutes. Skips a tick while the app lock is being checked or its storage is unavailable.
pub fn start_background_worker(app: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        if let (Some(log), Some(state)) = (ACTIVE.get(), app.try_state::<crate::AppState>()) {
            upload::global()
                .hydrate(log, &*state.store, background_has_hosted_enrollment(&state))
                .await;
        }
        loop {
            tokio::time::sleep(FLUSH_INTERVAL).await;
            let Some(state) = app.try_state::<crate::AppState>() else {
                continue;
            };
            let gated = state.app_lock_checking.load(Ordering::Acquire)
                || !state.app_lock_storage_available.load(Ordering::Acquire);
            if gated {
                continue;
            }
            if let Some(log) = ACTIVE.get() {
                upload::global()
                    .flush_spool_if_due(
                        log,
                        &*state.store,
                        background_has_hosted_enrollment(&state),
                    )
                    .await;
            }
        }
    });
}

fn background_has_hosted_enrollment(state: &crate::AppState) -> bool {
    crate::hosted::hosted_origin().is_ok_and(|origin| upload::has_hosted_enrollment(state, &origin))
}

/// Snapshots the log first, then asks for a destination. The webview never receives a path.
#[tauri::command]
pub async fn export_diagnostics_log(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
) -> BridgeResult<DiagnosticsExportResult> {
    let _operation = crate::admit_update_operation(&state)?;
    crate::require_main(window.label())?;
    let log = active()?;
    // This export owns its snapshot until it is saved or discarded; other exports never touch it.
    let staged = upload::global()
        .with_retained_access(log, || {
            blocking(move || log.stage_export().map_err(export_error))
        })
        .await?;
    let destination =
        match crate::dialogs::save_file(&app, "Export diagnostic log", &export_file_name()).await {
            Ok(Some(destination)) => destination,
            Ok(None) => {
                discard_staged(log, staged).await;
                return Ok(DiagnosticsExportResult {
                    outcome: ExportOutcome::Cancelled,
                });
            }
            Err(error) => {
                discard_staged(log, staged).await;
                return Err(error);
            }
        };
    upload::global()
        .with_retained_access(log, || {
            blocking(move || {
                log.persist_export(staged, &destination)
                    .map_err(export_error)
            })
        })
        .await?;
    Ok(DiagnosticsExportResult {
        outcome: ExportOutcome::Saved,
    })
}
