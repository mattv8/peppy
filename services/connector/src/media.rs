//! Inbound media pass. Each queued attachment is fetched through the bridge, sealed into the core
//! media store, linked to its message, uploaded, and published as available. A row moves
//! `fetch` -> `upload` -> deleted.
//!
//! A terminal decision is durable before any cleanup: the row moves to `publish` with its terminal
//! state, `cleanup_pending`, and the prepared object still owed a discard. The decision write must
//! commit before anything else happens; a failed write leaves the row as it was. Then the slot's link
//! is released, the owed object is discarded, the terminal state is captured, and the row is deleted.
//! A stop or an error at any step resumes from the row: never a fetch and never an upload. The capture
//! is idempotent: a slot already in the terminal state is not captured again. An absent upload
//! candidate counts as uploaded only when the core confirms the descriptor.
//!
//! Every await is followed by a cancel check, so a stop never starts another step. Logs carry counts
//! and codes only: never media refs, names or bytes.

use std::{collections::HashMap, future::Future};

use peppy_client_core::{
    AttachmentId, DiscardOutcome, Error as CoreError,
    networks::payload::{NetworkAttachmentState, NetworkAttachmentUpdate, NetworkMessageUpdate},
};
use peppy_domain::MessageId;
#[cfg(feature = "test-support")]
use peppy_gateway_simulator::upload_one_media_stopping_after_finalize;
use peppy_gateway_simulator::{MediaUploadFailure, upload_one_media_outcome, worker_retention};
use rusqlite::params;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    bridge::{BridgeSupervisor, MediaFetchError},
    inbound::MEDIA_MAX_BYTES,
    runtime::{VaultRuntime, lock, now_ms},
};

/// Rows fetched per pass. Fetches run one at a time, at most this many per pass; the bridge's own
/// four-permit semaphore is the protocol bound.
const FETCH_BATCH: usize = 4;
/// Rows uploaded per pass, one upload at a time.
const UPLOAD_BATCH: usize = 16;
/// Attempts before a fetch or upload failure becomes terminal.
const MAX_ATTEMPTS: i64 = 5;
/// Waits after failed attempts one to four. The fifth failure is terminal, so no six-hour wait is
/// ever needed. A failed publish or cleanup reuses the last wait.
const BACKOFF_MS: [i64; 4] = [60_000, 5 * 60_000, 30 * 60_000, 2 * 60 * 60_000];
/// Allows the bounded queue to advance past inert rows without consuming retry attempts.
const INERT_RECHECK_MS: i64 = 2 * 24 * 60 * 60 * 1000;
/// The due rows of one state, oldest first. The `pending_media_due` index serves the filter.
pub(crate) const DUE_ROWS_SQL: &str =
    "SELECT message_id, slot, media_ref, network, account_id, media_type, name, byte_size,
            attachment_id, attempts, publish_state, state, cleanup_pending
     FROM pending_media
     WHERE state = ?1 AND next_attempt_ms <= ?2
     ORDER BY received_at_ms, message_id, slot
     LIMIT ?3";

/// A simulated crash, for the recovery tests: the pass returns at this point and leaves the state it
/// had reached. Only a test can arm one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrashPoint {
    /// After the prepared object is linked to its slot, before the row records it.
    AfterLink,
    /// After the server finalized the upload, before the local mark.
    AfterFinalize,
    /// After the publish of `Available`, before the row is deleted.
    AfterCapture,
    /// After the slot's link and prepared object are released, before the terminal capture.
    AfterRelease,
    /// After the terminal capture, before the row is deleted: the delete is lost.
    AfterTerminalCapture,
}

/// Where media bytes come from. The bridge implements it; tests use a fake.
pub trait MediaSource: Sync {
    /// Fetches one attachment's bytes, at most `max_bytes` long. Dropping the future cancels the
    /// fetch.
    fn fetch_media<'a>(
        &'a self,
        network: &'a str,
        account_id: &'a str,
        media_ref: &'a str,
        max_bytes: u64,
    ) -> impl Future<Output = Result<Zeroizing<Vec<u8>>, MediaFetchError>> + Send + 'a;
}

impl MediaSource for BridgeSupervisor {
    fn fetch_media<'a>(
        &'a self,
        network: &'a str,
        account_id: &'a str,
        media_ref: &'a str,
        max_bytes: u64,
    ) -> impl Future<Output = Result<Zeroizing<Vec<u8>>, MediaFetchError>> + Send + 'a {
        BridgeSupervisor::fetch_media(self, network, account_id, media_ref, max_bytes)
    }
}

