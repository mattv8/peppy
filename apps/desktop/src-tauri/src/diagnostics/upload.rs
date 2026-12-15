//! Diagnostics upload: one-click reports and 7-day Hosted Auto-share. The controller owns the
//! validated ingest endpoint, the secure grant, the bounded spool drain and the backoff. Transport
//! is injected, so tests never open a socket. Upload requests use their own client, which never
//! records diagnostics about its own traffic.

use std::fmt;
use std::fs;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use peppy_hosted_api::diagnostics::{
    is_valid_identifier_token, DiagnosticCategory, DiagnosticsGrantRequest,
    DiagnosticsGrantResponse, AUTHENTICATED_LOGS_PATH, GRANT_ROUTE, PEPPY_DIAGNOSTICS_PROJECT,
    REPORT_LOGS_PATH,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use zeroize::{Zeroize, Zeroizing};

use super::otlp::{self, OtlpBatchKind};
use super::recorder::{DiagnosticsLog, MAX_TOTAL_BYTES};
use super::{
    disable_preference_if_present, read_auto_share_stream, record_session_start,
    remove_auto_share_stream_if_present, storage_error, write_auto_share_stream, write_preference,
    DiagnosticsReportResult, DiagnosticsState,
};
use crate::error::{BridgeError, BridgeResult};
use crate::secure_store::SecretStore;
use crate::sync::blocking;

/// Secure-store account holding the Auto-share grant. Only this module reads or writes it.
pub(crate) const GRANT_ACCOUNT: &str = "diagnostics-auto-share:v1";
const REPORT_MAX_BYTES: u64 = 320 * 1024;
const REPORT_MAX_LINES: usize = 3_000;
const RESPONSE_CAP_BYTES: usize = 64 * 1024;
const BACKOFF_STEPS: [Duration; 5] = [
    Duration::from_secs(60),
    Duration::from_secs(120),
    Duration::from_secs(240),
    Duration::from_secs(480),
    Duration::from_secs(900),
];

/// Revoked Auto-share streams, next to the `diagnostics/` directory.
const REVOKED_STREAMS_FILE: &str = "diagnostics-revoked-streams";
/// Bridge code of storage failures; the same code `storage_error` uses in `diagnostics.rs`.
const CLEANUP_RECORDED_MESSAGE: &str = "Auto-share is off and its access is revoked, but some diagnostic files could not be removed. Check free space and try again.";
const REVOCATION_UNPERSISTED_MESSAGE: &str = "Auto-share could not be fully turned off: the revocation could not be saved, so consent may remain. Check free space and try again.";
const UPLOAD_CODE: &str = "diagnostics-upload";
const AUTO_SHARE_CODE: &str = "diagnostics-auto-share";
const NOT_CONFIGURED: &str = "Diagnostics upload is not configured.";
const NO_RECORDS: &str = "No diagnostic records are retained yet.";
const REPORT_FAILED: &str = "Could not send diagnostic report.";
const HOSTED_ONLY: &str = "Auto-share is only available for Peppy Hosted accounts.";
const AUTO_SHARE_FAILED: &str = "Could not change Auto-share. Try again.";
const VERBOSE_LOCKED: &str = "Turn off Auto-share before turning off Verbose logging.";

/// An HTTPS ingest endpoint that passed `parse_ingest_url`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ValidatedIngestUrl {
    pub(crate) host: String,
    pub(crate) base_url: String,
}

/// Accepts only an HTTPS origin, optionally with a port and a path. Rejects whitespace, control
/// characters (raw or percent-encoded), userinfo, queries, fragments, IPv6 and invalid DNS names.
pub(crate) fn parse_ingest_url(raw: &str) -> Option<ValidatedIngestUrl> {
    if raw.is_empty()
        || raw
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
        || has_encoded_control(raw)
    {
        return None;
    }
    let url = url::Url::parse(raw).ok()?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let valid_host = match url.host()? {
        url::Host::Ipv4(_) => true,
        url::Host::Domain(domain) => is_valid_dns_name(domain),
        url::Host::Ipv6(_) => false,
    };
    if !valid_host {
        return None;
    }
    let host = url[url::Position::BeforeHost..url::Position::AfterPort].to_owned();
    let path = url.path().trim_end_matches('/');
    Some(ValidatedIngestUrl {
        base_url: format!("https://{host}{path}"),
        host,
    })
}

fn has_encoded_control(raw: &str) -> bool {
    let mut decoded = Vec::with_capacity(raw.len());
    let mut bytes = raw.bytes();
    while let Some(byte) = bytes.next() {
        if byte != b'%' {
            decoded.push(byte);
            continue;
        }
        let Some(value) = bytes
            .next()
            .zip(bytes.next())
            .and_then(|(a, b)| hex_pair(a, b))
        else {
            return true;
        };
        if value.is_ascii_control() {
            return true;
        }
        decoded.push(value);
    }
    match std::str::from_utf8(&decoded) {
        Ok(text) => text.chars().any(char::is_control),
        Err(_) => true,
    }
}

fn hex_pair(high: u8, low: u8) -> Option<u8> {
    Some(hex_digit(high)? * 16 + hex_digit(low)?)
}

fn hex_digit(byte: u8) -> Option<u8> {
    char::from(byte)
        .to_digit(16)
        .and_then(|digit| u8::try_from(digit).ok())
}

fn is_valid_dns_name(domain: &str) -> bool {
    (1..=253).contains(&domain.len()) && domain.split('.').all(is_valid_dns_label)
}

fn is_valid_dns_label(label: &str) -> bool {
    (1..=63).contains(&label.len())
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

/// The build-injected endpoint. Debug builds may override it at runtime. An invalid value fails
/// closed to `None`.
fn configured_ingest() -> Option<ValidatedIngestUrl> {
    let raw = option_env!("PEPPY_DIAGNOSTICS_INGEST_URL")
        .filter(|raw| !raw.is_empty())
        .map(str::to_owned)
        .or_else(runtime_ingest_override);
    parse_ingest_url(&raw?)
}

#[cfg(debug_assertions)]
fn runtime_ingest_override() -> Option<String> {
    std::env::var("PEPPY_DIAGNOSTICS_INGEST_URL")
        .ok()
        .filter(|raw| !raw.is_empty())
}

#[cfg(not(debug_assertions))]
fn runtime_ingest_override() -> Option<String> {
    None
}

fn environment() -> &'static str {
    if cfg!(debug_assertions) {
        "development"
    } else {
        "production"
    }
}

fn wall_clock_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// The process-wide uploader that the commands use.
pub(crate) fn global() -> &'static DiagnosticsUploader {
    static UPLOADER: OnceLock<DiagnosticsUploader> = OnceLock::new();
    UPLOADER.get_or_init(|| {
        DiagnosticsUploader::new(
            configured_ingest(),
            env!("CARGO_PKG_VERSION").to_owned(),
            environment(),
            Arc::new(ReqwestDiagnosticsTransport::new()),
            wall_clock_ms,
        )
    })
}

/// The grant persisted in the secure store. Its token is zeroed on drop and never printed.
#[derive(Serialize, Deserialize)]
struct StoredGrant {
    grant_token: String,
    expires_at_ms: i64,
    stream_id: String,
    ingest_url: String,
}

impl StoredGrant {
    fn is_usable(&self) -> bool {
        !self.grant_token.is_empty()
            && is_valid_identifier_token(&self.stream_id)
            && parse_ingest_url(&self.ingest_url).is_some()
    }
}

impl Drop for StoredGrant {
    fn drop(&mut self) {
        self.grant_token.zeroize();
    }
}

impl fmt::Debug for StoredGrant {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StoredGrant")
            .field("grant_token", &"<redacted>")
            .field("expires_at_ms", &self.expires_at_ms)
            .field("stream_id", &self.stream_id)
            .field("ingest_url", &self.ingest_url)
            .finish()
    }
}

/// The signed-in Hosted session that may request a grant.
#[derive(Clone)]
pub(crate) struct SessionGrantContext {
    pub(crate) is_hosted: bool,
    pub(crate) api_origin: String,
    pub(crate) device_bearer: Zeroizing<String>,
}

impl fmt::Debug for SessionGrantContext {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SessionGrantContext")
            .field("is_hosted", &self.is_hosted)
            .field("api_origin", &self.api_origin)
            .field("device_bearer", &"<redacted>")
            .finish()
    }
}

/// Reads the current session. Returns `None` when signed out or when the session is not on the
/// configured Hosted origin's binding.
pub(crate) async fn session_grant_context(state: &crate::AppState) -> Option<SessionGrantContext> {
    let session = state.uncancelled_session().await?;
    let api_origin = session.api.origin().to_owned();
    let is_hosted = api_origin == crate::hosted::hosted_origin().ok()?;
    Some(SessionGrantContext {
        is_hosted,
        api_origin,
        device_bearer: Zeroizing::new(session.api.bearer().to_owned()),
    })
}

/// The HTTP reply that the controller needs: the status and a bounded body.
pub(crate) struct HttpOutcome {
    pub(crate) status: u16,
    pub(crate) body: Vec<u8>,
}

type HttpFuture<'a> = Pin<Box<dyn Future<Output = Result<HttpOutcome, ()>> + Send + 'a>>;