/// One `pending_media` row.
struct Row {
    message_id: String,
    slot: i64,
    media_ref: String,
    network: String,
    account_id: String,
    media_type: String,
    name: String,
    byte_size: i64,
    attachment_id: Option<String>,
    attempts: i64,
    publish_state: Option<String>,
    state: String,
    cleanup_pending: bool,
}

impl Row {
    fn message(&self) -> Option<MessageId> {
        Uuid::parse_str(&self.message_id).ok().map(MessageId)
    }

    fn slot(&self) -> Option<u8> {
        u8::try_from(self.slot).ok()
    }

    /// The prepared object this row still owes a discard, when one is recorded.
    fn owed(&self) -> Option<AttachmentId> {
        self.attachment_id
            .as_deref()
            .and_then(|id| Uuid::parse_str(id).ok())
            .map(AttachmentId)
    }

    fn authorized(&self, runtime: &VaultRuntime) -> Result<bool, CoreError> {
        let (Some(message), Some(slot)) = (self.message(), self.slot()) else {
            return Ok(false);
        };
        runtime
            .client
            .network_media_authorized(message, slot, &self.network, &self.account_id)
    }

    fn pending(&self, runtime: &VaultRuntime) -> Result<bool, CoreError> {
        let (Some(message), Some(slot)) = (self.message(), self.slot()) else {
            return Ok(false);
        };
        Ok(self.authorized(runtime)?
            && runtime
                .client
                .network_attachment_slot_state(message, slot)?
                == Some(NetworkAttachmentState::Pending))
    }
}

/// A terminal decision for a slot that no later attempt can change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Terminal {
    Failed,
    QuotaFull,
}

impl Terminal {
    fn state(self) -> NetworkAttachmentState {
        match self {
            Self::Failed => NetworkAttachmentState::Failed,
            Self::QuotaFull => NetworkAttachmentState::QuotaFull,
        }
    }
}

/// What a publish writes to the message: the available descriptor, or a terminal decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Publish {
    Available,
    Terminal(Terminal),
}

impl Publish {
    fn code(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Terminal(Terminal::Failed) => "failed",
            Self::Terminal(Terminal::QuotaFull) => "quota_full",
        }
    }

    fn from_code(code: &str) -> Option<Self> {
        match code {
            "available" => Some(Self::Available),
            "failed" => Some(Self::Terminal(Terminal::Failed)),
            "quota_full" => Some(Self::Terminal(Terminal::QuotaFull)),
            _ => None,
        }
    }
}

/// Runs one media pass: publish the rows waiting on a publish, fetch the due `fetch` rows, then
/// upload the due `upload` rows. Every step re-checks `cancel` and `gate_open` before it changes
/// state, and an in-flight fetch, negotiation or upload is dropped as soon as `cancel` fires. The
/// caller holds the vault work lock.
pub(crate) async fn media_pass<S: MediaSource>(
    runtime: &VaultRuntime,
    source: &S,
    cancel: &CancellationToken,
    gate_open: impl Fn() -> bool,
) {
    let live = || !cancel.is_cancelled() && gate_open();
    if !live() {
        return;
    }
    publish_rows(runtime, &live);
    for row in due_rows(runtime, "fetch", FETCH_BATCH).unwrap_or_default() {
        if !live() {
            return;
        }
        fetch_row(runtime, source, cancel, &row, &live).await;
    }
    upload_rows(runtime, cancel, &live).await;
}