/// The network seam. `Err(())` means no HTTP reply was received.
pub(crate) trait DiagnosticsTransport: Send + Sync {
    fn post_gzip<'a>(
        &'a self,
        url: &'a str,
        bearer: Option<&'a str>,
        gzip_body: Vec<u8>,
    ) -> HttpFuture<'a>;
    fn post_grant<'a>(
        &'a self,
        url: &'a str,
        device_bearer: &'a str,
        request: &'a DiagnosticsGrantRequest,
    ) -> HttpFuture<'a>;
}

/// The production transport. It never redirects, requires HTTPS, and times out.
struct ReqwestDiagnosticsTransport {
    client: Option<reqwest::Client>,
}

impl ReqwestDiagnosticsTransport {
    fn new() -> Self {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .https_only(true)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .build()
            .ok();
        Self { client }
    }
}

async fn send_request(request: reqwest::RequestBuilder) -> Result<HttpOutcome, ()> {
    let response = request.send().await.map_err(|_| ())?;
    let status = response.status().as_u16();
    let body = crate::net::read_bounded(response, RESPONSE_CAP_BYTES)
        .await
        .unwrap_or_default();
    Ok(HttpOutcome { status, body })
}

impl DiagnosticsTransport for ReqwestDiagnosticsTransport {
    fn post_gzip<'a>(
        &'a self,
        url: &'a str,
        bearer: Option<&'a str>,
        gzip_body: Vec<u8>,
    ) -> HttpFuture<'a> {
        Box::pin(async move {
            let Some(client) = self.client.as_ref() else {
                return Err(());
            };
            let mut request = client
                .post(url)
                .header("Content-Type", "application/json")
                .header("Content-Encoding", "gzip")
                .body(gzip_body);
            if let Some(token) = bearer {
                request = request.bearer_auth(token);
            }
            send_request(request).await
        })
    }

    fn post_grant<'a>(
        &'a self,
        url: &'a str,
        device_bearer: &'a str,
        request: &'a DiagnosticsGrantRequest,
    ) -> HttpFuture<'a> {
        Box::pin(async move {
            let Some(client) = self.client.as_ref() else {
                return Err(());
            };
            send_request(client.post(url).bearer_auth(device_bearer).json(request)).await
        })
    }
}

/// State guarded by the controller mutex, so hydrate, switch, clear, send and drain never race.
#[derive(Default)]
struct ControllerState {
    hydrated: bool,
    wipe_storage_error: bool,
    grant: Option<StoredGrant>,
    consecutive_failures: u32,
    next_allowed_flush: Option<Instant>,
}

/// Remembers stream IDs whose grant could not be wiped, so a restart never restores them.
pub(crate) trait RevocationStore: Send + Sync {
    fn mark_revoked(&self, stream_id: &str) -> io::Result<()>;
    fn is_revoked(&self, stream_id: &str) -> bool;
}

/// One revoked stream ID per line, in a file beside the `diagnostics/` directory so it survives a
/// failed wipe inside that directory. Written only when both the grant and the stream marker fail
/// to be removed.
struct FileRevocationStore {
    path: PathBuf,
}

impl FileRevocationStore {
    fn beside(directory: &Path) -> Self {
        let parent = directory.parent().unwrap_or(directory);
        Self {
            path: parent.join(REVOKED_STREAMS_FILE),
        }
    }
}

impl RevocationStore for FileRevocationStore {
    fn mark_revoked(&self, stream_id: &str) -> io::Result<()> {
        let mut text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error),
        };
        if text.lines().any(|line| line == stream_id) {
            return Ok(());
        }
        text.push_str(stream_id);
        text.push('\n');
        crate::fsutil::write_private_atomic(&self.path, text.as_bytes())
    }

    /// Fails closed: a revocation list that cannot be read counts as revoked.
    fn is_revoked(&self, stream_id: &str) -> bool {
        match fs::read_to_string(&self.path) {
            Ok(text) => text.lines().any(|line| line == stream_id),
            Err(error) => error.kind() != io::ErrorKind::NotFound,
        }
    }
}

pub(crate) struct DiagnosticsUploader {
    configured_ingest: Option<ValidatedIngestUrl>,
    app_version: String,
    environment: &'static str,
    transport: Arc<dyn DiagnosticsTransport>,
    clock: fn() -> i64,
    controller: Mutex<ControllerState>,
    flush_lock: Mutex<()>,
    teardown_generation: AtomicU64,
}

impl DiagnosticsUploader {
    pub(crate) fn new(
        configured_ingest: Option<ValidatedIngestUrl>,
        app_version: String,
        environment: &'static str,
        transport: Arc<dyn DiagnosticsTransport>,
        clock: fn() -> i64,
    ) -> Self {
        Self {
            configured_ingest,
            app_version,
            environment,
            transport,
            clock,
            controller: Mutex::new(ControllerState::default()),
            flush_lock: Mutex::new(()),
            teardown_generation: AtomicU64::new(0),
        }
    }

    fn now_ms(&self) -> i64 {
        (self.clock)()
    }

    fn now_nanos(&self) -> u128 {
        u128::try_from(self.now_ms().max(0)).unwrap_or(0) * 1_000_000
    }

    /// Loads the stored grant once. Ends Auto-share when the grant expired or Verbose is off.
    pub(crate) async fn hydrate(&self, log: &'static DiagnosticsLog, store: &dyn SecretStore) {
        let mut controller = self.controller.lock().await;
        self.hydrate_locked(&mut controller, log, store);
    }

    /// Current state for the settings UI. Reads only; it writes nothing while recording is off.
    pub(crate) async fn state(
        &self,
        log: &'static DiagnosticsLog,
        store: &dyn SecretStore,
        is_hosted: bool,
    ) -> DiagnosticsState {
        let mut controller = self.controller.lock().await;
        self.refresh_locked(&mut controller, log, store);
        self.snapshot(&controller, log, is_hosted)
    }

    /// Turns Verbose logging on or off. Refused while Auto-share holds it on.
    pub(crate) async fn set_verbose_enabled(
        &self,
        log: &'static DiagnosticsLog,
        store: &dyn SecretStore,
        is_hosted: bool,
        enabled: bool,
    ) -> BridgeResult<DiagnosticsState> {
        let mut controller = self.controller.lock().await;
        self.refresh_locked(&mut controller, log, store);
        if !enabled && log.is_auto_share_active() {
            return Err(auto_share_error(VERBOSE_LOCKED));
        }
        let was_enabled = log.enabled();
        if enabled {
            write_preference(log.directory(), true).map_err(|_| storage_error())?;
        } else {
            disable_preference_if_present(log.directory()).map_err(|_| storage_error())?;
        }
        log.set_enabled(enabled);
        if enabled && !was_enabled {
            record_session_start(log);
        }
        Ok(self.snapshot(&controller, log, is_hosted))
    }

    /// Deletes the retained logs. Ends Auto-share when it was on.
    pub(crate) async fn clear_logs(
        &self,
        log: &'static DiagnosticsLog,
        store: &dyn SecretStore,
        is_hosted: bool,
    ) -> BridgeResult<DiagnosticsState> {
        self.teardown_generation.fetch_add(1, Ordering::AcqRel);
        let mut controller = self.controller.lock().await;
        self.refresh_locked(&mut controller, log, store);
        let was_active = log.is_auto_share_active();
        blocking(move || log.clear().map_err(|_| storage_error())).await?;
        if was_active || controller.wipe_storage_error {
            self.end_auto_share(&mut controller, log, store)?;
        }
        Ok(self.snapshot(&controller, log, is_hosted))
    }

    /// Uploads the retained records once, with no credentials. The reply carries the reference ID.
    pub(crate) async fn send_report(
        &self,
        log: &'static DiagnosticsLog,
        category: DiagnosticCategory,
    ) -> BridgeResult<DiagnosticsReportResult> {
        let _controller = self.controller.lock().await;
        let ingest = self
            .configured_ingest
            .as_ref()
            .ok_or_else(|| BridgeError::new(UPLOAD_CODE, NOT_CONFIGURED))?;
        let lines = blocking(move || {
            log.read_report_lines(REPORT_MAX_BYTES, REPORT_MAX_LINES)
                .map_err(|_| storage_error())
        })
        .await?;
        if lines.is_empty() {
            return Err(BridgeError::new(UPLOAD_CODE, NO_RECORDS));
        }
        let report_id = otlp::generate_report_id();
        let batch = otlp::serialize_gzipped_otlp(
            &lines,
            &self.app_version,
            self.environment,
            OtlpBatchKind::Report {
                report_id: &report_id,
                category,
            },
            self.now_nanos(),
        )
        .map_err(|_| BridgeError::new(UPLOAD_CODE, REPORT_FAILED))?;
        if batch.emitted_events == 0 {
            return Err(BridgeError::new(UPLOAD_CODE, NO_RECORDS));
        }
        let url = format!("{}{REPORT_LOGS_PATH}", ingest.base_url);
        let outcome = self
            .transport
            .post_gzip(&url, None, batch.gzip_bytes)
            .await
            .map_err(|_| report_error())?;
        if !(200..=299).contains(&outcome.status) {
            return Err(report_error());
        }
        Ok(DiagnosticsReportResult {
            report_id,
            received_events: batch.emitted_events,
        })
    }

    /// Turns Auto-share on (mints a grant, forces Verbose on) or off (wipes everything). Turning it
    /// off reports the failure outcomes documented on `end_auto_share`.
    pub(crate) async fn set_auto_share<F, Fut>(
        &self,
        log: &'static DiagnosticsLog,
        store: &dyn SecretStore,
        mut session_lookup: F,
        enabled: bool,
    ) -> BridgeResult<DiagnosticsState>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Option<SessionGrantContext>>,
    {
        if !enabled {
            self.teardown_generation.fetch_add(1, Ordering::AcqRel);
        }
        let mut controller = self.controller.lock().await;
        let gen_before = self.teardown_generation.load(Ordering::Acquire);
        self.refresh_locked(&mut controller, log, store);
        let session = session_lookup().await;
        let is_hosted = session.as_ref().is_some_and(|session| session.is_hosted);
        if !enabled {
            // Unreadable storage with no known grant is left alone: explicit Off writes nothing.
            let known_active = log.is_auto_share_active()
                || controller.grant.is_some()
                || read_auto_share_stream(log.directory()).is_some();
            let teardown = match stored_grant_presence(store) {
                StoredGrantPresence::Present => true,
                StoredGrantPresence::Unreadable => known_active,
                StoredGrantPresence::Absent => known_active || controller.wipe_storage_error,
            };
            if teardown {
                self.end_auto_share(&mut controller, log, store)?;
            }
            return Ok(self.snapshot(&controller, log, is_hosted));
        }
        if log.is_auto_share_active() {
            return Ok(self.snapshot(&controller, log, is_hosted));
        }
        let session = match session {
            Some(session) if session.is_hosted && self.configured_ingest.is_some() => session,
            _ => return Err(auto_share_error(HOSTED_ONLY)),
        };
        let url = format!("{}{GRANT_ROUTE}", session.api_origin);
        let request = DiagnosticsGrantRequest {
            project: Some(PEPPY_DIAGNOSTICS_PROJECT.to_owned()),
        };
        let outcome = self
            .transport
            .post_grant(&url, session.device_bearer.as_str(), &request)
            .await
            .map_err(|_| grant_error())?;
        if !(200..=299).contains(&outcome.status) {
            return Err(grant_error());
        }
        let body = Zeroizing::new(outcome.body);
        let response: DiagnosticsGrantResponse =
            serde_json::from_slice(&body).map_err(|_| grant_error())?;
        let now = self.now_ms();
        let expires_at_ms = response
            .expires_at
            .checked_mul(1_000)
            .filter(|expires| {
                *expires > now
                    && *expires
                        <= now.saturating_add(
                            (peppy_hosted_api::diagnostics::DEFAULT_GRANT_LIFETIME_SECONDS + 300)
                                * 1_000,
                        )
            })
            .ok_or_else(grant_error)?;
        let ingest_url = parse_ingest_url(&response.ingest_url).ok_or_else(grant_error)?;
        if response.grant_token.is_empty() || !self.is_configured_origin(&ingest_url) {
            return Err(grant_error());
        }
        let grant = StoredGrant {
            grant_token: response.grant_token,
            expires_at_ms,
            stream_id: uuid::Uuid::new_v4().to_string(),
            ingest_url: ingest_url.base_url,
        };
        let after_session = session_lookup().await;
        if self.teardown_generation.load(Ordering::Acquire) != gen_before
            || !after_session.is_some_and(|after| {
                after.is_hosted
                    && after.api_origin == session.api_origin
                    && after.device_bearer.as_str() == session.device_bearer.as_str()
            })
        {
            return Err(grant_error());
        }
        save_grant(store, &grant).map_err(|_| grant_error())?;
        let was_enabled = log.enabled();
        if arm_auto_share(log, &grant.stream_id, was_enabled).is_err() {
            let _ = remove_auto_share_stream_if_present(log.directory());
            if !was_enabled {
                let _ = disable_preference_if_present(log.directory());
            }
            let _ = store.delete(GRANT_ACCOUNT);
            return Err(storage_error());
        }
        if !was_enabled {
            log.set_enabled(true);
        }
        log.set_auto_share_active(true);
        if !was_enabled {
            record_session_start(log);
        }
        controller.grant = Some(grant);
        reset_backoff(&mut controller);
        Ok(self.snapshot(&controller, log, true))
    }

    /// Drains one bounded batch of the Auto-share spool, if the backoff window allows it. Never
    /// retries immediately after a failure.
    pub(crate) async fn flush_spool_if_due(
        &self,
        log: &'static DiagnosticsLog,
        store: &dyn SecretStore,
    ) {
        let _flush = self.flush_lock.lock().await;
        let mut controller = self.controller.lock().await;
        self.refresh_locked(&mut controller, log, store);
        if !log.is_auto_share_active() {
            return;
        }
        let gen_before = self.teardown_generation.load(Ordering::Acquire);
        let Some((token, stream_id, grant_expires_at_ms, url)) =
            controller.grant.as_ref().map(|grant| {
                (
                    Zeroizing::new(grant.grant_token.clone()),
                    grant.stream_id.clone(),
                    grant.expires_at_ms,
                    format!("{}{AUTHENTICATED_LOGS_PATH}", grant.ingest_url),
                )
            })
        else {
            return;
        };
        if controller
            .next_allowed_flush
            .is_some_and(|deadline| Instant::now() < deadline)
        {
            return;
        }
        let batch = log.peek_spool_batch();
        if batch.is_empty() {
            return;
        }
        let Ok(serialized) = otlp::serialize_gzipped_otlp(
            &batch,
            &self.app_version,
            self.environment,
            OtlpBatchKind::Continuous {
                stream_id: &stream_id,
            },
            self.now_nanos(),
        ) else {
            log.acknowledge_spool_batch(1);
            reset_backoff(&mut controller);
            return;
        };
        drop(controller);
        let outcome = self
            .transport
            .post_gzip(&url, Some(token.as_str()), serialized.gzip_bytes)
            .await;
        let mut controller = self.controller.lock().await;
        if self.teardown_generation.load(Ordering::Acquire) != gen_before
            || !log.is_auto_share_active()
            || controller.grant.as_ref().map(|g| g.stream_id.as_str()) != Some(stream_id.as_str())
        {
            return;
        }
        if self.now_ms() >= grant_expires_at_ms {
            let _ = self.end_auto_share(&mut controller, log, store);
            return;
        }
        match outcome {
            Ok(HttpOutcome {
                status: 200..=299, ..
            }) => {
                log.acknowledge_spool_batch(serialized.consumed_lines);
                reset_backoff(&mut controller);
            }
            Ok(HttpOutcome {
                status: 401 | 403, ..
            }) => {
                let _ = self.end_auto_share(&mut controller, log, store);
            }
            Ok(HttpOutcome {
                status: 400..=499, ..
            }) => {
                log.acknowledge_spool_batch(serialized.consumed_lines);
                reset_backoff(&mut controller);
            }
            _ => back_off(&mut controller),
        }
    }

    /// Ends Auto-share for a lifecycle event such as sign-out or vault deletion. Best effort.
    pub(crate) async fn wipe_on_lifecycle_end(
        &self,
        log: &'static DiagnosticsLog,
        store: &dyn SecretStore,
    ) {
        self.teardown_generation.fetch_add(1, Ordering::AcqRel);
        let mut controller = self.controller.lock().await;
        if log.is_auto_share_active() || controller.grant.is_some() {
            let _ = self.end_auto_share(&mut controller, log, store);
        } else {
            controller.hydrated = true;
            match stored_grant_presence(store) {
                StoredGrantPresence::Present => {
                    let _ = self.end_auto_share(&mut controller, log, store);
                }
                StoredGrantPresence::Unreadable if log.enabled() => {
                    let _ = self.end_auto_share(&mut controller, log, store);
                }
                StoredGrantPresence::Unreadable => {}
                StoredGrantPresence::Absent => {
                    controller.grant = None;
                    reset_backoff(&mut controller);
                }
            }
        }
    }

    fn hydrate_locked(
        &self,
        controller: &mut ControllerState,
        log: &DiagnosticsLog,
        store: &dyn SecretStore,
    ) {
        if controller.hydrated {
            return;
        }
        controller.hydrated = true;
        let grant = match load_grant(store) {
            Ok(Some(grant)) => grant,
            Ok(None) => return,
            Err(()) => {
                log.set_auto_share_active(false);
                controller.grant = None;
                return;
            }
        };
        let now = self.now_ms();
        let revoked = FileRevocationStore::beside(log.directory()).is_revoked(&grant.stream_id);
        let armed = read_auto_share_stream(log.directory());
        let restorable = log.enabled()
            && now < grant.expires_at_ms
            && grant.expires_at_ms
                <= now.saturating_add(
                    (peppy_hosted_api::diagnostics::DEFAULT_GRANT_LIFETIME_SECONDS + 300) * 1_000,
                )
            && parse_ingest_url(&grant.ingest_url)
                .is_some_and(|ingest| self.is_configured_origin(&ingest))
            && armed.as_deref() == Some(grant.stream_id.as_str())
            && !revoked;
        if restorable {
            controller.grant = Some(grant);
            log.set_auto_share_active(true);
            return;
        }
        // Verbose with no stream marker and no revocation is the user's own preference, not
        // Auto-share. Remove only the orphaned grant and keep Verbose on.
        if log.enabled() && armed.is_none() && !revoked {
            let delete_failed = store.delete(GRANT_ACCOUNT).is_err();
            controller.grant = None;
            reset_backoff(controller);
            log.set_auto_share_active(false);
            controller.wipe_storage_error |= delete_failed;
            return;
        }
        controller.grant = Some(grant);
        let _ = self.end_auto_share(controller, log, store);
    }