async fn fetch_row<S: MediaSource>(
    runtime: &VaultRuntime,
    source: &S,
    cancel: &CancellationToken,
    row: &Row,
    live: &impl Fn() -> bool,
) {
    if !admit(runtime, row, row.pending(runtime)) {
        return;
    }
    let (Some(message), Some(slot)) = (row.message(), row.slot()) else {
        return;
    };
    // A link from an earlier attempt already holds the sealed bytes: resume at the upload.
    match runtime.client.network_media_link(message, slot) {
        Ok(Some((attachment_id, _uploaded))) => {
            set_upload(runtime, row, attachment_id);
            return;
        }
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(error = %error, "reading the media link failed; will retry");
            defer(runtime, row, BACKOFF_MS[0]);
            return;
        }
    }
    let cap = u64::try_from(row.byte_size)
        .ok()
        .filter(|size| *size > 0)
        .unwrap_or(MEDIA_MAX_BYTES)
        .min(MEDIA_MAX_BYTES);
    let fetched = tokio::select! {
        biased;
        () = cancel.cancelled() => return,
        result = source.fetch_media(&row.network, &row.account_id, &row.media_ref, cap) => result,
    };
    // A stop or loss of authority that arrived with the result decides nothing.
    if !live() || !admit(runtime, row, row.pending(runtime)) {
        return;
    }
    let bytes = match fetched {
        Ok(bytes) => bytes,
        Err(error) => return fetch_failed(runtime, row, &error),
    };
    let prepared = runtime
        .client
        .prepare_attachment_from_bytes(&bytes, &row.media_type, &row.name);
    // The plaintext is no longer needed once it is sealed; dropping it zeroizes the buffer.
    drop(bytes);
    let Ok(info) = prepared else {
        tracing::warn!("preparing fetched media failed; row dropped");
        return delete_row(runtime, row);
    };
    if let Err(error) = runtime
        .client
        .link_network_media(message, slot, info.attachment_id)
    {
        // The prepared object was never linked, so no upload can pick it up. Discard it; a
        // discard failure only leaves an unreferenced, unuploaded object behind.
        tracing::warn!(error = %error, "linking fetched media failed; row dropped");
        if let Err(error) = runtime
            .client
            .discard_unreferenced_attachment(info.attachment_id)
        {
            tracing::error!(error = %error, "discarding an unlinked prepared object failed");
        }
        return delete_row(runtime, row);
    }
    // The link is kept even when a stop arrived: the next pass resumes from it, with no refetch.
    if crash_now(runtime, CrashPoint::AfterLink) {
        return;
    }
    if !live() {
        return;
    }
    set_upload(runtime, row, info.attachment_id);
}

/// The table in the design: a bridge refusal, an oversize or a protocol violation is terminal;
/// an unavailable bridge or a timeout is retried with backoff.
fn fetch_failed(runtime: &VaultRuntime, row: &Row, error: &MediaFetchError) {
    match error {
        MediaFetchError::Unavailable | MediaFetchError::Timeout => {
            tracing::warn!(error = %error, "media fetch deferred");
            retry_or_fail(runtime, row);
        }
        MediaFetchError::Bridge(code) => {
            tracing::warn!(code = %code, "media fetch refused by the bridge");
            finish(runtime, row, Terminal::Failed);
        }
        MediaFetchError::Protocol | MediaFetchError::TooLarge => {
            tracing::warn!(error = %error, "media fetch failed");
            finish(runtime, row, Terminal::Failed);
        }
    }
}

/// Uploads the due `upload` rows one at a time, then publishes each as available.
async fn upload_rows(runtime: &VaultRuntime, cancel: &CancellationToken, live: &impl Fn() -> bool) {
    if !live() {
        return;
    }
    let rows = match due_rows(runtime, "upload", UPLOAD_BATCH) {
        Ok(rows) if rows.is_empty() => return,
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(error = %error, "reading uploadable media failed");
            return;
        }
    };
    let Ok(objects) = runtime.client.pending_uploads() else {
        tracing::warn!("listing pending uploads failed");
        return;
    };
    let mut pending: HashMap<AttachmentId, peppy_client_core::CipherObject> =
        HashMap::with_capacity(objects.len());
    for object in objects {
        pending.entry(object.attachment_id).or_insert(object);
    }
    let rows = filter_uploadable_rows(runtime, rows);
    if rows.is_empty() {
        return;
    }
    for row in &rows {
        if row.owed().is_some_and(|id| !pending.contains_key(&id)) {
            publish_if_descriptor_present(runtime, row);
        }
    }
    if !rows.iter().any(|row| {
        admit(runtime, row, row.pending(runtime))
            && row.owed().is_some_and(|id| pending.contains_key(&id))
    }) {
        return;
    }
    let negotiated = tokio::select! {
        biased;
        () = cancel.cancelled() => return,
        result = worker_retention::negotiate(
            &runtime.transport,
            &runtime.client,
            runtime.credential.as_str(),
        ) => result,
    };
    if !live() {
        return;
    }
    let Ok(retention) = negotiated else {
        tracing::warn!("retention negotiation failed; media upload deferred");
        return;
    };
    for row in &rows {
        if !live() || !upload_one_row(runtime, cancel, live, retention, row, &pending).await {
            return;
        }
    }
}

/// Keeps the rows that still need an upload. Rows settled while checking are dropped.
fn filter_uploadable_rows(runtime: &VaultRuntime, rows: Vec<Row>) -> Vec<Row> {
    rows.into_iter()
        .filter(|row| admits_upload(runtime, row))
        .collect()
}

/// Whether a due row is still owed an upload. Settles the row when it is already linked or
/// inert, so a `false` return means the row must not be uploaded in this pass.
fn admits_upload(runtime: &VaultRuntime, row: &Row) -> bool {
    let pending = match row.pending(runtime) {
        Ok(pending) => pending,
        Err(error) => {
            admit(runtime, row, Err(error));
            return false;
        }
    };
    if !pending {
        let available = match (row.message(), row.slot(), row.owed()) {
            (Some(message), Some(slot), Some(owed)) => (|| -> Result<bool, CoreError> {
                Ok(row.authorized(runtime)?
                    && runtime
                        .client
                        .network_attachment_slot_state(message, slot)?
                        == Some(NetworkAttachmentState::Available)
                    && runtime
                        .client
                        .network_media_link(message, slot)?
                        .is_some_and(|(id, uploaded)| id == owed && uploaded))
            })(),
            _ => Ok(false),
        };
        if admit(runtime, row, available) {
            publish_if_descriptor_present(runtime, row);
        }
        return false;
    }
    let (Some(message), Some(slot), Some(owed)) = (row.message(), row.slot(), row.owed()) else {
        defer_inert(runtime, row);
        return false;
    };
    let linked = runtime
        .client
        .network_media_link(message, slot)
        .map(|link| link.is_some_and(|(id, _)| id == owed));
    admit(runtime, row, linked)
}

/// Uploads one due row and publishes or settles it. Returns `false` when the pass must stop.
async fn upload_one_row(
    runtime: &VaultRuntime,
    cancel: &CancellationToken,
    live: &impl Fn() -> bool,
    retention: bool,
    row: &Row,
    pending: &HashMap<AttachmentId, peppy_client_core::CipherObject>,
) -> bool {
    if !admit(runtime, row, row.pending(runtime)) {
        return true;
    }
    let Some(attachment_id) = row.owed() else {
        return true;
    };
    let Some(object) = pending.get(&attachment_id) else {
        // Not pending any more. Only a descriptor the core confirms counts as uploaded.
        return true;
    };
    let (Some(message), Some(slot)) = (row.message(), row.slot()) else {
        return true;
    };
    if !admit(
        runtime,
        row,
        runtime
            .client
            .network_media_link(message, slot)
            .map(|link| link.is_some_and(|(id, _)| id == attachment_id)),
    ) {
        return true;
    }
    let uploaded = tokio::select! {
        biased;
        () = cancel.cancelled() => return false,
        result = upload_step(runtime, retention, object) => result,
    };
    // None is a simulated crash after the server finalized the object: stop here.
    let Some(uploaded) = uploaded else {
        return false;
    };
    // A stop or loss of authority with the upload result publishes nothing. The object stays
    // resumable: the next pass finds it not pending and publishes it.
    if !live() || !admit(runtime, row, row.authorized(runtime)) {
        return false;
    }
    match uploaded {
        Ok(()) => {
            let published = publish_available(runtime, row);
            if published.is_ok() && crash_now(runtime, CrashPoint::AfterCapture) {
                return false;
            }
            settle(runtime, row, Publish::Available, published);
        }
        Err(MediaUploadFailure::Quota) => {
            tracing::warn!("media upload refused by the vault quota or storage policy");
            finish(runtime, row, Terminal::QuotaFull);
        }
        Err(MediaUploadFailure::Failed) => {
            tracing::warn!("media upload refused by the server");
            finish(runtime, row, Terminal::Failed);
        }
        Err(MediaUploadFailure::FreshPairingRequired) => {
            tracing::warn!("media upload needs fresh pairing; pass stopped");
            return false;
        }
        Err(MediaUploadFailure::Retry | MediaUploadFailure::Local) => {
            tracing::warn!("media upload deferred; the attachment is kept");
            retry_or_fail(runtime, row);
        }
    }
    true
}

/// An upload that is no longer pending is published only when the core confirms its descriptor. A
/// failed read changes nothing: the row keeps its state and attempt count and is read again on a
/// later pass. Never publish Available on a guess.
fn publish_if_descriptor_present(runtime: &VaultRuntime, row: &Row) {
    match slot_object(runtime, row) {
        Ok(SlotObject::Uploaded) => {
            settle(
                runtime,
                row,
                Publish::Available,
                publish_available(runtime, row),
            );
        }
        Ok(_) => retry_or_fail(runtime, row),
        Err(error) => {
            tracing::warn!(error = %error, "reading the slot's upload state failed; kept for a later pass");
            defer(runtime, row, BACKOFF_MS[0]);
        }
    }
}