    /// Whether an ingest endpoint shares the configured host and port. Its path prefix is kept, and
    /// the grant's own base URL is what uploads use.
    fn is_configured_origin(&self, ingest: &ValidatedIngestUrl) -> bool {
        self.configured_ingest
            .as_ref()
            .is_some_and(|configured| ingest.host.eq_ignore_ascii_case(&configured.host))
    }

    /// Wipes the grant, the spool and the backoff, then turns Verbose logging off. Retained logs
    /// stay.
    ///
    /// Outcomes when a removal fails:
    /// - Cleanup failed, but the grant or the stream marker is gone, or the stream was revoked on
    ///   disk: `diagnostics-storage` with `CLEANUP_RECORDED_MESSAGE`. Sharing cannot resume.
    /// - Both the grant and the stream marker failed to go, and the revocation could not be saved
    ///   (no stream ID, or the revocation write failed): `diagnostics-revocation-unpersisted` with
    ///   `REVOCATION_UNPERSISTED_MESSAGE`. The stored grant may still be usable.
    ///
    /// Either failure sets `wipe_storage_error`, which the settings state reports.
    fn end_auto_share(
        &self,
        controller: &mut ControllerState,
        log: &DiagnosticsLog,
        store: &dyn SecretStore,
    ) -> BridgeResult<()> {
        let stream_id = controller
            .grant
            .take()
            .map(|grant| grant.stream_id.clone())
            .or_else(|| read_auto_share_stream(log.directory()));
        reset_backoff(controller);
        log.clear_spool();
        log.set_auto_share_active(false);
        log.set_enabled(false);
        let delete_failed = match stored_grant_presence(store) {
            StoredGrantPresence::Absent => false,
            StoredGrantPresence::Present | StoredGrantPresence::Unreadable => {
                store.delete(GRANT_ACCOUNT).is_err()
            }
        };
        let stream_failed = remove_auto_share_stream_if_present(log.directory()).is_err();
        let revocation_recorded = if delete_failed && stream_failed {
            stream_id.as_deref().is_some_and(|stream_id| {
                FileRevocationStore::beside(log.directory())
                    .mark_revoked(stream_id)
                    .is_ok()
            })
        } else {
            true
        };
        let pref_failed = disable_preference_if_present(log.directory()).is_err();
        controller.wipe_storage_error = delete_failed || stream_failed || pref_failed;
        match (controller.wipe_storage_error, revocation_recorded) {
            (false, _) => Ok(()),
            (true, true) => Err(storage_failure(CLEANUP_RECORDED_MESSAGE)),
            (true, false) => Err(BridgeError::new(
                "diagnostics-revocation-unpersisted",
                REVOCATION_UNPERSISTED_MESSAGE,
            )),
        }
    }

    fn refresh_locked(
        &self,
        controller: &mut ControllerState,
        log: &DiagnosticsLog,
        store: &dyn SecretStore,
    ) {
        self.hydrate_locked(controller, log, store);
        if controller
            .grant
            .as_ref()
            .is_some_and(|grant| self.now_ms() >= grant.expires_at_ms)
        {
            let _ = self.end_auto_share(controller, log, store);
        }
    }

    fn snapshot(
        &self,
        controller: &ControllerState,
        log: &DiagnosticsLog,
        is_hosted: bool,
    ) -> DiagnosticsState {
        let status = log.status();
        let auto_share_enabled = log.is_auto_share_active();
        DiagnosticsState {
            enabled: status.enabled,
            retained_bytes: status.retained_bytes,
            limit_bytes: MAX_TOTAL_BYTES,
            dropped_events: status.dropped,
            storage_error: status.storage_error || controller.wipe_storage_error,
            can_send_report: self.configured_ingest.is_some(),
            ingest_host: self
                .configured_ingest
                .as_ref()
                .map(|ingest| ingest.host.clone()),
            can_auto_share: self.configured_ingest.is_some() && is_hosted,
            auto_share_enabled,
            auto_share_expires_at_ms: controller
                .grant
                .as_ref()
                .filter(|_| auto_share_enabled)
                .map(|grant| grant.expires_at_ms),
        }
    }
}

fn arm_auto_share(log: &DiagnosticsLog, stream_id: &str, was_enabled: bool) -> io::Result<()> {
    if !was_enabled {
        write_preference(log.directory(), true)?;
    }
    write_auto_share_stream(log.directory(), stream_id)
}

fn reset_backoff(controller: &mut ControllerState) {
    controller.consecutive_failures = 0;
    controller.next_allowed_flush = None;
}

fn back_off(controller: &mut ControllerState) {
    controller.consecutive_failures = controller.consecutive_failures.saturating_add(1);
    let step = (controller.consecutive_failures as usize)
        .saturating_sub(1)
        .min(BACKOFF_STEPS.len() - 1);
    controller.next_allowed_flush = Some(Instant::now() + BACKOFF_STEPS[step]);
}

/// Reads the grant. An empty value is an absent grant and is left untouched. Unreadable or
/// unusable bytes are deleted, which fails closed.
fn load_grant(store: &dyn SecretStore) -> Result<Option<StoredGrant>, ()> {
    let Some(bytes) = store.get(GRANT_ACCOUNT).map_err(|_| ())? else {
        return Ok(None);
    };
    if bytes.is_empty() {
        return Ok(None);
    }
    let grant = serde_json::from_slice::<StoredGrant>(&bytes)
        .ok()
        .filter(StoredGrant::is_usable);
    if grant.is_none() {
        let _ = store.delete(GRANT_ACCOUNT);
    }
    Ok(grant)
}

/// Whether the store may hold a grant. Unreadable storage counts as present so the caller still
/// attempts the delete; a missing or empty entry counts as absent and needs no write.
pub(crate) enum StoredGrantPresence {
    Absent,
    Present,
    Unreadable,
}

pub(crate) fn stored_grant_presence(store: &dyn SecretStore) -> StoredGrantPresence {
    match store.get(GRANT_ACCOUNT) {
        Ok(Some(bytes)) if !bytes.is_empty() => StoredGrantPresence::Present,
        Err(_) => StoredGrantPresence::Unreadable,
        _ => StoredGrantPresence::Absent,
    }
}

fn save_grant(store: &dyn SecretStore, grant: &StoredGrant) -> BridgeResult<()> {
    let bytes = Zeroizing::new(serde_json::to_vec(grant).map_err(|_| grant_error())?);
    store.set(GRANT_ACCOUNT, &bytes)
}

fn storage_failure(message: &'static str) -> BridgeError {
    BridgeError::new("diagnostics-storage", message)
}

fn auto_share_error(message: &'static str) -> BridgeError {
    BridgeError::new(AUTO_SHARE_CODE, message)
}

fn grant_error() -> BridgeError {
    auto_share_error(AUTO_SHARE_FAILED)
}

fn report_error() -> BridgeError {
    BridgeError::new(UPLOAD_CODE, REPORT_FAILED)
}

#[cfg(test)]
mod tests {
    use super::super::{read_preference, AUTO_SHARE_STREAM_FILE};
    use super::*;
    use std::cell::Cell;
    use std::collections::{HashMap, VecDeque};
    use std::fs;
    use std::io::Read;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
    use std::sync::Mutex as StdMutex;

    use peppy_hosted_api::diagnostics::MAX_REPORT_BODY_BYTES;

    const T0: i64 = 1_800_000_000_000;
    const GRANT_EXPIRES_MS: i64 = T0 + 604_800_000;
    const INGEST_BASE: &str = "https://ingest.example.test/base";
    const HOSTED_GRANT_URL: &str = "https://hosted.example.test/hosted/v1/diagnostics/grant";

    thread_local! {
        static NOW: Cell<i64> = const { Cell::new(T0) };
    }

    fn now() -> i64 {
        NOW.with(Cell::get)
    }

    fn set_now(ms: i64) {
        NOW.with(|clock| clock.set(ms));
    }

    fn ingest() -> Option<ValidatedIngestUrl> {
        parse_ingest_url(INGEST_BASE)
    }

    fn hosted_session() -> Option<SessionGrantContext> {
        Some(SessionGrantContext {
            is_hosted: true,
            api_origin: "https://hosted.example.test".into(),
            device_bearer: Zeroizing::new("device-bearer-secret".into()),
        })
    }

    fn uploader_with(
        transport: Arc<dyn DiagnosticsTransport>,
        ingest: Option<ValidatedIngestUrl>,
    ) -> DiagnosticsUploader {
        DiagnosticsUploader::new(ingest, "1.0.0".to_owned(), "development", transport, now)
    }

    fn grant_body(token: &str) -> Vec<u8> {
        grant_body_for(token, &format!("{INGEST_BASE}/"))
    }