/// What the core reports for a slot's prepared object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotObject {
    /// No link: nothing prepared is attached to the slot.
    Unlinked,
    /// Linked, and not uploaded: the prepared object is owed a discard if the slot is terminal.
    Unuploaded(AttachmentId),
    /// Linked and uploaded with its descriptor: the upload is done, and its publish is owed.
    Uploaded,
}

/// The core's report for the slot, or the read error. Every decision that depends on the slot's
/// object goes through here, and only a positive report can decide anything.
fn slot_object(runtime: &VaultRuntime, row: &Row) -> Result<SlotObject, CoreError> {
    let (Some(message), Some(slot)) = (row.message(), row.slot()) else {
        return Ok(SlotObject::Unlinked);
    };
    if runtime.take_link_state_fault() {
        return Err(CoreError::Database);
    }
    Ok(
        match runtime.client.network_media_link_state(message, slot)? {
            None => SlotObject::Unlinked,
            Some(link) if link.descriptor_present => SlotObject::Uploaded,
            Some(link) => SlotObject::Unuploaded(link.attachment_id),
        },
    )
}

/// One single-object upload. `None` is a simulated crash after the server finalized the object.
#[cfg(feature = "test-support")]
async fn upload_step(
    runtime: &VaultRuntime,
    retention: bool,
    object: &peppy_client_core::CipherObject,
) -> Option<Result<(), MediaUploadFailure>> {
    if runtime.take_crash_point(CrashPoint::AfterFinalize) {
        let _ = upload_one_media_stopping_after_finalize(
            &runtime.client,
            &runtime.transport,
            runtime.credential.as_str(),
            retention,
            object,
        )
        .await;
        return None;
    }
    Some(
        upload_one_media_outcome(
            &runtime.client,
            &runtime.transport,
            runtime.credential.as_str(),
            retention,
            object,
        )
        .await,
    )
}

#[cfg(not(feature = "test-support"))]
async fn upload_step(
    runtime: &VaultRuntime,
    retention: bool,
    object: &peppy_client_core::CipherObject,
) -> Option<Result<(), MediaUploadFailure>> {
    Some(
        upload_one_media_outcome(
            &runtime.client,
            &runtime.transport,
            runtime.credential.as_str(),
            retention,
            object,
        )
        .await,
    )
}

/// Resumes the rows waiting on a publish. A terminal row finishes its cleanup, then its capture; an
/// available row is captured again. Nothing is fetched or uploaded here.
fn publish_rows(runtime: &VaultRuntime, live: &impl Fn() -> bool) {
    for row in due_rows(runtime, "publish", FETCH_BATCH).unwrap_or_default() {
        if !live() {
            return;
        }
        match row.publish_state.as_deref().and_then(Publish::from_code) {
            Some(Publish::Available) => {
                if !admit(runtime, &row, row.authorized(runtime)) {
                    continue;
                }
                settle(
                    runtime,
                    &row,
                    Publish::Available,
                    publish_available(runtime, &row),
                );
            }
            Some(Publish::Terminal(terminal)) => {
                if !admit(runtime, &row, row.authorized(runtime)) {
                    continue;
                }
                resume_terminal(runtime, &row, terminal, row.cleanup_pending, row.owed());
            }
            None => delete_row(runtime, &row),
        }
    }
}

fn publish_available(runtime: &VaultRuntime, row: &Row) -> Result<(), CoreError> {
    if runtime.take_publish_fault() {
        return Err(CoreError::Database);
    }
    let (Some(message), Some(slot)) = (row.message(), row.slot()) else {
        return Err(CoreError::InvalidRequest("network media"));
    };
    runtime.note_available();
    runtime
        .client
        .capture_network_media_available(message, slot)
        .map(drop)
}

/// The terminal capture. Idempotent: a slot already in the terminal state is not captured again, so
/// a capture that committed before its row delete was lost is not published twice.
fn publish_terminal(
    runtime: &VaultRuntime,
    row: &Row,
    terminal: Terminal,
) -> Result<(), CoreError> {
    if runtime.take_publish_fault() {
        return Err(CoreError::Database);
    }
    let (Some(message), Some(slot)) = (row.message(), row.slot()) else {
        return Err(CoreError::InvalidRequest("network media"));
    };
    if runtime
        .client
        .network_attachment_slot_state(message, slot)?
        == Some(terminal.state())
    {
        return Ok(());
    }
    let update = NetworkMessageUpdate {
        message_id: message,
        body: None,
        deleted: false,
        attachments: vec![NetworkAttachmentUpdate {
            slot,
            state: terminal.state(),
            attachment: None,
        }],
        updated_at_ms: now_ms(),
    };
    runtime.note_capture();
    runtime
        .client
        .capture_network_message_update(update)
        .map(drop)
}

/// Settles one publish: delete on success, on a stale update, and when the target is permanently
/// gone; keep the row in `publish` for a transient core error.
fn settle(runtime: &VaultRuntime, row: &Row, publish: Publish, result: Result<(), CoreError>) {
    match result {
        Ok(()) => {
            if matches!(publish, Publish::Terminal(_))
                && crash_now(runtime, CrashPoint::AfterTerminalCapture)
            {
                return;
            }
            delete_row(runtime, row);
        }
        Err(CoreError::InvalidRequest(_) | CoreError::NotFound) => {
            tracing::warn!("media target is gone; publish settled");
            delete_row(runtime, row);
        }
        Err(error) => {
            tracing::warn!(error = %error, "publishing media failed; will retry");
            schedule(
                runtime,
                row,
                "publish",
                row.attempts + 1,
                Some(publish.code()),
            );
        }
    }
}

/// Counts a failed attempt. The next attempt waits for the backoff; the last one is terminal.
fn retry_or_fail(runtime: &VaultRuntime, row: &Row) {
    let attempts = row.attempts + 1;
    if attempts >= MAX_ATTEMPTS {
        return finish(runtime, row, Terminal::Failed);
    }
    schedule(runtime, row, &row.state, attempts, None);
}

/// Temporarily moves an inspected inert row out of the due batch without changing custody or retries.
fn defer_inert(runtime: &VaultRuntime, row: &Row) {
    defer(runtime, row, INERT_RECHECK_MS);
}

fn defer(runtime: &VaultRuntime, row: &Row, delay_ms: i64) {
    write_state(
        runtime,
        "UPDATE pending_media SET next_attempt_ms=?3 WHERE message_id=?1 AND slot=?2 AND state=?4",
        params![
            row.message_id,
            row.slot,
            now_ms().saturating_add(delay_ms),
            row.state
        ],
        true,
    );
}

/// Preserve custody and attempts on a negative or indeterminate core read.
fn admit(runtime: &VaultRuntime, row: &Row, result: Result<bool, CoreError>) -> bool {
    match result {
        Ok(true) => true,
        Ok(false) => {
            defer_inert(runtime, row);
            false
        }
        Err(error) => {
            tracing::warn!(error = %error, "reading media authority or link failed; will retry");
            defer(runtime, row, BACKOFF_MS[0]);
            false
        }
    }
}

/// Schedules the next attempt. Returns false, after logging, when the write did not commit; the row
/// then keeps its previous state and attempt count.
fn schedule(
    runtime: &VaultRuntime,
    row: &Row,
    state: &str,
    attempts: i64,
    publish_state: Option<&str>,
) -> bool {
    let index = usize::try_from(attempts - 1)
        .unwrap_or(0)
        .min(BACKOFF_MS.len() - 1);
    write_state(
        runtime,
        "UPDATE pending_media SET state = ?3, attempts = ?4, next_attempt_ms = ?5, publish_state = COALESCE(?6, publish_state)
         WHERE message_id = ?1 AND slot = ?2",
        params![
            row.message_id,
            row.slot,
            state,
            attempts,
            now_ms() + BACKOFF_MS[index],
            publish_state,
        ],
        true,
    )
}