    fn grant_body_for(token: &str, ingest_url: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "grant_token": token,
            "expires_at": GRANT_EXPIRES_MS / 1_000,
            "daily_bytes": 1_048_576,
            "ingest_url": ingest_url,
        }))
        .unwrap()
    }

    fn gunzip(body: &[u8]) -> String {
        let mut json = String::new();
        flate2::read::GzDecoder::new(body)
            .read_to_string(&mut json)
            .unwrap();
        json
    }

    fn error_of<T>(result: BridgeResult<T>) -> BridgeError {
        match result {
            Err(error) => error,
            Ok(_) => panic!("expected a bridge error"),
        }
    }

    #[derive(Default)]
    struct MemoryStore {
        entries: StdMutex<HashMap<String, Vec<u8>>>,
        writes: AtomicUsize,
    }

    struct FailingDeleteStore<'a>(&'a MemoryStore);

    #[derive(Default)]
    struct UnreadableStore {
        sets: AtomicUsize,
        deletes: AtomicUsize,
    }

    impl SecretStore for UnreadableStore {
        fn get(&self, _: &str) -> BridgeResult<Option<Zeroizing<Vec<u8>>>> {
            Err(storage_error())
        }
        fn set(&self, _: &str, _: &[u8]) -> BridgeResult<()> {
            self.sets.fetch_add(1, AtomicOrdering::SeqCst);
            Err(storage_error())
        }
        fn delete(&self, _: &str) -> BridgeResult<()> {
            self.deletes.fetch_add(1, AtomicOrdering::SeqCst);
            Err(storage_error())
        }
    }

    /// Makes the diagnostics directory read-only, so no file inside it can be removed or written.
    /// Restores write access on drop so the temporary directory can be cleaned up.
    #[cfg(unix)]
    struct ReadOnlyDirectory(PathBuf);

    #[cfg(unix)]
    impl ReadOnlyDirectory {
        fn lock(path: PathBuf) -> Self {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o500)).unwrap();
            Self(path)
        }
    }

    #[cfg(unix)]
    impl Drop for ReadOnlyDirectory {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
        }
    }

    impl SecretStore for FailingDeleteStore<'_> {
        fn get(&self, account: &str) -> BridgeResult<Option<Zeroizing<Vec<u8>>>> {
            self.0.get(account)
        }
        fn set(&self, account: &str, secret: &[u8]) -> BridgeResult<()> {
            self.0.set(account, secret)
        }
        fn delete(&self, _: &str) -> BridgeResult<()> {
            Err(storage_error())
        }
    }

    impl MemoryStore {
        fn writes(&self) -> usize {
            self.writes.load(AtomicOrdering::SeqCst)
        }

        fn contains_grant(&self) -> bool {
            self.entries.lock().unwrap().contains_key(GRANT_ACCOUNT)
        }

        /// Plants bytes without counting a write, as an earlier run would have left them.
        fn put_raw(&self, bytes: &[u8]) {
            self.entries
                .lock()
                .unwrap()
                .insert(GRANT_ACCOUNT.to_owned(), bytes.to_vec());
        }
    }

    impl SecretStore for MemoryStore {
        fn get(&self, account: &str) -> BridgeResult<Option<Zeroizing<Vec<u8>>>> {
            Ok(self
                .entries
                .lock()
                .unwrap()
                .get(account)
                .cloned()
                .map(Zeroizing::new))
        }

        fn set(&self, account: &str, secret: &[u8]) -> BridgeResult<()> {
            self.writes.fetch_add(1, AtomicOrdering::SeqCst);
            self.entries
                .lock()
                .unwrap()
                .insert(account.to_owned(), secret.to_vec());
            Ok(())
        }

        fn delete(&self, account: &str) -> BridgeResult<()> {
            self.writes.fetch_add(1, AtomicOrdering::SeqCst);
            self.entries.lock().unwrap().remove(account);
            Ok(())
        }
    }

    #[derive(Clone)]
    struct GzipCall {
        url: String,
        bearer: Option<String>,
        body: Vec<u8>,
    }

    #[derive(Clone)]
    struct GrantCall {
        url: String,
        device_bearer: String,
        project: Option<String>,
    }

    #[derive(Default)]
    struct MockTransport {
        gzip_replies: StdMutex<VecDeque<Result<HttpOutcome, ()>>>,
        grant_replies: StdMutex<VecDeque<Result<HttpOutcome, ()>>>,
        gzip_calls: StdMutex<Vec<GzipCall>>,
        grant_calls: StdMutex<Vec<GrantCall>>,
    }

    impl MockTransport {
        fn reply_gzip(&self, status: u16) {
            self.gzip_replies.lock().unwrap().push_back(Ok(HttpOutcome {
                status,
                body: Vec::new(),
            }));
        }

        fn reply_grant(&self, status: u16, body: Vec<u8>) {
            self.grant_replies
                .lock()
                .unwrap()
                .push_back(Ok(HttpOutcome { status, body }));
        }

        fn gzip_calls(&self) -> Vec<GzipCall> {
            self.gzip_calls.lock().unwrap().clone()
        }

        fn grant_calls(&self) -> Vec<GrantCall> {
            self.grant_calls.lock().unwrap().clone()
        }
    }

    impl DiagnosticsTransport for MockTransport {
        fn post_gzip<'a>(
            &'a self,
            url: &'a str,
            bearer: Option<&'a str>,
            gzip_body: Vec<u8>,
        ) -> HttpFuture<'a> {
            self.gzip_calls.lock().unwrap().push(GzipCall {
                url: url.to_owned(),
                bearer: bearer.map(str::to_owned),
                body: gzip_body,
            });
            let reply = self
                .gzip_replies
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Err(()));
            Box::pin(async move { reply })
        }

        fn post_grant<'a>(
            &'a self,
            url: &'a str,
            device_bearer: &'a str,
            request: &'a DiagnosticsGrantRequest,
        ) -> HttpFuture<'a> {
            self.grant_calls.lock().unwrap().push(GrantCall {
                url: url.to_owned(),
                device_bearer: device_bearer.to_owned(),
                project: request.project.clone(),
            });
            let reply = self
                .grant_replies
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Err(()));
            Box::pin(async move { reply })
        }
    }

    #[derive(Default)]
    struct BlockingTransport {
        mock: MockTransport,
        started: tokio::sync::Notify,
        release: tokio::sync::Notify,
    }

    impl DiagnosticsTransport for BlockingTransport {
        fn post_gzip<'a>(&'a self, _: &'a str, _: Option<&'a str>, _: Vec<u8>) -> HttpFuture<'a> {
            Box::pin(async move {
                self.started.notify_one();
                self.release.notified().await;
                Ok(HttpOutcome {
                    status: 200,
                    body: Vec::new(),
                })
            })
        }

        fn post_grant<'a>(
            &'a self,
            url: &'a str,
            device_bearer: &'a str,
            request: &'a DiagnosticsGrantRequest,
        ) -> HttpFuture<'a> {
            self.mock.post_grant(url, device_bearer, request)
        }
    }

    struct Harness {
        root: tempfile::TempDir,
        log: &'static DiagnosticsLog,
        store: MemoryStore,
        transport: Arc<MockTransport>,
        uploader: DiagnosticsUploader,
    }

    impl Harness {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let log: &'static DiagnosticsLog = Box::leak(Box::new(DiagnosticsLog::new(
                root.path().join("diagnostics"),
                "header".into(),
            )));
            let transport = Arc::new(MockTransport::default());
            let uploader = uploader_with(transport.clone(), ingest());
            Self {
                root,
                log,
                store: MemoryStore::default(),
                transport,
                uploader,
            }
        }

        /// Turns Auto-share on through the hosted grant route.
        async fn mint(&self) {
            self.transport
                .reply_grant(200, grant_body("grant-token-secret"));
            let result = self
                .uploader
                .set_auto_share(self.log, &self.store, || async { hosted_session() }, true)
                .await;
            assert!(result.is_ok(), "the grant should be minted");
        }

        /// Queues records and writes them through to the spool.
        fn spool(&self, count: usize) {
            for index in 0..count {
                self.log
                    .accept(format!("event=29 session=1 timestamp_ms={index} trace=0"));
            }
            self.log.process_pending();
        }

        fn assert_ended(&self) {
            assert!(!self.store.contains_grant());
            assert!(!self.log.is_auto_share_active());
            assert!(!self.log.enabled());
            assert!(self.log.peek_spool_batch().is_empty());
            let directory = self.root.path().join("diagnostics");
            assert!(!directory.join(AUTO_SHARE_STREAM_FILE).exists());
            assert!(!directory.join("enabled").exists());
        }

        /// A log over the same directory, as a fresh process would open it. Its preference comes
        /// from disk, exactly as `install` reads it.
        fn restarted_log(&self) -> &'static DiagnosticsLog {
            let log = DiagnosticsLog::new(self.root.path().join("diagnostics"), "header".into());
            log.set_enabled(read_preference(log.directory()));
            Box::leak(Box::new(log))
        }
    }

    #[test]
    fn parse_ingest_url_accepts_https_dns_and_ipv4_only() {
        for (raw, host, base) in [
            (
                "https://ingest.example.test",
                "ingest.example.test",
                "https://ingest.example.test",
            ),
            (
                "https://ingest.example.test:8443/base/",
                "ingest.example.test:8443",
                "https://ingest.example.test:8443/base",
            ),
            (
                "https://192.0.2.10/ingest",
                "192.0.2.10",
                "https://192.0.2.10/ingest",
            ),
        ] {
            let parsed = parse_ingest_url(raw).unwrap_or_else(|| panic!("accepts {raw}"));
            assert_eq!(parsed.host, host);
            assert_eq!(parsed.base_url, base);
        }
        for raw in [
            "",
            "http://ingest.example.test",
            "https://[2001:db8::1]/",
            " https://ingest.example.test",
            "https://ingest.example.test\t",
            "https://ingest.example.test/a b",
            "https://ingest.example.test/\u{7}",
            "https://ingest.example.test/%0a",
            "https://ingest.example.test/%0D",
            "https://ingest.example.test/%09",
            "https://ingest.example.test/%1F",
            "https://ingest.example.test/%7f",
            "https://ingest.example.test/%",
            "https://ingest.example.test/%2",
            "https://ingest.example.test/%GG",
            "https://ingest.example.test/%FF",
            "https://ingest.example.test/%C2%80",
            "https://ingest.example.test/%c2%9f",
            "https://ingest.example.test/\u{80}",
            "https://ingest.example.test/\u{9f}",
            "https://ingest.example.test/\u{7f}",
            "https://a;b.example",
            "https://a%3Bb.example",
            "https://a,b.example",
            "https://a%2Cb.example",
            "https://a b.example",
            "https://a%20b.example",
            "https://.example.com",
            "https://a..example",
            "https://-a.example",
            "https://a-.example",
            "https://user@ingest.example.test",
            "https://user:secret@ingest.example.test",
            "https://ingest.example.test?x=1",
            "https://ingest.example.test#fragment",
            "https://-ingest.example.test",
            "https://ingest-.example.test",
            "https://ingest.ex_ample.test",
        ] {
            assert!(parse_ingest_url(raw).is_none(), "rejects {raw:?}");
        }
    }

    #[tokio::test]
    async fn verbose_off_without_preference_has_no_footprint() {
        let harness = Harness::new();
        harness
            .uploader
            .set_verbose_enabled(harness.log, &harness.store, true, false)
            .await
            .unwrap();
        assert!(!harness.root.path().join("diagnostics").exists());
        assert_eq!(harness.store.writes(), 0);
    }

    #[tokio::test]
    async fn mint_rechecks_session_before_writing() {
        let harness = Harness::new();
        harness.transport.reply_grant(200, grant_body("grant"));
        let calls = std::cell::Cell::new(0);
        let result = harness
            .uploader
            .set_auto_share(
                harness.log,
                &harness.store,
                || {
                    let count = calls.get();
                    calls.set(count + 1);
                    async move {
                        if count == 0 {
                            hosted_session()
                        } else {
                            None
                        }
                    }
                },
                true,
            )
            .await;
        assert!(result.is_err());
        assert_eq!(harness.store.writes(), 0);
        assert!(!harness.root.path().join("diagnostics").exists());
    }

    #[tokio::test]
    async fn mint_rejects_teardown_generation_change() {
        let harness = Harness::new();
        harness.transport.reply_grant(200, grant_body("grant"));
        let calls = std::cell::Cell::new(0);
        let result = harness
            .uploader
            .set_auto_share(
                harness.log,
                &harness.store,
                || {
                    if calls.replace(calls.get() + 1) == 1 {
                        harness
                            .uploader
                            .teardown_generation
                            .fetch_add(1, Ordering::AcqRel);
                    }
                    async { hosted_session() }
                },
                true,
            )
            .await;
        assert!(result.is_err());
        assert_eq!(harness.store.writes(), 0);
    }

    #[tokio::test]
    async fn lifecycle_before_hydration_wipes_stored_grant_and_preference() {
        let harness = Harness::new();
        harness.mint().await;
        let restarted = uploader_with(harness.transport.clone(), ingest());
        harness.log.set_auto_share_active(false);
        restarted
            .wipe_on_lifecycle_end(harness.log, &harness.store)
            .await;
        harness.assert_ended();
        restarted.hydrate(harness.log, &harness.store).await;
        assert!(!harness.log.is_auto_share_active());
    }

    #[tokio::test]
    async fn failed_wipe_reports_error_and_restart_removes_grant() {
        let harness = Harness::new();
        harness.mint().await;
        let failing = FailingDeleteStore(&harness.store);
        assert!(harness
            .uploader
            .set_auto_share(harness.log, &failing, || async { None }, false)
            .await
            .is_err());
        assert!(!harness.log.enabled());
        assert!(
            harness
                .uploader
                .state(harness.log, &failing, true)
                .await
                .storage_error
        );
        let restarted = uploader_with(harness.transport.clone(), ingest());
        restarted.hydrate(harness.log, &harness.store).await;
        assert!(!harness.store.contains_grant());
        assert!(!harness.log.is_auto_share_active());
    }

    #[tokio::test]
    async fn unreadable_store_is_not_wiped_when_disabled_at_startup_or_teardown() {
        let harness = Harness::new();
        let store = UnreadableStore::default();
        assert!(matches!(
            stored_grant_presence(&store),
            StoredGrantPresence::Unreadable
        ));
        harness.uploader.hydrate(harness.log, &store).await;
        harness
            .uploader
            .wipe_on_lifecycle_end(harness.log, &store)
            .await;
        assert_eq!(store.sets.load(AtomicOrdering::SeqCst), 0);
        assert_eq!(store.deletes.load(AtomicOrdering::SeqCst), 0);
        assert!(
            !harness
                .uploader
                .state(harness.log, &store, true)
                .await
                .storage_error
        );
    }

    #[tokio::test]
    async fn unreadable_store_with_enabled_logging_attempts_lifecycle_wipe() {
        let harness = Harness::new();
        let store = UnreadableStore::default();
        write_preference(harness.log.directory(), true).unwrap();
        harness.log.set_enabled(true);
        harness
            .uploader
            .wipe_on_lifecycle_end(harness.log, &store)
            .await;
        assert_eq!(store.deletes.load(AtomicOrdering::SeqCst), 1);
        assert!(!harness.log.enabled());
        assert!(
            harness
                .uploader
                .state(harness.log, &store, true)
                .await
                .storage_error
        );
    }

    #[tokio::test]
    async fn restore_rejects_wrong_ingest_and_excessive_lifetime() {
        for (url, expires) in [
            ("https://ingest.example.test:8443/base", GRANT_EXPIRES_MS),
            (INGEST_BASE, GRANT_EXPIRES_MS + 301_000),
        ] {
            let harness = Harness::new();
            write_preference(harness.log.directory(), true).unwrap();
            harness.log.set_enabled(true);
            harness.store.put_raw(
                &serde_json::to_vec(&StoredGrant {
                    grant_token: "grant".into(),
                    expires_at_ms: expires,
                    stream_id: "stream".into(),
                    ingest_url: url.into(),
                })
                .unwrap(),
            );
            write_auto_share_stream(harness.log.directory(), "stream").unwrap();
            harness.uploader.hydrate(harness.log, &harness.store).await;
            harness.assert_ended();
        }
    }

    #[tokio::test]
    async fn mint_rejects_wrong_ingest_and_excessive_lifetime() {
        for (url, expires) in [
            ("https://ingest.example.test:8443/base", GRANT_EXPIRES_MS),
            (INGEST_BASE, GRANT_EXPIRES_MS + 301_000),
        ] {
            let harness = Harness::new();
            let body = serde_json::to_vec(&serde_json::json!({
                "grant_token": "grant", "expires_at": expires / 1_000,
                "daily_bytes": 100, "ingest_url": url
            }))
            .unwrap();
            harness.transport.reply_grant(200, body);
            assert!(harness
                .uploader
                .set_auto_share(
                    harness.log,
                    &harness.store,
                    || async { hosted_session() },
                    true
                )
                .await
                .is_err());
            assert_eq!(harness.store.writes(), 0);
            assert!(!harness.root.path().join("diagnostics").exists());
        }
    }

    #[tokio::test]
    async fn hydrate_and_state_leave_no_footprint_when_off() {
        let harness = Harness::new();
        harness.uploader.hydrate(harness.log, &harness.store).await;
        let state = harness
            .uploader
            .state(harness.log, &harness.store, true)
            .await;
        assert!(!state.enabled);
        assert!(state.can_send_report);
        assert_eq!(state.ingest_host.as_deref(), Some("ingest.example.test"));
        assert!(state.can_auto_share);
        assert!(!state.auto_share_enabled);
        assert_eq!(state.auto_share_expires_at_ms, None);
        assert!(!harness.root.path().join("diagnostics").exists());
        assert_eq!(harness.store.writes(), 0);
        assert!(harness.transport.gzip_calls().is_empty());
    }

    #[tokio::test]
    async fn hydrate_deletes_unusable_grant_bytes_but_leaves_empty_tombstones() {
        let harness = Harness::new();
        harness.store.put_raw(b"");
        harness.uploader.hydrate(harness.log, &harness.store).await;
        assert_eq!(harness.store.writes(), 0);
        assert!(harness.store.contains_grant());

        harness.store.put_raw(b"not json");
        let restarted = uploader_with(harness.transport.clone(), ingest());
        restarted.hydrate(harness.log, &harness.store).await;
        assert_eq!(harness.store.writes(), 1);
        assert!(!harness.store.contains_grant());
    }

    #[tokio::test]
    async fn send_report_caps_lines_and_keeps_wall_clock_anchor() {
        let harness = Harness::new();
        harness.log.set_enabled(true);
        harness
            .log
            .accept("event=38 session=7 timestamp_ms=100 trace=0 75=1000000".into());
        harness.log.process_pending();
        for chunk in 0..15u64 {
            for index in 0..240u64 {
                let seq = chunk * 240 + index;
                harness.log.accept(format!(
                    "event=29 session=7 timestamp_ms={} trace={seq} 4=1",
                    200 + seq
                ));
            }
            harness.log.process_pending();
        }
        harness.transport.reply_gzip(200);

        let report = harness
            .uploader
            .send_report(harness.log, DiagnosticCategory::Other)
            .await
            .unwrap();
        assert!(report.report_id.starts_with("PEPPY-"));
        assert_eq!(report.received_events, 3_000);

        let calls = harness.transport.gzip_calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].url, format!("{INGEST_BASE}{REPORT_LOGS_PATH}"));
        assert!(calls[0].bearer.is_none());
        let json = gunzip(&calls[0].body);
        assert!(json.len() < MAX_REPORT_BODY_BYTES);
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        let records = value["resourceLogs"][0]["scopeLogs"][0]["logRecords"]
            .as_array()
            .unwrap();
        assert_eq!(records.len(), 3_000);
        let newest = records.last().unwrap()["attributes"].as_array().unwrap();
        let estimated = newest
            .iter()
            .find(|item| item["key"] == "peppy.estimated_wall_clock_ms")
            .expect("the newest record keeps its wall-clock estimate");
        assert_eq!(estimated["value"]["intValue"], "1003699");
    }

    #[tokio::test]
    async fn send_report_fails_cleanly_for_empty_log_and_server_error() {
        let harness = Harness::new();
        let empty = harness
            .uploader
            .send_report(harness.log, DiagnosticCategory::Other)
            .await;
        assert_eq!(error_of(empty).code, UPLOAD_CODE);

        harness.log.set_enabled(true);
        harness.spool(3);
        harness.transport.reply_gzip(500);
        let failed = harness
            .uploader
            .send_report(harness.log, DiagnosticCategory::Sending)
            .await;
        let error = error_of(failed);
        assert_eq!(error.code, UPLOAD_CODE);
        assert_eq!(error.message, REPORT_FAILED);
        assert_eq!(harness.transport.gzip_calls().len(), 1);
    }

    #[tokio::test]
    async fn auto_share_mints_grant_forces_verbose_and_refuses_non_hosted() {
        let harness = Harness::new();
        harness
            .transport
            .reply_grant(200, grant_body("grant-token-secret"));
        let state = harness
            .uploader
            .set_auto_share(
                harness.log,
                &harness.store,
                || async { hosted_session() },
                true,
            )
            .await
            .unwrap();
        assert!(state.enabled);
        assert!(state.auto_share_enabled);
        assert!(state.can_auto_share);
        assert_eq!(state.auto_share_expires_at_ms, Some(GRANT_EXPIRES_MS));

        let calls = harness.transport.grant_calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].url, HOSTED_GRANT_URL);
        assert_eq!(calls[0].device_bearer, "device-bearer-secret");
        assert_eq!(calls[0].project.as_deref(), Some("peppy"));
        assert!(harness.store.contains_grant());

        let locked = harness
            .uploader
            .set_verbose_enabled(harness.log, &harness.store, true, false)
            .await;
        let error = error_of(locked);
        assert_eq!(error.code, AUTO_SHARE_CODE);
        assert_eq!(error.message, VERBOSE_LOCKED);

        harness.log.process_pending();
        let spool = harness.log.peek_spool_batch();
        assert!(spool
            .first()
            .is_some_and(|line| line.starts_with("event=38 ")));

        let other = Harness::new();
        let not_hosted = Some(SessionGrantContext {
            is_hosted: false,
            api_origin: "https://self.example.test".into(),
            device_bearer: Zeroizing::new("device-bearer-secret".into()),
        });
        for (session, uploader_ingest) in [
            (not_hosted, ingest()),
            (None, ingest()),
            (hosted_session(), None),
        ] {
            let transport: Arc<dyn DiagnosticsTransport> = other.transport.clone();
            let uploader = uploader_with(transport, uploader_ingest);
            let refused = uploader
                .set_auto_share(other.log, &other.store, || async { session.clone() }, true)
                .await;
            let error = error_of(refused);
            assert_eq!(error.code, AUTO_SHARE_CODE);
            assert_eq!(error.message, HOSTED_ONLY);
        }
        assert!(other.transport.grant_calls().is_empty());
        assert!(!other.store.contains_grant());
    }

    #[tokio::test]
    async fn turning_auto_share_off_wipes_grant_spool_and_verbose() {
        let harness = Harness::new();
        harness.mint().await;
        harness.spool(3);
        let state = harness
            .uploader
            .set_auto_share(harness.log, &harness.store, || async { None }, false)
            .await
            .unwrap();
        assert!(!state.enabled);
        assert!(!state.auto_share_enabled);
        harness.assert_ended();
        assert!(harness.transport.gzip_calls().is_empty());
    }

    #[tokio::test]
    async fn expiry_wipes_on_hydrate_and_while_running() {
        let harness = Harness::new();
        harness.mint().await;
        harness.spool(3);
        set_now(GRANT_EXPIRES_MS);
        let restarted = uploader_with(harness.transport.clone(), ingest());
        restarted.hydrate(harness.log, &harness.store).await;
        harness.assert_ended();
        set_now(T0);

        let live = Harness::new();
        live.mint().await;
        set_now(GRANT_EXPIRES_MS);
        let state = live.uploader.state(live.log, &live.store, true).await;
        assert!(!state.enabled);
        assert!(!state.auto_share_enabled);
        live.assert_ended();
        set_now(T0);
    }

    #[tokio::test]
    async fn expiry_wipes_on_flush_without_posting() {
        let harness = Harness::new();
        harness.mint().await;
        harness.spool(3);
        set_now(GRANT_EXPIRES_MS);
        harness
            .uploader
            .flush_spool_if_due(harness.log, &harness.store)
            .await;
        harness.assert_ended();
        assert!(harness.transport.gzip_calls().is_empty());
        set_now(T0);
    }

    #[tokio::test]
    async fn flush_response_arriving_after_expiry_ends_auto_share_without_acking() {
        let harness = Harness::new();
        let transport = Arc::new(BlockingTransport::default());
        let uploader = uploader_with(transport.clone(), ingest());
        transport.mock.reply_grant(200, grant_body("grant"));
        uploader
            .set_auto_share(
                harness.log,
                &harness.store,
                || async { hosted_session() },
                true,
            )
            .await
            .unwrap();
        harness.spool(3);
        let flush = uploader.flush_spool_if_due(harness.log, &harness.store);
        let expire = async {
            transport.started.notified().await;
            set_now(GRANT_EXPIRES_MS);
            transport.release.notify_one();
        };
        tokio::join!(flush, expire);
        harness.assert_ended();
        set_now(T0);
    }

    #[tokio::test]
    async fn in_flight_flush_does_not_block_state_or_clobber_concurrent_wipe() {
        let harness = Harness::new();
        let transport = Arc::new(BlockingTransport::default());
        let uploader = uploader_with(transport.clone(), ingest());
        transport.mock.reply_grant(200, grant_body("grant"));
        uploader
            .set_auto_share(
                harness.log,
                &harness.store,
                || async { hosted_session() },
                true,
            )
            .await
            .unwrap();
        harness.spool(3);
        let flush = uploader.flush_spool_if_due(harness.log, &harness.store);
        let wipe = async {
            transport.started.notified().await;
            let state = tokio::time::timeout(
                std::time::Duration::from_secs(1),
                uploader.state(harness.log, &harness.store, true),
            )
            .await
            .expect("state blocked by upload");
            assert!(state.auto_share_enabled);
            tokio::time::timeout(
                std::time::Duration::from_secs(1),
                uploader.wipe_on_lifecycle_end(harness.log, &harness.store),
            )
            .await
            .expect("wipe blocked by upload");
            harness.assert_ended();
            transport.release.notify_one();
        };
        tokio::join!(flush, wipe);
        harness.assert_ended();
    }

    #[tokio::test]
    async fn revoked_credentials_wipe_on_flush() {
        for status in [401u16, 403] {
            let harness = Harness::new();
            harness.mint().await;
            harness.spool(3);
            harness.transport.reply_gzip(status);
            harness
                .uploader
                .flush_spool_if_due(harness.log, &harness.store)
                .await;
            assert_eq!(harness.transport.gzip_calls().len(), 1);
            harness.assert_ended();
        }
    }

    #[tokio::test]
    async fn clear_logs_and_lifecycle_end_wipe_auto_share() {
        let cleared = Harness::new();
        cleared.mint().await;
        cleared.spool(3);
        let state = cleared
            .uploader
            .clear_logs(cleared.log, &cleared.store, true)
            .await
            .unwrap();
        assert_eq!(state.retained_bytes, 0);
        cleared.assert_ended();

        let signed_out = Harness::new();
        signed_out.mint().await;
        signed_out.spool(3);
        signed_out
            .uploader
            .wipe_on_lifecycle_end(signed_out.log, &signed_out.store)
            .await;
        signed_out.assert_ended();
    }

    #[tokio::test]
    async fn client_errors_drop_the_batch_without_disabling_auto_share() {
        for status in [400u16, 413] {
            let harness = Harness::new();
            harness.mint().await;
            harness.spool(3);
            harness.transport.reply_gzip(status);
            harness
                .uploader
                .flush_spool_if_due(harness.log, &harness.store)
                .await;
            assert_eq!(harness.transport.gzip_calls().len(), 1);
            assert!(harness.log.is_auto_share_active());
            assert!(harness.log.enabled());
            assert!(harness.store.contains_grant());
            assert!(harness.log.peek_spool_batch().is_empty());
        }
    }

    #[tokio::test]
    async fn server_errors_keep_the_batch_and_back_off_without_retrying() {
        let harness = Harness::new();
        harness.mint().await;
        harness.spool(3);
        let retained = harness.log.peek_spool_batch().len();
        assert!(retained > 0);
        harness.transport.reply_gzip(503);
        harness
            .uploader
            .flush_spool_if_due(harness.log, &harness.store)
            .await;
        assert_eq!(harness.log.peek_spool_batch().len(), retained);
        assert!(harness.log.is_auto_share_active());
        assert!(harness.store.contains_grant());

        harness
            .uploader
            .flush_spool_if_due(harness.log, &harness.store)
            .await;
        assert_eq!(harness.transport.gzip_calls().len(), 1);
    }

    #[tokio::test]
    async fn lifecycle_end_without_a_grant_writes_nothing() {
        let harness = Harness::new();
        harness
            .uploader
            .wipe_on_lifecycle_end(harness.log, &harness.store)
            .await;
        assert_eq!(harness.store.writes(), 0);
        assert!(!harness.root.path().join("diagnostics").exists());
    }

    #[tokio::test]
    async fn accepted_batches_are_acknowledged() {
        let harness = Harness::new();
        harness.mint().await;
        harness.spool(3);
        harness.transport.reply_gzip(200);
        harness
            .uploader
            .flush_spool_if_due(harness.log, &harness.store)
            .await;
        let calls = harness.transport.gzip_calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].url,
            format!("{INGEST_BASE}{AUTHENTICATED_LOGS_PATH}")
        );
        assert_eq!(calls[0].bearer.as_deref(), Some("grant-token-secret"));
        assert!(harness.log.peek_spool_batch().is_empty());
        assert!(harness.log.is_auto_share_active());
    }

    #[tokio::test]
    async fn restart_restores_grant_only_with_its_stream_marker() {
        let harness = Harness::new();
        harness.mint().await;
        let marked_log = harness.restarted_log();
        let marked = uploader_with(harness.transport.clone(), ingest());
        marked.hydrate(marked_log, &harness.store).await;
        assert!(marked_log.is_auto_share_active());

        let marker = harness
            .root
            .path()
            .join("diagnostics")
            .join(AUTO_SHARE_STREAM_FILE);
        fs::remove_file(&marker).unwrap();
        let unmarked_log = harness.restarted_log();
        let unmarked = uploader_with(harness.transport.clone(), ingest());
        unmarked.hydrate(unmarked_log, &harness.store).await;
        assert!(!unmarked_log.is_auto_share_active());
        assert!(!harness.store.contains_grant());
    }

    #[tokio::test]
    async fn grant_origin_compares_host_and_port_and_keeps_its_path_prefix() {
        let harness = Harness::new();
        harness.transport.reply_grant(
            200,
            grant_body_for("grant-token-secret", "https://ingest.example.test/ingest/"),
        );
        harness
            .uploader
            .set_auto_share(
                harness.log,
                &harness.store,
                || async { hosted_session() },
                true,
            )
            .await
            .unwrap();
        harness.spool(3);
        harness.transport.reply_gzip(200);
        harness
            .uploader
            .flush_spool_if_due(harness.log, &harness.store)
            .await;
        let calls = harness.transport.gzip_calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].url,
            format!("https://ingest.example.test/ingest{AUTHENTICATED_LOGS_PATH}")
        );

        let restarted_log = harness.restarted_log();
        let restarted = uploader_with(harness.transport.clone(), ingest());
        restarted.hydrate(restarted_log, &harness.store).await;
        assert!(restarted_log.is_auto_share_active());

        for url in [
            "https://evil.example.test/ingest/",
            "https://ingest.example.test:8443/ingest/",
        ] {
            let other = Harness::new();
            other
                .transport
                .reply_grant(200, grant_body_for("grant", url));
            let error = error_of(
                other
                    .uploader
                    .set_auto_share(other.log, &other.store, || async { hosted_session() }, true)
                    .await,
            );
            assert_eq!(error.code, AUTO_SHARE_CODE);
            assert_eq!(error.message, AUTO_SHARE_FAILED);
            assert_eq!(other.store.writes(), 0);
        }
    }

    #[tokio::test]
    async fn explicit_off_with_unreadable_store_and_no_known_grant_writes_nothing() {
        let harness = Harness::new();
        let store = UnreadableStore::default();
        harness
            .uploader
            .set_auto_share(harness.log, &store, || async { None }, false)
            .await
            .unwrap();
        assert_eq!(store.deletes.load(AtomicOrdering::SeqCst), 0);
        assert_eq!(store.sets.load(AtomicOrdering::SeqCst), 0);
        assert!(!harness.root.path().join("diagnostics").exists());
    }

    #[tokio::test]
    async fn explicit_off_with_known_grant_in_unreadable_store_attempts_delete_and_reports_error() {
        let harness = Harness::new();
        harness.mint().await;
        let store = UnreadableStore::default();
        let error = error_of(
            harness
                .uploader
                .set_auto_share(harness.log, &store, || async { None }, false)
                .await,
        );
        assert_eq!(error.code, storage_error().code);
        assert_eq!(store.deletes.load(AtomicOrdering::SeqCst), 1);
        assert!(!harness.log.is_auto_share_active());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn restart_does_not_reactivate_when_grant_and_stream_cannot_be_removed() {
        let harness = Harness::new();
        harness.mint().await;
        let directory = harness.root.path().join("diagnostics");
        let marker = directory.join(AUTO_SHARE_STREAM_FILE);
        let stream_id = fs::read_to_string(&marker).unwrap();
        let _locked = ReadOnlyDirectory::lock(directory.clone());

        let failing = FailingDeleteStore(&harness.store);
        let error = error_of(
            harness
                .uploader
                .set_auto_share(harness.log, &failing, || async { None }, false)
                .await,
        );
        assert_eq!(error.code, "diagnostics-storage");
        assert_eq!(error.message, CLEANUP_RECORDED_MESSAGE);
        assert!(harness.store.contains_grant());
        assert_eq!(fs::read_to_string(&marker).unwrap(), stream_id);
        let revoked = fs::read_to_string(harness.root.path().join(REVOKED_STREAMS_FILE)).unwrap();
        assert!(revoked.lines().any(|line| line == stream_id));

        // The preference could not be removed either, so a restart still reads it as on. Only the
        // revocation keeps the stored grant from being restored.
        let restarted_log = harness.restarted_log();
        assert!(restarted_log.enabled());
        let restarted = uploader_with(harness.transport.clone(), ingest());
        restarted.hydrate(restarted_log, &failing).await;
        assert!(!restarted_log.is_auto_share_active());
        assert!(
            !restarted
                .state(restarted_log, &failing, true)
                .await
                .auto_share_enabled
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unpersisted_revocation_reports_that_consent_may_remain() {
        let harness = Harness::new();
        harness.mint().await;
        let directory = harness.root.path().join("diagnostics");
        let marker = directory.join(AUTO_SHARE_STREAM_FILE);
        // Both the diagnostics directory and its parent refuse writes, so the revocation cannot be
        // saved. The guards restore write access before the temporary directory is removed.
        let _locked_directory = ReadOnlyDirectory::lock(directory.clone());
        let _locked_parent = ReadOnlyDirectory::lock(harness.root.path().to_path_buf());

        let failing = FailingDeleteStore(&harness.store);
        let error = error_of(
            harness
                .uploader
                .set_auto_share(harness.log, &failing, || async { None }, false)
                .await,
        );
        assert_eq!(error.code, "diagnostics-revocation-unpersisted");
        assert_eq!(error.message, REVOCATION_UNPERSISTED_MESSAGE);
        assert!(harness.store.contains_grant());
        assert!(marker.exists());
        assert!(!harness.root.path().join(REVOKED_STREAMS_FILE).exists());
        assert!(
            harness
                .uploader
                .state(harness.log, &failing, true)
                .await
                .storage_error
        );
    }

    #[tokio::test]
    async fn verbose_on_after_failed_grant_delete_does_not_resurrect_auto_share() {
        let harness = Harness::new();
        harness.mint().await;
        let marker = harness
            .root
            .path()
            .join("diagnostics")
            .join(AUTO_SHARE_STREAM_FILE);
        let failing = FailingDeleteStore(&harness.store);
        assert!(harness
            .uploader
            .set_auto_share(harness.log, &failing, || async { None }, false)
            .await
            .is_err());
        assert!(harness.store.contains_grant());
        assert!(!marker.exists());

        harness
            .uploader
            .set_verbose_enabled(harness.log, &failing, true, true)
            .await
            .unwrap();
        assert!(!marker.exists());

        let restarted_log = harness.restarted_log();
        assert!(restarted_log.enabled());
        let restarted = uploader_with(harness.transport.clone(), ingest());
        restarted.hydrate(restarted_log, &failing).await;
        assert!(!restarted_log.is_auto_share_active());
        assert!(!marker.exists());
        let state = restarted.state(restarted_log, &failing, true).await;
        assert!(!state.auto_share_enabled);
        assert!(state.enabled, "manual Verbose stays on after restart");
    }

    #[test]
    fn grant_debug_never_prints_the_token() {
        let grant = StoredGrant {
            grant_token: "grant-token-secret".into(),
            expires_at_ms: GRANT_EXPIRES_MS,
            stream_id: "stream-1".into(),
            ingest_url: INGEST_BASE.into(),
        };
        assert!(!format!("{grant:?}").contains("grant-token-secret"));
        let session = hosted_session().unwrap();
        assert!(!format!("{session:?}").contains("device-bearer-secret"));
    }
}