/// Records the terminal decision durably, then resumes it. The read that decides it fails closed: a
/// failed read leaves the row unchanged, to be read again later. A slot whose upload has a descriptor
/// is not terminal: its publish is owed. Only a positive "unlinked" or "linked and unuploaded" report
/// records a decision, and only the unuploaded object is recorded as owed a discard. The decision
/// must commit before any cleanup or capture starts.
fn finish(runtime: &VaultRuntime, row: &Row, terminal: Terminal) {
    let owed = match slot_object(runtime, row) {
        Ok(SlotObject::Uploaded) => {
            settle(
                runtime,
                row,
                Publish::Available,
                publish_available(runtime, row),
            );
            return;
        }
        Ok(SlotObject::Unuploaded(attachment_id)) => Some(attachment_id),
        Ok(SlotObject::Unlinked) => None,
        Err(error) => {
            tracing::warn!(error = %error, "reading the slot's upload state failed; decision deferred");
            defer(runtime, row, BACKOFF_MS[0]);
            return;
        }
    };
    let recorded = write_state(
        runtime,
        "UPDATE pending_media SET state = 'publish', publish_state = ?3, cleanup_pending = 1,
                attempts = 0, next_attempt_ms = 0, attachment_id = ?4
         WHERE message_id = ?1 AND slot = ?2",
        params![
            row.message_id,
            row.slot,
            Publish::Terminal(terminal).code(),
            owed.map(|id| id.to_string()),
        ],
        true,
    );
    if recorded {
        resume_terminal(runtime, row, terminal, true, owed);
    }
}

/// Finishes a recorded terminal decision: the cleanup if it is owed, then the capture, then the
/// delete. A cleanup that fails keeps the row in `publish` with `cleanup_pending`. A cleanup that
/// finds the object uploaded resumes the publish of `Available` instead of the terminal state.
fn resume_terminal(
    runtime: &VaultRuntime,
    row: &Row,
    terminal: Terminal,
    cleanup_pending: bool,
    owed: Option<AttachmentId>,
) {
    if cleanup_pending {
        match release(runtime, row, owed) {
            Release::Done => {}
            Release::Retry => return,
            Release::Uploaded => {
                settle(
                    runtime,
                    row,
                    Publish::Available,
                    publish_available(runtime, row),
                );
                return;
            }
        }
    }
    if crash_now(runtime, CrashPoint::AfterRelease) {
        return;
    }
    let result = publish_terminal(runtime, row, terminal);
    settle(runtime, row, Publish::Terminal(terminal), result);
}

/// What the cleanup found and did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Release {
    /// The slot is unlinked and any owed object is gone or kept by a reference: the terminal capture
    /// may proceed.
    Done,
    /// The owed object is uploaded: nothing was unlinked, and its descriptor is published.
    Uploaded,
    /// The cleanup did not finish. The row stays in `publish` with `cleanup_pending`.
    Retry,
}

/// Releases the slot's link and the prepared object owed a discard. Order matters: the slot's object
/// is read before anything is unlinked, because an unlinked object reports as referenced, and
/// because a linked, uploaded object must be published, not released. The owed object is then
/// discarded only through the core's guarded `discard_unuploaded_attachment`, so the uploaded check
/// is made again, under the core's lock. A retry sees no link and relies on that guard: the owed
/// id is cleared only on `Discarded` or `AlreadyGone`, or once the guard keeps the object.
fn release(runtime: &VaultRuntime, row: &Row, owed: Option<AttachmentId>) -> Release {
    let (Some(message), Some(slot)) = (row.message(), row.slot()) else {
        return Release::Done;
    };
    if owed.is_some() {
        match slot_object(runtime, row) {
            Ok(SlotObject::Uploaded) => return Release::Uploaded,
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(error = %error, "reading the slot before cleanup failed; will retry");
                schedule(runtime, row, "publish", row.attempts + 1, None);
                return Release::Retry;
            }
        }
    }
    let unlinked = runtime
        .client
        .abandon_network_media(message, slot)
        .and_then(|()| {
            if runtime.take_release_fault() {
                Err(CoreError::Database)
            } else {
                Ok(())
            }
        });
    let discarded = match (unlinked, owed) {
        (Err(error), _) => Err(error),
        (Ok(()), None) => Ok(DiscardOutcome::AlreadyGone),
        (Ok(()), Some(attachment_id)) => {
            runtime.client.discard_unuploaded_attachment(attachment_id)
        }
    };
    match discarded {
        Ok(
            DiscardOutcome::Discarded
            | DiscardOutcome::AlreadyGone
            | DiscardOutcome::KeptReferenced,
        ) => {
            // The owed id is cleared. A failed clear is harmless: the next pass repeats the release,
            // and each step is idempotent.
            write_state(
                runtime,
                "UPDATE pending_media SET cleanup_pending = 0, attachment_id = NULL
                 WHERE message_id = ?1 AND slot = ?2",
                params![row.message_id, row.slot],
                false,
            );
            Release::Done
        }
        Ok(DiscardOutcome::KeptUploaded) => {
            // The guard kept an object it reads as uploaded. The owed id is released only when the core
            // confirms a remote descriptor for it; otherwise the object is kept and the cleanup retries.
            let confirmed = match owed {
                Some(attachment_id) => matches!(
                    runtime.client.attachment_remote_object_id(attachment_id),
                    Ok(Some(_))
                ),
                None => false,
            };
            if confirmed {
                write_state(
                    runtime,
                    "UPDATE pending_media SET cleanup_pending = 0, attachment_id = NULL
                     WHERE message_id = ?1 AND slot = ?2",
                    params![row.message_id, row.slot],
                    false,
                );
                Release::Done
            } else {
                tracing::error!(
                    "an owed object is kept without a confirmed descriptor; cleanup retried"
                );
                schedule(runtime, row, "publish", row.attempts + 1, None);
                Release::Retry
            }
        }
        Err(error) => {
            tracing::error!(error = %error, "releasing the media link or object failed; will retry");
            schedule(runtime, row, "publish", row.attempts + 1, None);
            Release::Retry
        }
    }
}

fn set_upload(runtime: &VaultRuntime, row: &Row, attachment_id: AttachmentId) -> bool {
    write_state(
        runtime,
        "UPDATE pending_media SET state = 'upload', attachment_id = ?3, attempts = 0, next_attempt_ms = 0
         WHERE message_id = ?1 AND slot = ?2",
        params![row.message_id, row.slot, attachment_id.to_string()],
        true,
    )
}

/// Deletes the row. A failed delete is logged and the row stays: the next pass repeats the
/// idempotent steps that remain.
fn delete_row(runtime: &VaultRuntime, row: &Row) {
    write_state(
        runtime,
        "DELETE FROM pending_media WHERE message_id = ?1 AND slot = ?2",
        params![row.message_id, row.slot],
        false,
    );
}

/// The rows in `state` whose next attempt is due, oldest first.
fn due_rows(
    runtime: &VaultRuntime,
    state: &str,
    limit: usize,
) -> Result<Vec<Row>, rusqlite::Error> {
    let connection = lock(&runtime.state);
    let mut statement = connection.prepare(DUE_ROWS_SQL)?;
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let rows = statement
        .query_map(params![state, now_ms(), limit], |row| {
            Ok(Row {
                message_id: row.get(0)?,
                slot: row.get(1)?,
                media_ref: row.get(2)?,
                network: row.get(3)?,
                account_id: row.get(4)?,
                media_type: row.get(5)?,
                name: row.get(6)?,
                byte_size: row.get(7)?,
                attachment_id: row.get(8)?,
                attempts: row.get(9)?,
                publish_state: row.get(10)?,
                state: row.get(11)?,
                cleanup_pending: row.get(12)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// One write to the connector's media state. Returns false, after logging, when the write failed,
/// or when `exactly_one` is set and the write did not touch exactly one row. Callers that write
/// ahead stop on false: nothing downstream may start on a write that did not commit.
fn write_state(
    runtime: &VaultRuntime,
    sql: &str,
    values: &[&dyn rusqlite::ToSql],
    exactly_one: bool,
) -> bool {
    match lock(&runtime.state).execute(sql, values) {
        Ok(changed) if !exactly_one || changed == 1 => true,
        Ok(changed) => {
            tracing::error!(
                changed,
                "connector media state write touched an unexpected row count"
            );
            false
        }
        Err(error) => {
            tracing::error!(error = %error, "connector media state write failed");
            false
        }
    }
}

/// Whether the armed crash point is this one. A test seam; production never arms one.
fn crash_now(runtime: &VaultRuntime, point: CrashPoint) -> bool {
    runtime.take_crash_point(point)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_publish_code_maps_to_exactly_its_state() {
        for (code, publish, state) in [
            ("available", Publish::Available, None),
            (
                "failed",
                Publish::Terminal(Terminal::Failed),
                Some(NetworkAttachmentState::Failed),
            ),
            (
                "quota_full",
                Publish::Terminal(Terminal::QuotaFull),
                Some(NetworkAttachmentState::QuotaFull),
            ),
        ] {
            assert_eq!(Publish::from_code(code), Some(publish));
            assert_eq!(publish.code(), code);
            if let (Publish::Terminal(terminal), Some(state)) = (publish, state) {
                assert_eq!(terminal.state(), state);
            }
        }
        assert_eq!(Publish::from_code("quota-full"), None);
        assert_eq!(Publish::from_code("available_later"), None);
    }
}
