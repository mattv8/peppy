//! Ciphertext attachments, public image copies, quota admission and the
//! durable object-deletion queue. The worker removes every stored version of
//! each unreferenced object key.
//!
//! Object-key safety rules:
//! - Every upload attempt writes a fresh key. A late or failed attempt can only
//!   ever delete its own key, never one referenced by a finalized attachment.
//! - A key that may become garbage is recorded in `storage_deletions` before or
//!   in the same transaction that makes it unreferenced. Upload/public-copy
//!   attempts are recorded as future-dated intents before their PUT and are
//!   claimed when they become referenced.
//! - The worker re-checks references before deleting and retries failures with
//!   backoff; nothing depends on a single inline delete.

use std::{
    fs::File,
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant},
};

use axum::{
    Json,
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::StreamExt;
use peppy_hosted_api::attachments::{
    AttachmentRetentionClass, AttachmentStorageStatusResponse, AttachmentUseKind,
    AttachmentUseResponse, AttachmentUseState, RegisterAttachmentUseRequest,
    ReleaseAttachmentUseRequest, ReserveAttachmentRequest, ReservedAttachmentResponse,
    RetentionCapabilityRequest, error_codes,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Row, Transaction};
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

use super::sync::parse_cursor;
use super::{
    AccessPrincipal, ApiError, ApiResult, ApiState, DeviceAttachmentRetentionError, Operation,
    Principal, attachment_quota, auth_with_mode, authorize, authorize_resolved,
    database_error_kind, database_unavailable, insert_error, revalidate_principal,
    withdraw_legacy_retention_mutation,
};
use crate::attachment_retention::retention_storage_status_on_connection;
use crate::scope;
use crate::storage::{ObjectRange, Storage, StorageError};

const MAX_ATTACHMENT_BYTES: i64 = 64 * 1024 * 1024;
const MAX_PUBLIC_COPY_BYTES: i64 = 10 * 1024 * 1024;
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(300);
const PURGE_TIMEOUT: Duration = Duration::from_secs(30);
/// Grace before an unclaimed attempt intent becomes deletable. It exceeds the
/// body deadline plus the storage PUT deadline, so a live attempt is never reaped.
const ATTEMPT_INTENT_GRACE_SECONDS: i64 = 30 * 60;
/// Maximum deletion retry backoff.
const MAX_DELETE_BACKOFF_SECONDS: i64 = 3_600;
const RESERVATION_TTL_SECONDS: u16 = 3_600;
/// Maximum number of attachment references per registration request.
const MAX_REFERENCES_PER_REQUEST: usize = 128;

fn device_retention_error(error: DeviceAttachmentRetentionError, route: &'static str) -> ApiError {
    match error {
        DeviceAttachmentRetentionError::Unsupported => {
            ApiError(StatusCode::NOT_IMPLEMENTED, error_codes::UNSUPPORTED)
        }
        DeviceAttachmentRetentionError::Forbidden => {
            ApiError(StatusCode::FORBIDDEN, error_codes::FORBIDDEN)
        }
        DeviceAttachmentRetentionError::Unavailable => {
            tracing::warn!(
                route,
                error_class = "device_retention_callback_unavailable",
                "device attachment retention callback failed"
            );
            ApiError(StatusCode::SERVICE_UNAVAILABLE, error_codes::UNAVAILABLE)
        }
    }
}

pub(super) async fn device_attachment_storage_status(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> ApiResult<Json<AttachmentStorageStatusResponse>> {
    let principal = auth_with_mode(&state, &headers).await?;
    authorize(&state, &principal, Operation::Read).await?;
    state
        .policy
        .device_attachment_storage_status(AccessPrincipal {
            vault_id: principal.vault,
            device_id: principal.device,
            role: principal.role,
        })
        .await
        .map(Json)
        .map_err(|error| {
            device_retention_error(
                error,
                peppy_hosted_api::attachments::routes::DEVICE_ATTACHMENT_STORAGE_STATUS,
            )
        })
}

async fn validate_private_spool(path: PathBuf) -> ApiResult<()> {
    let validation = tokio::task::spawn_blocking(move || {
        let input = File::open(path)?;
        peppy_crypto::validate_stream_framing(input)
    })
    .await
    .map_err(|error| {
        tracing::error!(%error, "private spool framing task failed");
        ApiError(StatusCode::SERVICE_UNAVAILABLE, "upload_spool_unavailable")
    })?;

    match validation {
        Ok(()) => Ok(()),
        Err(peppy_crypto::CryptoError::InvalidStream) => Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "ciphertext_format_invalid",
        )),
        Err(error) => {
            tracing::error!(?error, "private spool framing failed");
            Err(ApiError(
                StatusCode::SERVICE_UNAVAILABLE,
                "upload_spool_unavailable",
            ))
        }
    }
}

fn sha256_hex(value: &str) -> Option<Vec<u8>> {
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    hex::decode(value).ok()
}

fn storage(state: &ApiState) -> ApiResult<&Storage> {
    state.storage.as_ref().ok_or(ApiError(
        StatusCode::SERVICE_UNAVAILABLE,
        "storage_unavailable",
    ))
}

/// Maps a storage failure: a missing object is a durable typed condition,
/// everything else is transient.
fn storage_failure(error: StorageError, missing: ApiError, operation: &'static str) -> ApiError {
    match error {
        StorageError::NotFound => missing,
        other => {
            tracing::warn!(operation, error_kind = %other, "storage operation failed");
            ApiError(StatusCode::SERVICE_UNAVAILABLE, "storage_unavailable")
        }
    }
}

fn upload_slot(state: &ApiState) -> ApiResult<tokio::sync::OwnedSemaphorePermit> {
    state
        .upload_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS, "too_many_uploads"))
}

/// Creates and verifies a private process-scoped spool directory once.
fn spool_dir() -> std::io::Result<PathBuf> {
    static DIRECTORY: Mutex<Option<PathBuf>> = Mutex::new(None);
    let mut directory = DIRECTORY.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(path) = directory.as_ref() {
        return Ok(path.clone());
    }

    // UUID v4 has fixed version and variant bits; take only its random bytes.
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    let mut random = [0_u8; 16];
    random[..6].copy_from_slice(&first.as_bytes()[..6]);
    random[6..13].copy_from_slice(&first.as_bytes()[9..]);
    random[13..].copy_from_slice(&second.as_bytes()[..3]);
    let path = std::env::temp_dir().join(format!(
        "peppy-spool-{}-{}",
        std::process::id(),
        hex::encode(random)
    ));
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&path)?;
    let metadata = std::fs::symlink_metadata(&path)?;
    if !metadata.file_type().is_dir() || metadata.file_type().is_symlink() {
        return Err(std::io::Error::other("invalid spool directory"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        unsafe extern "C" {
            fn geteuid() -> u32;
        }
        // SAFETY: geteuid has no arguments and no preconditions.
        if metadata.uid() != unsafe { geteuid() } || metadata.mode() & 0o7777 != 0o700 {
            return Err(std::io::Error::other("unsafe spool directory permissions"));
        }
    }
    *directory = Some(path.clone());
    Ok(path)
}

/// A request-body spool file removed on drop, including when the request
/// future is cancelled or any error path returns early.
struct Spool {
    path: PathBuf,
    file: Option<tokio::fs::File>,
}

impl Spool {
    async fn create() -> ApiResult<Self> {
        let unavailable = || ApiError(StatusCode::SERVICE_UNAVAILABLE, "upload_spool_unavailable");
        let directory = spool_dir().map_err(|_| unavailable())?;
        let path = directory.join(Uuid::new_v4().to_string());
        let mut options = tokio::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let file = options.open(&path).await.map_err(|_| unavailable())?;
        Ok(Self {
            path,
            file: Some(file),
        })
    }

    /// Streams `body` into the spool, enforcing `limit` and the upload deadline.
    /// Returns the byte count, SHA-256 and the first `sniff` bytes written.
    async fn fill(
        &mut self,
        body: Body,
        limit: i64,
        too_large: &'static str,
        sniff: usize,
    ) -> ApiResult<(i64, Vec<u8>, Vec<u8>)> {
        let unavailable = || ApiError(StatusCode::SERVICE_UNAVAILABLE, "upload_spool_unavailable");
        let file = self.file.as_mut().ok_or_else(unavailable)?;
        let mut digest = Sha256::new();
        let mut received = 0_i64;
        let mut prefix = Vec::with_capacity(sniff);
        let mut stream = body.into_data_stream();
        let deadline = tokio::time::Instant::now() + UPLOAD_TIMEOUT;
        while let Some(chunk) = tokio::time::timeout_at(deadline, stream.next())
            .await
            .map_err(|_| ApiError(StatusCode::REQUEST_TIMEOUT, "upload_timeout"))?
        {
            let chunk =
                chunk.map_err(|_| ApiError(StatusCode::BAD_REQUEST, "invalid_upload_body"))?;
            received = received
                .checked_add(chunk.len() as i64)
                .filter(|total| *total <= limit)
                .ok_or(ApiError(StatusCode::PAYLOAD_TOO_LARGE, too_large))?;
            if prefix.len() < sniff {
                let take = chunk.len().min(sniff - prefix.len());
                prefix.extend_from_slice(&chunk[..take]);
            }
            digest.update(&chunk);
            file.write_all(&chunk).await.map_err(|_| unavailable())?;
        }
        file.flush().await.map_err(|_| unavailable())?;
        // Close the handle before the storage adapter reopens the path.
        self.file = None;
        Ok((received, digest.finalize().to_vec(), prefix))
    }
}

impl Drop for Spool {
    fn drop(&mut self) {
        self.file = None;
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Bytes counted against the vault quota: finalized attachments, live
/// reservations and every public copy whose object is not yet purged.
async fn quota_used(tx: &mut Transaction<'_, Postgres>, vault: Uuid) -> ApiResult<i64> {
    sqlx::query_scalar("SELECT (COALESCE((SELECT SUM(ciphertext_bytes) FROM attachments WHERE vault_id=$1),0) + COALESCE((SELECT SUM(ciphertext_bytes) FROM attachment_removals WHERE vault_id=$1 AND purged_at IS NULL),0) + COALESCE((SELECT SUM(declared_bytes) FROM upload_reservations WHERE vault_id=$1 AND finalized_at IS NULL AND deleting_at IS NULL AND expires_at > now()),0) + COALESCE((SELECT SUM(byte_count) FROM public_attachment_copies WHERE vault_id=$1 AND purged_at IS NULL),0))::bigint")
        .bind(vault)
        .fetch_one(&mut **tx)
        .await
        .map_err(|error| database_unavailable(&error, "attachment_quota_sum"))
}

#[derive(Serialize)]
pub(super) struct AttachmentUsage {
    used_bytes: i64,
    limit_bytes: i64,
}

/// Returns quota consumption without taking the upload-admission lock. `used`
/// includes finalized private attachments, live reservations and unpurged public
/// derivatives, matching admission accounting.
pub(super) async fn attachment_usage(
    State(s): State<ApiState>,
    h: HeaderMap,
) -> ApiResult<Json<AttachmentUsage>> {
    let principal = auth_with_mode(&s, &h).await?;
    authorize(&s, &principal, Operation::Read).await?;
    let limit_bytes = attachment_quota(&s, &principal)
        .await
        .unwrap_or(s.vault_attachment_quota_bytes);
    let mut tx = scope::begin(&s.db, principal.vault)
        .await
        .map_err(|error| database_unavailable(&error, "attachment_usage_begin"))?;
    let used_bytes = quota_used(&mut tx, principal.vault).await?;
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "attachment_usage_commit"))?;
    Ok(Json(AttachmentUsage {
        used_bytes,
        limit_bytes,
    }))
}

async fn lock_vault(tx: &mut Transaction<'_, Postgres>, vault: Uuid) -> ApiResult<()> {
    sqlx::query("SELECT vault_id FROM vaults WHERE vault_id=$1 FOR UPDATE")
        .bind(vault)
        .fetch_one(&mut **tx)
        .await
        .map(|_| ())
        .map_err(|error| database_unavailable(&error, "attachment_quota_lock"))
}

/// Records `key` as an unclaimed attempt that becomes deletable after the grace.
async fn record_intent(db: &PgPool, key: &str, vault: Uuid, reason: &str) -> ApiResult<()> {
    let mut tx = scope::begin(db, vault)
        .await
        .map_err(|error| database_unavailable(&error, "storage_intent_begin"))?;
    sqlx::query("INSERT INTO storage_deletions(object_key,vault_id,reason,not_before) VALUES($1,$2,$3,now() + ($4::bigint * interval '1 second'))")
        .bind(key)
        .bind(vault)
        .bind(reason)
        .bind(ATTEMPT_INTENT_GRACE_SECONDS)
        .execute(&mut *tx)
        .await
        .map(|_| ())
        .map_err(|error| database_unavailable(&error, "storage_intent_insert"))?;
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "storage_intent_commit"))
}

const QUEUE_NOW: &str = "INSERT INTO storage_deletions(object_key,vault_id,reason) VALUES($1,$2,$3) ON CONFLICT (object_key) DO UPDATE SET not_before=now()";

/// Makes `key` deletable now. Used for the attempt's own unreferenced key when
/// it cannot be attached; logs rather than failing the already-failed request.
async fn queue_now(db: &PgPool, key: &str, vault: Uuid, reason: &str) {
    let result = async {
        let mut tx = scope::begin(db, vault).await?;
        sqlx::query(QUEUE_NOW)
            .bind(key)
            .bind(vault)
            .bind(reason)
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    }
    .await;
    if let Err(error) = result {
        tracing::warn!(error_kind = %error, "storage deletion enqueue failed; intent grace still applies");
    }
}

/// Claims an attempt intent inside `tx`. Fails if the worker already reaped it.
async fn claim_intent(tx: &mut Transaction<'_, Postgres>, key: &str) -> ApiResult<bool> {
    sqlx::query_scalar::<_, i32>("DELETE FROM storage_deletions WHERE object_key=$1 RETURNING 1")
        .bind(key)
        .fetch_optional(&mut **tx)
        .await
        .map(|row| row.is_some())
        .map_err(|error| database_unavailable(&error, "storage_intent_claim"))
}

fn retention_class_name(class: AttachmentRetentionClass) -> &'static str {
    match class {
        AttachmentRetentionClass::Protected => "protected",
        AttachmentRetentionClass::MessageMedia => "message_media",
    }
}

async fn removal_error(
    tx: &mut Transaction<'_, Postgres>,
    vault_id: Uuid,
    attachment_id: Uuid,
) -> ApiResult<()> {
    let removed = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM attachment_removals WHERE vault_id=$1 AND attachment_id=$2)",
    )
    .bind(vault_id)
    .bind(attachment_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(|error| database_unavailable(&error, "attachment_removal_lookup"))?;
    if removed {
        return Err(ApiError(
            StatusCode::GONE,
            "attachment_removed_by_storage_policy",
        ));
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct RetentionVictims {
    count: usize,
    bytes: i64,
}

/// Tombstones just enough safe oldest message-media objects to satisfy an
/// admission. The caller holds the vault row lock and has already established
/// that hosted policy permits cleanup. This function performs no storage I/O.
async fn mark_retention_victims(
    tx: &mut Transaction<'_, Postgres>,
    vault_id: Uuid,
    required_bytes: i64,
    policy_version: Option<&str>,
) -> ApiResult<Option<RetentionVictims>> {
    let candidates = sqlx::query(
        "WITH ranked AS (SELECT a.attachment_id,row_number() OVER (ORDER BY a.finalized_at,a.attachment_id) AS position,sum(a.ciphertext_bytes) OVER (ORDER BY a.finalized_at,a.attachment_id) AS running_bytes FROM attachments a WHERE a.vault_id=$1 AND a.retention_class='message_media' AND EXISTS (SELECT 1 FROM attachment_retention_uses h WHERE h.vault_id=a.vault_id AND h.attachment_id=a.attachment_id AND h.kind='message_history') AND NOT EXISTS (SELECT 1 FROM attachment_retention_uses u WHERE u.vault_id=a.vault_id AND u.attachment_id=a.attachment_id AND u.kind <> 'message_history' AND u.released_at IS NULL) AND NOT EXISTS (SELECT 1 FROM draft_attachment_holds h WHERE h.vault_id=a.vault_id AND h.attachment_id=a.attachment_id AND h.expires_at>now())), cutoff AS (SELECT min(position) AS position FROM ranked WHERE running_bytes >= $2), chosen AS (SELECT r.attachment_id FROM ranked r CROSS JOIN cutoff c WHERE r.position <= c.position) SELECT a.attachment_id,a.object_key,a.ciphertext_bytes FROM attachments a JOIN chosen USING(attachment_id) WHERE a.vault_id=$1 ORDER BY a.finalized_at,a.attachment_id FOR UPDATE OF a",
    )
    .bind(vault_id)
    .bind(required_bytes)
    .fetch_all(&mut **tx)
    .await
    .map_err(|error| database_unavailable(&error, "retention_candidate_select"))?;
    if candidates.is_empty() {
        return Ok(None);
    }
    let mut bytes = 0_i64;
    for candidate in &candidates {
        bytes = bytes
            .checked_add(candidate.get::<i64, _>("ciphertext_bytes"))
            .ok_or(ApiError(
                StatusCode::PAYLOAD_TOO_LARGE,
                "vault_quota_exceeded",
            ))?;
    }
    let ids: Vec<Uuid> = candidates
        .iter()
        .map(|row| row.get("attachment_id"))
        .collect();
    sqlx::query("INSERT INTO attachment_removals(vault_id,attachment_id,object_key,ciphertext_bytes,policy_version) SELECT vault_id,attachment_id,object_key,ciphertext_bytes,$3 FROM attachments WHERE vault_id=$1 AND attachment_id=ANY($2)")
        .bind(vault_id).bind(&ids).bind(policy_version)
        .execute(&mut **tx).await
        .map_err(|error| insert_error(error, "retention_tombstone_insert"))?;
    sqlx::query("DELETE FROM attachments WHERE vault_id=$1 AND attachment_id=ANY($2)")
        .bind(vault_id)
        .bind(&ids)
        .execute(&mut **tx)
        .await
        .map_err(|error| database_unavailable(&error, "retention_attachment_remove"))?;
    sqlx::query("INSERT INTO storage_deletions(object_key,vault_id,reason) SELECT object_key,vault_id,'retention_cleanup' FROM attachment_removals WHERE vault_id=$1 AND attachment_id=ANY($2) ON CONFLICT (object_key) DO UPDATE SET not_before=now()")
        .bind(vault_id).bind(&ids)
        .execute(&mut **tx).await
        .map_err(|error| database_unavailable(&error, "retention_enqueue"))?;
    Ok(Some(RetentionVictims {
        count: candidates.len(),
        bytes,
    }))
}

pub(super) async fn reserve_attachment(
    State(s): State<ApiState>,
    h: HeaderMap,
    Json(request): Json<ReserveAttachmentRequest>,
) -> ApiResult<Json<ReservedAttachmentResponse>> {
    let principal = auth_with_mode(&s, &h).await?;
    authorize(&s, &principal, Operation::Upload).await?;
    storage(&s)?;
    request
        .validate()
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "invalid_attachment_reservation"))?;
    let hash = sha256_hex(&request.declared_ciphertext_sha256).ok_or(ApiError(
        StatusCode::BAD_REQUEST,
        "invalid_ciphertext_sha256",
    ))?;
    if !(1..=MAX_ATTACHMENT_BYTES).contains(&request.declared_ciphertext_bytes) {
        return Err(ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            "attachment_too_large",
        ));
    }
    // Resolve legacy quota overrides before checking out the transaction
    // connection. The new callback receives this already-resolved fallback.
    let legacy_resolved_limit = attachment_quota(&s, &principal)
        .await
        .unwrap_or(s.vault_attachment_quota_bytes);
    // Cheap DB-only fencing so this vault's expired reservations stop counting
    // immediately; object deletion is left to the retrying worker.
    retire_expired_reservations_for_vault(&s.db, principal.vault, 64)
        .await
        .map_err(|error| database_unavailable(&error, "attachment_reservation_retire"))?;
    let attachment_id = request.attachment_id.unwrap_or_else(Uuid::new_v4);
    // Placeholder key: never written. Each upload attempt gets its own key.
    let key = format!("private/{}/{}", principal.vault, Uuid::new_v4());
    let mut tx = scope::begin(&s.db, principal.vault)
        .await
        .map_err(|error| database_unavailable(&error, "attachment_reserve_begin"))?;
    // Hosted policy uses this same transaction connection for account/binding
    // locks; only after it returns may this server lock the vault.
    let policy = s
        .policy
        .attachment_storage_policy_in_transaction(
            AccessPrincipal {
                vault_id: principal.vault,
                device_id: principal.device,
                role: principal.role.clone(),
            },
            legacy_resolved_limit,
            &mut tx,
        )
        .await
        .map_err(|error| database_unavailable(&error, "attachment_storage_policy"))?;
    if !policy.allow_upload || policy.limit_bytes <= 0 {
        return Err(ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            "vault_quota_exceeded",
        ));
    }
    if request.declared_ciphertext_bytes > policy.limit_bytes {
        return Err(ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            "vault_quota_exceeded",
        ));
    }
    // Serializing on the vault row makes aggregate quota admission race-free.
    lock_vault(&mut tx, principal.vault).await?;
    revalidate_principal(&mut tx, &principal).await?;
    withdraw_legacy_retention_mutation(&mut tx, &h, principal.vault, principal.device).await?;
    if let Some(draft_id) = request.draft_id {
        let terminal: Option<String> = sqlx::query_scalar(
            "SELECT reason FROM draft_terminals WHERE vault_id=$1 AND draft_id=$2",
        )
        .bind(principal.vault)
        .bind(draft_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| database_unavailable(&error, "attachment_reserve_draft_terminal"))?;
        if let Some(reason) = terminal {
            return Err(ApiError(
                StatusCode::GONE,
                match reason.as_str() {
                    "sent" => "draft_sent",
                    "discarded" => "draft_discarded",
                    _ => "draft_expired",
                },
            ));
        }
    }
    removal_error(&mut tx, principal.vault, attachment_id).await?;
    if let Some(existing) = sqlx::query("SELECT device_id,declared_bytes,declared_sha256,retention_class,expires_at > now() AS live,deleting_at IS NULL AS available FROM upload_reservations WHERE vault_id=$1 AND attachment_id=$2")
        .bind(principal.vault).bind(attachment_id).fetch_optional(&mut *tx).await.map_err(|error| database_unavailable(&error, "attachment_reserve_duplicate"))? {
        let same = existing.get::<Uuid, _>("device_id") == principal.device
            && existing.get::<i64, _>("declared_bytes") == request.declared_ciphertext_bytes
            && existing.get::<Vec<u8>, _>("declared_sha256") == hash
            && existing.get::<String, _>("retention_class")
                == retention_class_name(request.retention_class)
            && existing.get::<bool, _>("live") && existing.get::<bool, _>("available");
        tx.commit().await.map_err(|error| database_unavailable(&error, "attachment_reserve_commit"))?;
        if same { return Ok(Json(ReservedAttachmentResponse { attachment_id, expires_in_seconds: RESERVATION_TTL_SECONDS, retention_class: request.retention_class })); }
        return Err(ApiError(StatusCode::CONFLICT, "attachment_reservation_conflict"));
    }
    let used = quota_used(&mut tx, principal.vault).await?;
    let total = used
        .checked_add(request.declared_ciphertext_bytes)
        .ok_or(ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            "vault_quota_exceeded",
        ))?;
    if total > policy.limit_bytes {
        if !policy.cleanup_authorized {
            return Err(ApiError(
                StatusCode::PAYLOAD_TOO_LARGE,
                "vault_quota_exceeded",
            ));
        }
        let facts = retention_storage_status_on_connection(&mut tx, principal.vault)
            .await
            .map_err(|error| database_unavailable(&error, "retention_storage_status"))?;
        // Unpurged serving objects are still charged. Waiting for their queue
        // completion avoids selecting further victims against phantom space.
        if facts.cleanup_pending {
            return Err(ApiError(StatusCode::CONFLICT, "storage_cleanup_pending"));
        }
        if !facts.all_devices_ready {
            return Err(ApiError(
                StatusCode::PAYLOAD_TOO_LARGE,
                "vault_quota_exceeded",
            ));
        }
        let deficit = total - policy.limit_bytes;
        let Some(victims) = mark_retention_victims(
            &mut tx,
            principal.vault,
            deficit,
            policy.policy_version.as_deref(),
        )
        .await?
        else {
            return Err(ApiError(
                StatusCode::PAYLOAD_TOO_LARGE,
                "vault_quota_exceeded",
            ));
        };
        // Victims remain quota debt until physical deletion. Commit the
        // tombstones and queue before asking the caller to retry.
        tx.commit()
            .await
            .map_err(|error| database_unavailable(&error, "retention_cleanup_commit"))?;
        tracing::info!(vault_id=%principal.vault, victim_count=victims.count, victim_bytes=victims.bytes, policy_version=policy.policy_version.as_deref().unwrap_or("unknown"), cause="quota_admission", "attachment retention cleanup queued");
        return Err(ApiError(StatusCode::CONFLICT, "storage_cleanup_pending"));
    }
    sqlx::query("INSERT INTO upload_reservations(vault_id,attachment_id,device_id,object_key,declared_bytes,declared_sha256,reference_tracked,retention_class,draft_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
        .bind(principal.vault).bind(attachment_id).bind(principal.device).bind(key).bind(request.declared_ciphertext_bytes).bind(hash).bind(request.reference_tracking).bind(retention_class_name(request.retention_class)).bind(request.draft_id)
        .execute(&mut *tx).await.map_err(|error| insert_error(error, "attachment_reserve"))?;
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "attachment_reserve_commit"))?;
    Ok(Json(ReservedAttachmentResponse {
        attachment_id,
        expires_in_seconds: RESERVATION_TTL_SECONDS,
        retention_class: request.retention_class,
    }))
}

const OPEN_RESERVATION: &str = "vault_id=$1 AND attachment_id=$2 AND device_id=$3 AND finalized_at IS NULL AND deleting_at IS NULL AND expires_at > now()";

pub(super) async fn upload_attachment(
    State(s): State<ApiState>,
    h: HeaderMap,
    Path(attachment_id): Path<Uuid>,
    body: Body,
) -> ApiResult<StatusCode> {
    let principal = auth_with_mode(&s, &h).await?;
    authorize(&s, &principal, Operation::Upload).await?;
    let store = storage(&s)?;
    let _slot = upload_slot(&s)?;
    let mut tx = scope::begin(&s.db, principal.vault)
        .await
        .map_err(|error| database_unavailable(&error, "attachment_upload_lookup_begin"))?;
    removal_error(&mut tx, principal.vault, attachment_id).await?;
    let row = sqlx::query(&format!(
        "SELECT declared_bytes,declared_sha256 FROM upload_reservations WHERE {OPEN_RESERVATION}"
    ))
    .bind(principal.vault)
    .bind(attachment_id)
    .bind(principal.device)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|error| database_unavailable(&error, "attachment_upload_lookup"))?
    .ok_or(ApiError(
        StatusCode::NOT_FOUND,
        "upload_reservation_not_found",
    ))?;
    let declared: i64 = row.get("declared_bytes");
    let expected: Vec<u8> = row.get("declared_sha256");
    drop(tx);
    let mut spool = Spool::create().await?;
    let (received, actual, _) = spool
        .fill(
            body,
            declared.min(MAX_ATTACHMENT_BYTES),
            "attachment_too_large",
            0,
        )
        .await?;
    if received != declared || actual != expected {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "ciphertext_mismatch",
        ));
    }
    validate_private_spool(spool.path.clone()).await?;
    // A fresh key per attempt: a slower duplicate PUT can never overwrite or
    // delete the object another attempt attached or finalized.
    let key = format!("private/{}/{}", principal.vault, Uuid::new_v4());
    record_intent(&s.db, &key, principal.vault, "upload_attempt").await?;
    if let Err(error) = store
        .put_file(&key, spool.path.clone(), received as u64)
        .await
    {
        queue_now(&s.db, &key, principal.vault, "upload_attempt").await;
        return Err(storage_failure(
            error,
            ApiError(StatusCode::SERVICE_UNAVAILABLE, "storage_unavailable"),
            "attachment_upload_put",
        ));
    }
    drop(spool);
    match attach_upload(
        &s.db,
        &principal,
        attachment_id,
        &h,
        &key,
        received,
        &actual,
    )
    .await
    {
        Ok(()) => Ok(StatusCode::NO_CONTENT),
        Err(error) => {
            queue_now(&s.db, &key, principal.vault, "upload_attempt").await;
            Err(error)
        }
    }
}

/// Makes `key` the reservation's object if the reservation is still open and
/// the attempt intent is still unclaimed. The previously attached attempt (if
/// any) is queued for deletion in the same transaction.
async fn attach_upload(
    db: &PgPool,
    principal: &Principal,
    attachment_id: Uuid,
    headers: &HeaderMap,
    key: &str,
    bytes: i64,
    sha256: &[u8],
) -> ApiResult<()> {
    let (vault, device) = (principal.vault, principal.device);
    let mut tx = scope::begin(db, vault)
        .await
        .map_err(|error| database_unavailable(&error, "attachment_upload_begin"))?;
    lock_vault(&mut tx, vault).await?;
    revalidate_principal(&mut tx, principal).await?;
    withdraw_legacy_retention_mutation(&mut tx, headers, vault, device).await?;
    removal_error(&mut tx, vault, attachment_id).await?;
    let previous = sqlx::query(&format!("SELECT object_key,declared_bytes,declared_sha256,uploaded_at IS NOT NULL AS uploaded FROM upload_reservations WHERE {OPEN_RESERVATION} FOR UPDATE"))
        .bind(vault)
        .bind(attachment_id)
        .bind(device)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| database_unavailable(&error, "attachment_upload_lock"))?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "upload_reservation_not_found"))?;
    if !upload_matches_reservation(
        bytes,
        sha256,
        previous.get("declared_bytes"),
        &previous.get::<Vec<u8>, _>("declared_sha256"),
    ) {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "ciphertext_mismatch",
        ));
    }
    if !claim_intent(&mut tx, key).await? {
        return Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "storage_unavailable",
        ));
    }
    if previous.get::<bool, _>("uploaded") {
        sqlx::query(QUEUE_NOW)
            .bind(previous.get::<String, _>("object_key"))
            .bind(vault)
            .bind("superseded_upload")
            .execute(&mut *tx)
            .await
            .map_err(|error| database_unavailable(&error, "attachment_upload_supersede"))?;
    }
    sqlx::query("UPDATE upload_reservations SET object_key=$4,uploaded_bytes=$5,uploaded_sha256=$6,uploaded_at=now() WHERE vault_id=$1 AND attachment_id=$2 AND device_id=$3")
        .bind(vault)
        .bind(attachment_id)
        .bind(device)
        .bind(key)
        .bind(bytes)
        .bind(sha256)
        .execute(&mut *tx)
        .await
        .map_err(|error| database_unavailable(&error, "attachment_upload_mark"))?;
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "attachment_upload_commit"))
}

fn upload_matches_reservation(
    bytes: i64,
    sha256: &[u8],
    declared_bytes: i64,
    declared_sha256: &[u8],
) -> bool {
    bytes == declared_bytes && sha256 == declared_sha256
}

#[cfg(test)]
mod reservation_match_tests {
    use super::upload_matches_reservation;

    #[test]
    fn stale_upload_must_match_both_locked_reservation_fields() {
        assert!(upload_matches_reservation(3, &[1, 2], 3, &[1, 2]));
        assert!(!upload_matches_reservation(3, &[1, 2], 3, &[2, 1]));
        assert!(!upload_matches_reservation(3, &[1, 2], 4, &[1, 2]));
    }
}

pub(super) async fn finalize_attachment(
    State(s): State<ApiState>,
    h: HeaderMap,
    Path(attachment_id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    let principal = auth_with_mode(&s, &h).await?;
    authorize(&s, &principal, Operation::Upload).await?;
    let store = storage(&s)?;
    let _slot = upload_slot(&s)?;
    let unavailable = ApiError(StatusCode::CONFLICT, "attachment_unavailable");
    // A concurrent re-upload can replace the object between the unlocked HEAD
    // and the locked commit; re-verify the new object a bounded number of times.
    for _ in 0..3 {
        let mut lookup_tx = scope::begin(&s.db, principal.vault)
            .await
            .map_err(|error| database_unavailable(&error, "attachment_finalize_lookup_begin"))?;
        lock_vault(&mut lookup_tx, principal.vault).await?;
        revalidate_principal(&mut lookup_tx, &principal).await?;
        withdraw_legacy_retention_mutation(&mut lookup_tx, &h, principal.vault, principal.device)
            .await?;
        removal_error(&mut lookup_tx, principal.vault, attachment_id).await?;
        let row = sqlx::query("SELECT object_key,declared_bytes,finalized_at IS NOT NULL AS finalized,uploaded_at IS NOT NULL AS uploaded FROM upload_reservations WHERE vault_id=$1 AND attachment_id=$2 AND device_id=$3 AND deleting_at IS NULL AND (finalized_at IS NOT NULL OR expires_at > now())")
            .bind(principal.vault).bind(attachment_id).bind(principal.device)
            .fetch_optional(&mut *lookup_tx).await
            .map_err(|error| database_unavailable(&error, "attachment_finalize_lookup"))?
            .ok_or(ApiError(StatusCode::NOT_FOUND, "upload_reservation_not_found"))?;
        if row.get::<bool, _>("finalized") {
            lookup_tx.commit().await.map_err(|error| {
                database_unavailable(&error, "attachment_finalize_lookup_commit")
            })?;
            return Ok(Json(
                json!({"attachment_id":attachment_id,"duplicate":true}),
            ));
        }
        if !row.get::<bool, _>("uploaded") {
            return Err(unavailable);
        }
        let key: String = row.get("object_key");
        let bytes: i64 = row.get("declared_bytes");
        lookup_tx
            .commit()
            .await
            .map_err(|error| database_unavailable(&error, "attachment_finalize_lookup_commit"))?;
        // Bounded storage HEAD with no database lock held.
        let stored = store.head_bytes(&key).await.map_err(|error| {
            storage_failure(
                error,
                ApiError(StatusCode::CONFLICT, "attachment_unavailable"),
                "attachment_finalize_head",
            )
        })?;
        if stored != bytes {
            return Err(unavailable);
        }
        let mut tx = scope::begin(&s.db, principal.vault)
            .await
            .map_err(|error| database_unavailable(&error, "attachment_finalize_begin"))?;
        lock_vault(&mut tx, principal.vault).await?;
        revalidate_principal(&mut tx, &principal).await?;
        withdraw_legacy_retention_mutation(&mut tx, &h, principal.vault, principal.device).await?;
        let active = sqlx::query_scalar::<_, i32>(
            "SELECT 1 FROM devices WHERE vault_id=$1 AND device_id=$2 AND revoked_at IS NULL FOR UPDATE",
        )
        .bind(principal.vault)
        .bind(principal.device)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| database_unavailable(&error, "attachment_finalize_recheck_device"))?;
        if active.is_none() {
            return Err(ApiError(StatusCode::CONFLICT, "device_revoked"));
        }
        removal_error(&mut tx, principal.vault, attachment_id).await?;
        let locked = sqlx::query("SELECT object_key,declared_sha256,retention_class,draft_id,finalized_at IS NOT NULL AS finalized FROM upload_reservations WHERE vault_id=$1 AND attachment_id=$2 AND device_id=$3 AND deleting_at IS NULL AND (finalized_at IS NOT NULL OR expires_at > now()) FOR UPDATE")
            .bind(principal.vault).bind(attachment_id).bind(principal.device)
            .fetch_optional(&mut *tx).await
            .map_err(|error| database_unavailable(&error, "attachment_finalize_lock"))?
            .ok_or(ApiError(StatusCode::NOT_FOUND, "upload_reservation_not_found"))?;
        if locked.get::<bool, _>("finalized") {
            return Ok(Json(
                json!({"attachment_id":attachment_id,"duplicate":true}),
            ));
        }
        if locked.get::<String, _>("object_key") != key {
            continue;
        }
        let draft_id: Option<Uuid> = locked.get("draft_id");
        if let Some(draft_id) = draft_id {
            let terminal: Option<String> = sqlx::query_scalar(
                "SELECT reason FROM draft_terminals WHERE vault_id=$1 AND draft_id=$2 FOR UPDATE",
            )
            .bind(principal.vault)
            .bind(draft_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|error| database_unavailable(&error, "attachment_finalize_draft_terminal"))?;
            if let Some(reason) = terminal {
                sqlx::query(
                    "DELETE FROM upload_reservations WHERE vault_id=$1 AND attachment_id=$2",
                )
                .bind(principal.vault)
                .bind(attachment_id)
                .execute(&mut *tx)
                .await
                .map_err(|error| {
                    database_unavailable(&error, "attachment_finalize_expire_reservation")
                })?;
                sqlx::query(QUEUE_NOW)
                    .bind(&key)
                    .bind(principal.vault)
                    .bind("draft_expired")
                    .execute(&mut *tx)
                    .await
                    .map_err(|error| {
                        database_unavailable(&error, "attachment_finalize_expire_enqueue")
                    })?;
                // Commit the queued deletion before reporting the terminal draft; an
                // early return would roll it back and orphan the uploaded object.
                tx.commit().await.map_err(|error| {
                    database_unavailable(&error, "attachment_finalize_expire_commit")
                })?;
                return Err(ApiError(
                    StatusCode::GONE,
                    match reason.as_str() {
                        "sent" => "draft_sent",
                        "discarded" => "draft_discarded",
                        _ => "draft_expired",
                    },
                ));
            }
        }
        sqlx::query("INSERT INTO attachments(vault_id,attachment_id,object_key,ciphertext_bytes,ciphertext_sha256,created_by_device_id,retention_class,draft_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
            .bind(principal.vault).bind(attachment_id).bind(&key).bind(bytes)
            .bind(locked.get::<Vec<u8>, _>("declared_sha256")).bind(principal.device).bind(locked.get::<String, _>("retention_class")).bind(draft_id)
            .execute(&mut *tx).await
            .map_err(|error| insert_error(error, "attachment_finalize_insert"))?;
        sqlx::query("UPDATE upload_reservations SET finalized_at=now() WHERE vault_id=$1 AND attachment_id=$2")
            .bind(principal.vault).bind(attachment_id)
            .execute(&mut *tx).await
            .map_err(|error| database_unavailable(&error, "attachment_finalize_mark"))?;
        if let Some(draft_id) = draft_id {
            sqlx::query("INSERT INTO draft_attachment_holds(vault_id,draft_id,attachment_id,kind,expires_at) VALUES($1,$2,$3,'staging',now()+interval '30 days') ON CONFLICT(vault_id,draft_id,attachment_id,kind) DO UPDATE SET expires_at=EXCLUDED.expires_at")
                .bind(principal.vault).bind(draft_id).bind(attachment_id).execute(&mut *tx).await
                .map_err(|error| database_unavailable(&error, "attachment_finalize_draft_hold"))?;
        }
        tx.commit()
            .await
            .map_err(|error| database_unavailable(&error, "attachment_finalize_commit"))?;
        return Ok(Json(
            json!({"attachment_id":attachment_id,"duplicate":false}),
        ));
    }
    Err(ApiError(
        StatusCode::CONFLICT,
        "attachment_upload_in_progress",
    ))
}

fn use_kind_name(kind: AttachmentUseKind) -> &'static str {
    match kind {
        AttachmentUseKind::MessageHistory => "message_history",
        AttachmentUseKind::PendingSend => "pending_send",
        AttachmentUseKind::ContactPhoto => "contact_photo",
        AttachmentUseKind::RestoreCritical => "restore_critical",
    }
}

fn use_kind_from_name(kind: &str) -> ApiResult<AttachmentUseKind> {
    match kind {
        "message_history" => Ok(AttachmentUseKind::MessageHistory),
        "pending_send" => Ok(AttachmentUseKind::PendingSend),
        "contact_photo" => Ok(AttachmentUseKind::ContactPhoto),
        "restore_critical" => Ok(AttachmentUseKind::RestoreCritical),
        _ => Err(ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "attachment_use_corrupt",
        )),
    }
}

/// Registers an immutable protected use. A release is terminal: replaying the
/// same registration returns the released state instead of re-protecting it.
pub(super) async fn register_retention_use(
    State(s): State<ApiState>,
    h: HeaderMap,
    Path(attachment_id): Path<Uuid>,
    Json(request): Json<RegisterAttachmentUseRequest>,
) -> ApiResult<Json<AttachmentUseResponse>> {
    let principal = auth_with_mode(&s, &h).await?;
    authorize(&s, &principal, Operation::Upload).await?;
    request
        .validate()
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "invalid_attachment_use"))?;
    if request.attachment_id != attachment_id || request.device_id != principal.device {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "attachment_use_principal_mismatch",
        ));
    }
    let mut tx = scope::begin(&s.db, principal.vault)
        .await
        .map_err(|error| database_unavailable(&error, "attachment_use_begin"))?;
    lock_vault(&mut tx, principal.vault).await?;
    revalidate_principal(&mut tx, &principal).await?;
    withdraw_legacy_retention_mutation(&mut tx, &h, principal.vault, principal.device).await?;
    removal_error(&mut tx, principal.vault, attachment_id).await?;
    let requested_kind = use_kind_name(request.kind);
    let existing = sqlx::query("SELECT attachment_id,device_id,kind,released_at IS NOT NULL AS released FROM attachment_retention_uses WHERE vault_id=$1 AND use_id=$2 FOR UPDATE")
        .bind(principal.vault).bind(request.use_id).fetch_optional(&mut *tx).await
        .map_err(|error| database_unavailable(&error, "attachment_use_duplicate"))?;
    let state = if let Some(existing) = existing {
        if existing.get::<Uuid, _>("attachment_id") != attachment_id
            || existing.get::<Uuid, _>("device_id") != principal.device
            || existing.get::<String, _>("kind") != requested_kind
        {
            return Err(ApiError(StatusCode::CONFLICT, "attachment_use_conflict"));
        }
        if existing.get("released") {
            AttachmentUseState::Released
        } else {
            AttachmentUseState::Registered
        }
    } else {
        sqlx::query("INSERT INTO attachment_retention_uses(vault_id,use_id,attachment_id,device_id,kind) VALUES($1,$2,$3,$4,$5)")
            .bind(principal.vault).bind(request.use_id).bind(attachment_id).bind(principal.device).bind(requested_kind)
            .execute(&mut *tx).await.map_err(|error| insert_error(error, "attachment_use_insert"))?;
        AttachmentUseState::Registered
    };
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "attachment_use_commit"))?;
    Ok(Json(AttachmentUseResponse {
        use_id: request.use_id,
        attachment_id,
        device_id: principal.device,
        kind: request.kind,
        state,
    }))
}

/// Records the host's explicit post-reconciliation readiness signal.
/// False withdraws readiness; true is accepted only through this dedicated
/// current-protocol endpoint after host reconciliation has completed.
pub(super) async fn set_retention_capability(
    State(s): State<ApiState>,
    h: HeaderMap,
    Json(request): Json<RetentionCapabilityRequest>,
) -> ApiResult<StatusCode> {
    let principal = auth_with_mode(&s, &h).await?;
    request
        .validate()
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "retention_protocol_required"))?;
    let mut tx = scope::begin(&s.db, principal.vault)
        .await
        .map_err(|error| database_unavailable(&error, "retention_capability_begin"))?;
    lock_vault(&mut tx, principal.vault).await?;
    revalidate_principal(&mut tx, &principal).await?;
    // A current protocol participant explicitly re-establishes readiness only
    // through this endpoint after its host reconciliation completed. Missing
    // protocol mutations still withdraw it below; no elapsed-time revival.
    sqlx::query("INSERT INTO attachment_retention_devices(vault_id,device_id,cleanup_ready,reconciliation_needed) VALUES($1,$2,$3,FALSE) ON CONFLICT(vault_id,device_id) DO UPDATE SET cleanup_ready=EXCLUDED.cleanup_ready,reconciliation_needed=NOT EXCLUDED.cleanup_ready,updated_at=now()")
        .bind(principal.vault).bind(principal.device).bind(request.cleanup_ready)
        .execute(&mut *tx).await.map_err(|error| database_unavailable(&error, "retention_capability_update"))?;
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "retention_capability_commit"))?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn release_retention_use(
    State(s): State<ApiState>,
    h: HeaderMap,
    Path((attachment_id, use_id)): Path<(Uuid, Uuid)>,
    Json(request): Json<ReleaseAttachmentUseRequest>,
) -> ApiResult<Json<AttachmentUseResponse>> {
    let principal = auth_with_mode(&s, &h).await?;
    authorize(&s, &principal, Operation::Upload).await?;
    request
        .validate()
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "invalid_attachment_use"))?;
    if request.use_id != use_id
        || request.attachment_id != attachment_id
        || request.device_id != principal.device
    {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "attachment_use_principal_mismatch",
        ));
    }
    let mut tx = scope::begin(&s.db, principal.vault)
        .await
        .map_err(|error| database_unavailable(&error, "attachment_use_release_begin"))?;
    lock_vault(&mut tx, principal.vault).await?;
    revalidate_principal(&mut tx, &principal).await?;
    withdraw_legacy_retention_mutation(&mut tx, &h, principal.vault, principal.device).await?;
    removal_error(&mut tx, principal.vault, attachment_id).await?;
    let row = sqlx::query("UPDATE attachment_retention_uses SET released_at=COALESCE(released_at,now()) WHERE vault_id=$1 AND use_id=$2 AND attachment_id=$3 AND device_id=$4 RETURNING kind")
        .bind(principal.vault).bind(use_id).bind(attachment_id).bind(principal.device).fetch_optional(&mut *tx).await
        .map_err(|error| database_unavailable(&error, "attachment_use_release"))?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "attachment_use_not_found"))?;
    let kind = use_kind_from_name(&row.get::<String, _>("kind"))?;
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "attachment_use_release_commit"))?;
    Ok(Json(AttachmentUseResponse {
        use_id,
        attachment_id,
        device_id: principal.device,
        kind,
        state: AttachmentUseState::Released,
    }))
}

pub(super) async fn download_attachment(
    State(s): State<ApiState>,
    h: HeaderMap,
    Path(attachment_id): Path<Uuid>,
) -> ApiResult<Response> {
    let principal = auth_with_mode(&s, &h).await?;
    authorize(&s, &principal, Operation::Read).await?;
    let store = storage(&s)?;
    let mut tx = scope::begin(&s.db, principal.vault)
        .await
        .map_err(|error| database_unavailable(&error, "attachment_download_lookup_begin"))?;
    removal_error(&mut tx, principal.vault, attachment_id).await?;
    let row = sqlx::query(
        "SELECT object_key,ciphertext_bytes FROM attachments WHERE vault_id=$1 AND attachment_id=$2",
    )
    .bind(principal.vault)
    .bind(attachment_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|error| database_unavailable(&error, "attachment_download_lookup"))?
    .ok_or(ApiError(StatusCode::NOT_FOUND, "attachment_not_found"))?;
    let key: String = row.get("object_key");
    let total: i64 = row.get("ciphertext_bytes");
    drop(tx);
    let range = parse_range_headers(&h, total);
    if range == ByteRange::Invalid {
        return Ok(range_not_satisfiable(total));
    }
    if let ByteRange::Partial { start, end } = range {
        let stream = store
            .get_range(
                &key,
                ObjectRange {
                    start,
                    end,
                    total: total as u64,
                },
            )
            .await
            .map_err(|error| {
                storage_failure(
                    error,
                    ApiError(StatusCode::CONFLICT, "attachment_unavailable"),
                    "attachment_range_download",
                )
            })?;
        return Ok(Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header("content-type", "application/octet-stream")
            .header("content-disposition", "attachment")
            .header("x-content-type-options", "nosniff")
            .header("accept-ranges", "bytes")
            .header("content-length", end - start + 1)
            .header("content-range", format!("bytes {start}-{end}/{total}"))
            .body(Body::from_stream(stream))
            .expect("validated range response headers"));
    }
    let stream = store.get(&key).await.map_err(|error| {
        storage_failure(
            error,
            ApiError(StatusCode::CONFLICT, "attachment_unavailable"),
            "attachment_download",
        )
    })?;
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/octet-stream")
        .header("content-disposition", "attachment")
        .header("x-content-type-options", "nosniff")
        .body(Body::from_stream(stream))
        .expect("static response headers"))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ByteRange {
    Full,
    Partial { start: u64, end: u64 },
    Invalid,
}

fn parse_range_headers(headers: &HeaderMap, total: i64) -> ByteRange {
    let mut values = headers.get_all("range").iter();
    let Some(value) = values.next() else {
        return ByteRange::Full;
    };
    if values.next().is_some() {
        return ByteRange::Invalid;
    }
    value
        .to_str()
        .map_or(ByteRange::Invalid, |value| parse_single_range(value, total))
}

fn parse_single_range(value: &str, total: i64) -> ByteRange {
    let Some((unit, spec)) = value.split_once('=') else {
        return ByteRange::Invalid;
    };
    if unit.is_empty() {
        return ByteRange::Invalid;
    }
    if !unit.eq_ignore_ascii_case("bytes") {
        return ByteRange::Full;
    }
    if total <= 0 || spec.contains(',') {
        return ByteRange::Invalid;
    }
    let Some((start, end)) = spec.split_once('-') else {
        return ByteRange::Invalid;
    };
    if end.contains('-') {
        return ByteRange::Invalid;
    }
    let total = total as u64;
    match (parse_ascii_u64(start), parse_ascii_u64(end)) {
        (Ok(start), Ok(end)) if start <= end && start < total => ByteRange::Partial {
            start,
            end: end.min(total - 1),
        },
        (Ok(start), Err(_)) if end.is_empty() && start < total => ByteRange::Partial {
            start,
            end: total - 1,
        },
        (Err(_), Ok(suffix)) if start.is_empty() && suffix > 0 => ByteRange::Partial {
            start: total.saturating_sub(suffix),
            end: total - 1,
        },
        _ => ByteRange::Invalid,
    }
}

fn parse_ascii_u64(value: &str) -> Result<u64, ()> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(());
    }
    value.parse().map_err(|_| ())
}

fn range_not_satisfiable(total: i64) -> Response {
    Response::builder()
        .status(StatusCode::RANGE_NOT_SATISFIABLE)
        .header("content-range", format!("bytes */{total}"))
        .header("content-type", "application/json")
        .body(Body::from(r#"{"code":"invalid_range"}"#))
        .expect("static range error response")
}

#[derive(Deserialize)]
pub(super) struct RegisterAttachmentReferences {
    references: Vec<AttachmentReference>,
}

#[derive(Deserialize, Clone)]
pub(super) struct AttachmentReference {
    producer_device_id: String,
    producer_sequence: String,
}

/// Register the caller's own records that reference a reference-tracked
/// attachment. Native hosts call this before publishing envelopes that embed
/// the attachment in their ciphertext; the record need not be ingested yet.
/// Only a live attachment accepts registrations: once released, the attachment
/// is gone and late registrations are rejected rather than resurrecting it.
/// Idempotent: duplicate registrations are accepted.
pub(super) async fn register_attachment_references(
    State(s): State<ApiState>,
    h: HeaderMap,
    Path(attachment_id): Path<Uuid>,
    Json(request): Json<RegisterAttachmentReferences>,
) -> ApiResult<StatusCode> {
    let principal = auth_with_mode(&s, &h).await?;
    authorize(&s, &principal, Operation::Publish).await?;
    if request.references.is_empty() || request.references.len() > MAX_REFERENCES_PER_REQUEST {
        return Err(ApiError(StatusCode::BAD_REQUEST, "invalid_reference_count"));
    }
    // Every reference must name the caller's own record in canonical form:
    // lowercase hyphenated device UUID and an unsigned decimal sequence > 0.
    let mut sequences = Vec::with_capacity(request.references.len());
    for reference in &request.references {
        let device: Uuid = reference
            .producer_device_id
            .parse()
            .ok()
            .filter(|device: &Uuid| device.hyphenated().to_string() == reference.producer_device_id)
            .ok_or(ApiError(
                StatusCode::BAD_REQUEST,
                "invalid_producer_device_id",
            ))?;
        let sequence: i64 = reference
            .producer_sequence
            .parse()
            .ok()
            .filter(|sequence: &i64| {
                *sequence > 0 && sequence.to_string() == reference.producer_sequence
            })
            .ok_or(ApiError(
                StatusCode::BAD_REQUEST,
                "invalid_producer_sequence",
            ))?;
        if device != principal.device {
            return Err(ApiError(StatusCode::FORBIDDEN, "producer_device_mismatch"));
        }
        sequences.push(sequence);
    }

    let mut tx = scope::begin(&s.db, principal.vault)
        .await
        .map_err(|error| database_unavailable(&error, "register_attachment_refs_begin"))?;
    lock_vault(&mut tx, principal.vault).await?;
    revalidate_principal(&mut tx, &principal).await?;
    withdraw_legacy_retention_mutation(&mut tx, &h, principal.vault, principal.device).await?;
    removal_error(&mut tx, principal.vault, attachment_id).await?;
    // FOR SHARE on the live row blocks a concurrent release (which deletes it)
    // until this registration commits, and lets concurrent registrations proceed.
    let tracked: bool = sqlx::query_scalar("SELECT r.reference_tracked FROM attachments a JOIN upload_reservations r ON r.vault_id=a.vault_id AND r.attachment_id=a.attachment_id AND r.object_key=a.object_key AND r.finalized_at IS NOT NULL WHERE a.vault_id=$1 AND a.attachment_id=$2 FOR SHARE OF a")
        .bind(principal.vault)
        .bind(attachment_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| database_unavailable(&error, "register_attachment_lock"))?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "attachment_not_found"))?;
    if !tracked {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "attachment_not_reference_tracked",
        ));
    }
    sqlx::query("INSERT INTO attachment_record_references(vault_id,attachment_id,producer_device_id,producer_sequence,registered_by_device_id) SELECT $1,$2,$3,sequence,$3 FROM UNNEST($4::bigint[]) AS sequence ON CONFLICT DO NOTHING")
        .bind(principal.vault)
        .bind(attachment_id)
        .bind(principal.device)
        .bind(&sequences)
        .execute(&mut *tx)
        .await
        .map_err(|error| database_unavailable(&error, "register_attachment_insert"))?;
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "register_attachment_commit"))?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub(super) struct ReleaseAttachment {
    compaction_generation: String,
    release_before_cursor: String,
}

/// Reclaims a finalized, reference-tracked private attachment. Any device in
/// the vault may call it; the proof is server-verified, not role-based. The
/// attachment must have at least one registered reference and every registered
/// record must already be compacted at or below `release_before_cursor`, which
/// itself must not exceed the replay floor of the current compaction
/// generation. Unrelated records in the vault are irrelevant. The private row
/// and its deletion queue entry commit together; public derivatives keep their
/// own lifecycle. A repeat after success is a no-op, recognised by the retained
/// finalized reservation.
pub(super) async fn release_attachment(
    State(s): State<ApiState>,
    h: HeaderMap,
    Path(attachment_id): Path<Uuid>,
    Json(request): Json<ReleaseAttachment>,
) -> ApiResult<StatusCode> {
    let principal = auth_with_mode(&s, &h).await?;
    authorize(&s, &principal, Operation::AttachmentDelete).await?;
    let generation = parse_cursor(&request.compaction_generation)?;
    let cutoff = parse_cursor(&request.release_before_cursor)?;
    let not_proven = ApiError(StatusCode::CONFLICT, "attachment_release_not_proven");
    let mut tx = scope::begin(&s.db, principal.vault)
        .await
        .map_err(|error| database_unavailable(&error, "attachment_release_begin"))?;

    // Lock order: vault, then the live attachment row.
    let vault = sqlx::query(
        "SELECT compaction_generation,replay_floor_cursor FROM vaults WHERE vault_id=$1 FOR UPDATE",
    )
    .bind(principal.vault)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| database_unavailable(&error, "attachment_release_vault_lock"))?;
    revalidate_principal(&mut tx, &principal).await?;
    withdraw_legacy_retention_mutation(&mut tx, &h, principal.vault, principal.device).await?;
    let attachment = sqlx::query("SELECT a.object_key,r.reference_tracked FROM attachments a JOIN upload_reservations r ON r.vault_id=a.vault_id AND r.attachment_id=a.attachment_id AND r.object_key=a.object_key AND r.finalized_at IS NOT NULL WHERE a.vault_id=$1 AND a.attachment_id=$2 FOR UPDATE OF a")
        .bind(principal.vault)
        .bind(attachment_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| database_unavailable(&error, "attachment_release_attachment_lock"))?;
    let Some(attachment) = attachment else {
        // Already released: the finalized reservation outlives the private row.
        let released: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM upload_reservations WHERE vault_id=$1 AND attachment_id=$2 AND finalized_at IS NOT NULL AND reference_tracked)")
            .bind(principal.vault)
            .bind(attachment_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|error| database_unavailable(&error, "attachment_release_lookup"))?;
        return if released {
            Ok(StatusCode::NO_CONTENT)
        } else {
            Err(ApiError(StatusCode::NOT_FOUND, "attachment_not_found"))
        };
    };
    if !attachment.get::<bool, _>("reference_tracked") {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "attachment_not_reference_tracked",
        ));
    }
    let held: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM draft_attachment_holds WHERE vault_id=$1 AND attachment_id=$2 AND expires_at>now())")
        .bind(principal.vault).bind(attachment_id).fetch_one(&mut *tx).await
        .map_err(|error| database_unavailable(&error, "attachment_release_holds"))?;
    if held {
        return Err(not_proven);
    }
    let current_generation: i64 = vault.get("compaction_generation");
    let replay_floor: i64 = vault.get("replay_floor_cursor");
    if generation == 0 || generation != current_generation || cutoff > replay_floor {
        return Err(not_proven);
    }
    // At least one reference, and every registered record compacted at or
    // below the cutoff. Pending (not yet ingested) and retained records block.
    let proven: bool = sqlx::query_scalar("SELECT COALESCE(bool_and(EXISTS (SELECT 1 FROM compacted_records c WHERE c.vault_id=r.vault_id AND c.producer_device_id=r.producer_device_id AND c.producer_sequence=r.producer_sequence AND c.original_cursor <= $3)), false) FROM attachment_record_references r WHERE r.vault_id=$1 AND r.attachment_id=$2")
        .bind(principal.vault)
        .bind(attachment_id)
        .bind(cutoff)
        .fetch_one(&mut *tx)
        .await
        .map_err(|error| database_unavailable(&error, "attachment_release_check_refs"))?;
    if !proven {
        return Err(not_proven);
    }
    sqlx::query("DELETE FROM attachments WHERE vault_id=$1 AND attachment_id=$2")
        .bind(principal.vault)
        .bind(attachment_id)
        .execute(&mut *tx)
        .await
        .map_err(|error| database_unavailable(&error, "attachment_release_delete"))?;
    sqlx::query(QUEUE_NOW)
        .bind(attachment.get::<String, _>("object_key"))
        .bind(principal.vault)
        .bind("finalized_attachment")
        .execute(&mut *tx)
        .await
        .map_err(|error| database_unavailable(&error, "attachment_release_enqueue"))?;
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "attachment_release_commit"))?;
    Ok(StatusCode::NO_CONTENT)
}

fn public_token() -> String {
    let mut bytes = [0u8; 32];
    bytes[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    bytes[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    URL_SAFE_NO_PAD.encode(bytes)
}

fn safe_public_name(name: &str) -> Option<String> {
    let name = name.rsplit(['/', '\\']).next()?.trim();
    if name.is_empty() || name.len() > 100 || name == "." || name == ".." {
        return None;
    }
    let cleaned: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    (!cleaned.is_empty() && cleaned != "." && cleaned != "..").then_some(cleaned)
}

fn image_media_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

pub(super) async fn create_public_copy(
    State(s): State<ApiState>,
    h: HeaderMap,
    Path(attachment_id): Path<Uuid>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let principal = auth_with_mode(&s, &h).await?;
    authorize(&s, &principal, Operation::Publish).await?;
    let store = storage(&s)?;
    let _slot = upload_slot(&s)?;
    // Any active device of the vault may derive a public copy of a finalized attachment it can
    // already read (for example a received MMS image). The copy is a separate, client re-encoded
    // object owned by the requester; the private original is never promoted or exposed.
    // Revocation remains creator/owner-only, and other vaults' attachments stay invisible.
    let mut lookup_tx = scope::begin(&s.db, principal.vault)
        .await
        .map_err(|error| database_unavailable(&error, "public_copy_attachment_lookup_begin"))?;
    removal_error(&mut lookup_tx, principal.vault, attachment_id).await?;
    let readable: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM attachments WHERE vault_id=$1 AND attachment_id=$2")
            .bind(principal.vault)
            .bind(attachment_id)
            .fetch_optional(&mut *lookup_tx)
            .await
            .map_err(|error| database_unavailable(&error, "public_copy_attachment_lookup"))?;
    if readable.is_none() {
        return Err(ApiError(StatusCode::NOT_FOUND, "attachment_not_found"));
    }
    drop(lookup_tx);
    let name = h
        .get("x-file-name")
        .and_then(|value| value.to_str().ok())
        .and_then(safe_public_name)
        .ok_or(ApiError(StatusCode::BAD_REQUEST, "invalid_public_filename"))?;
    let mut spool = Spool::create().await?;
    let (bytes, _, prefix) = spool
        .fill(body, MAX_PUBLIC_COPY_BYTES, "public_copy_too_large", 12)
        .await?;
    let media_type = image_media_type(&prefix).ok_or(ApiError(
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "unsupported_public_media",
    ))?;
    let token = public_token();
    let digest = Sha256::digest(token.as_bytes());
    let share_id = Uuid::new_v4();
    let key = format!("public/{}/{}", principal.vault, Uuid::new_v4());
    // As with private reservations, resolve policy before opening the scoped
    // admission transaction; policy implementations may query this same pool.
    let quota = attachment_quota(&s, &principal)
        .await
        .unwrap_or(s.vault_attachment_quota_bytes);
    if quota <= 0 {
        return Err(ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            "vault_quota_exceeded",
        ));
    }

    // Admission: quota check, pending row and attempt intent commit together
    // under the vault lock, so concurrent copies cannot overbook.
    let mut tx = scope::begin(&s.db, principal.vault)
        .await
        .map_err(|error| database_unavailable(&error, "public_copy_begin"))?;
    lock_vault(&mut tx, principal.vault).await?;
    revalidate_principal(&mut tx, &principal).await?;
    withdraw_legacy_retention_mutation(&mut tx, &h, principal.vault, principal.device).await?;
    removal_error(&mut tx, principal.vault, attachment_id).await?;
    let used = quota_used(&mut tx, principal.vault).await?;
    if used.checked_add(bytes).is_none_or(|total| total > quota) {
        return Err(ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            "vault_quota_exceeded",
        ));
    }
    sqlx::query("INSERT INTO public_attachment_copies(share_id,vault_id,attachment_id,object_key,token_digest,safe_name,media_type,byte_count,created_by_device_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
        .bind(share_id).bind(principal.vault).bind(attachment_id).bind(&key).bind(digest.as_slice()).bind(&name).bind(media_type).bind(bytes).bind(principal.device)
        .execute(&mut *tx).await.map_err(|error| database_unavailable(&error, "public_copy_insert"))?;
    sqlx::query("INSERT INTO storage_deletions(object_key,vault_id,reason,not_before) VALUES($1,$2,'public_copy',now() + ($3::bigint * interval '1 second'))")
        .bind(&key).bind(principal.vault).bind(ATTEMPT_INTENT_GRACE_SECONDS)
        .execute(&mut *tx).await.map_err(|error| database_unavailable(&error, "public_copy_intent"))?;
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "public_copy_admit_commit"))?;

    if let Err(error) = store.put_file(&key, spool.path.clone(), bytes as u64).await {
        retire_failed_copy(&s.db, share_id, &key, principal.vault).await;
        return Err(storage_failure(
            error,
            ApiError(StatusCode::SERVICE_UNAVAILABLE, "storage_unavailable"),
            "public_copy_put",
        ));
    }
    drop(spool);
    let ready = async {
        let mut tx = scope::begin(&s.db, principal.vault)
            .await
            .map_err(|error| database_unavailable(&error, "public_copy_ready_begin"))?;
        if !claim_intent(&mut tx, &key).await? {
            return Err(ApiError(
                StatusCode::SERVICE_UNAVAILABLE,
                "storage_unavailable",
            ));
        }
        let updated = sqlx::query("UPDATE public_attachment_copies SET ready_at=now() WHERE share_id=$1 AND retired_at IS NULL")
            .bind(share_id).execute(&mut *tx).await
            .map_err(|error| database_unavailable(&error, "public_copy_ready"))?;
        if updated.rows_affected() != 1 {
            return Err(ApiError(StatusCode::NOT_FOUND, "public_copy_not_found"));
        }
        tx.commit()
            .await
            .map_err(|error| database_unavailable(&error, "public_copy_ready_commit"))
    };
    if let Err(error) = ready.await {
        retire_failed_copy(&s.db, share_id, &key, principal.vault).await;
        return Err(error);
    }
    Ok(Json(
        json!({"share_id":share_id,"token":token,"safe_name":name,"expires_in_seconds":604800}),
    ))
}

async fn retire_failed_copy(db: &PgPool, share_id: Uuid, key: &str, vault: Uuid) {
    let result = async {
        let mut tx = scope::begin(db, vault).await?;
        sqlx::query("UPDATE public_attachment_copies SET retired_at=COALESCE(retired_at,now()) WHERE share_id=$1")
            .bind(share_id)
            .execute(&mut *tx)
            .await
            ?;
        tx.commit().await
    }
    .await;
    if let Err(error) = result {
        tracing::warn!(error_kind = %error, "public copy retire failed; intent grace still applies");
    }
    queue_now(db, key, vault, "public_copy").await;
}

pub(super) async fn revoke_public_copy(
    State(s): State<ApiState>,
    h: HeaderMap,
    Path(share_id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    let principal = auth_with_mode(&s, &h).await?;
    authorize(&s, &principal, Operation::Revoke).await?;
    // Revocation and deletion enqueue are one transaction (fenced deletion).
    let mut tx = scope::begin(&s.db, principal.vault)
        .await
        .map_err(|error| database_unavailable(&error, "public_copy_revoke_begin"))?;
    let revoked = sqlx::query("WITH revoked AS (UPDATE public_attachment_copies SET revoked_at=now(),retired_at=COALESCE(retired_at,now()) WHERE share_id=$1 AND vault_id=$2 AND (created_by_device_id=$3 OR $4='owner') AND revoked_at IS NULL RETURNING object_key,vault_id) INSERT INTO storage_deletions(object_key,vault_id,reason) SELECT object_key,vault_id,'public_copy' FROM revoked ON CONFLICT (object_key) DO UPDATE SET not_before=now() RETURNING 1")
        .bind(share_id).bind(principal.vault).bind(principal.device).bind(&principal.role)
        .fetch_optional(&mut *tx).await.map_err(|error| database_unavailable(&error, "public_copy_revoke"))?;
    if revoked.is_none() {
        return Err(ApiError(StatusCode::NOT_FOUND, "public_copy_not_found"));
    }
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "public_copy_revoke_commit"))?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn download_public_copy(
    State(s): State<ApiState>,
    Path((token, safe_name)): Path<(String, String)>,
) -> ApiResult<Response> {
    let not_found = || ApiError(StatusCode::NOT_FOUND, "public_copy_not_found");
    if token.len() != 43
        || URL_SAFE_NO_PAD
            .decode(&token)
            .ok()
            .is_none_or(|bytes| bytes.len() != 32)
    {
        return Err(not_found());
    }
    let digest = Sha256::digest(token.as_bytes());
    // Hosted RLS cannot expose the copy table before the token selects a vault.
    // The resolver returns only that vault; metadata stays behind the scoped read.
    let query = if s.row_security {
        "SELECT vault_id FROM peppy.resolve_public_copy_vault($1)"
    } else if s.rls_enforced {
        "SELECT vault_id FROM community_resolve_public_copy_vault($1)"
    } else {
        "SELECT vault_id FROM public_attachment_copies WHERE token_digest=$1 AND revoked_at IS NULL AND retired_at IS NULL AND ready_at IS NOT NULL AND expires_at > now()"
    };
    let row = sqlx::query(query)
        .bind(digest.as_slice())
        .fetch_optional(&s.db)
        .await
        .map_err(|error| database_unavailable(&error, "public_copy_lookup"))?
        .ok_or_else(not_found)?;
    let vault_id = row.get("vault_id");
    authorize_resolved(&s, vault_id, Uuid::nil(), Operation::Export).await?;
    let mut tx = scope::begin(&s.db, vault_id)
        .await
        .map_err(|error| database_unavailable(&error, "public_copy_scoped_lookup_begin"))?;
    let row = sqlx::query("SELECT object_key,safe_name,media_type FROM public_attachment_copies WHERE token_digest=$1 AND revoked_at IS NULL AND retired_at IS NULL AND ready_at IS NOT NULL AND expires_at > now()")
        .bind(digest.as_slice())
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| database_unavailable(&error, "public_copy_scoped_lookup"))?
        .ok_or_else(not_found)?;
    let stored_name: String = row.get("safe_name");
    if safe_name != stored_name {
        return Err(not_found());
    }
    let key: String = row.get("object_key");
    let media_type: String = row.get("media_type");
    drop(tx);
    let stream = storage(&s)?
        .get(&key)
        .await
        .map_err(|error| storage_failure(error, not_found(), "public_copy_download"))?;
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header("content-type", media_type)
        .header(
            "content-disposition",
            format!("attachment; filename=\"{stored_name}\""),
        )
        .header("x-content-type-options", "nosniff")
        .header("content-security-policy", "sandbox; default-src 'none'")
        .header("referrer-policy", "no-referrer")
        .header("cache-control", "private, no-store")
        .body(Body::from_stream(stream))
        .expect("validated response headers"))
}

/// Removes expired, unfinalized reservations (optionally one vault) and queues
/// any uploaded object in the same statement. Bounded by `limit`.
pub(super) async fn retire_expired_reservations(
    db: &PgPool,
    vault: Option<Uuid>,
    limit: i64,
) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query("WITH expired AS (DELETE FROM upload_reservations WHERE ctid IN (SELECT ctid FROM upload_reservations WHERE finalized_at IS NULL AND deleting_at IS NULL AND expires_at <= now() AND ($1::uuid IS NULL OR vault_id=$1) ORDER BY expires_at LIMIT $2 FOR UPDATE SKIP LOCKED) RETURNING vault_id,object_key,uploaded_at) INSERT INTO storage_deletions(object_key,vault_id,reason) SELECT object_key,vault_id,'expired_reservation' FROM expired WHERE uploaded_at IS NOT NULL ON CONFLICT (object_key) DO UPDATE SET not_before=now()")
        .bind(vault)
        .bind(limit)
        .execute(db)
        .await?
        .rows_affected())
}

/// Per-vault request fencing counterpart to the worker-only cross-vault sweep.
async fn retire_expired_reservations_for_vault(
    db: &PgPool,
    vault: Uuid,
    limit: i64,
) -> Result<u64, sqlx::Error> {
    let mut tx = scope::begin(db, vault).await?;
    let retired = sqlx::query("WITH expired AS (DELETE FROM upload_reservations WHERE ctid IN (SELECT ctid FROM upload_reservations WHERE finalized_at IS NULL AND deleting_at IS NULL AND expires_at <= now() AND vault_id=$1 ORDER BY expires_at LIMIT $2 FOR UPDATE SKIP LOCKED) RETURNING vault_id,object_key,uploaded_at) INSERT INTO storage_deletions(object_key,vault_id,reason) SELECT object_key,vault_id,'expired_reservation' FROM expired WHERE uploaded_at IS NOT NULL ON CONFLICT (object_key) DO UPDATE SET not_before=now()")
        .bind(vault)
        .bind(limit)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    tx.commit().await?;
    Ok(retired)
}

/// Retires expired public copies and queues their objects in one statement.
pub(super) async fn retire_expired_public_copies(
    db: &PgPool,
    limit: i64,
) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query("WITH retired AS (UPDATE public_attachment_copies SET retired_at=now() WHERE ctid IN (SELECT ctid FROM public_attachment_copies WHERE retired_at IS NULL AND expires_at <= now() ORDER BY expires_at LIMIT $1 FOR UPDATE SKIP LOCKED) RETURNING object_key,vault_id) INSERT INTO storage_deletions(object_key,vault_id,reason) SELECT object_key,vault_id,'public_copy' FROM retired ON CONFLICT (object_key) DO UPDATE SET not_before=now()")
        .bind(limit)
        .execute(db)
        .await?
        .rows_affected())
}

/// Exponential retry delay for failed object deletes.
pub(super) fn delete_backoff_seconds(attempts: i32) -> i64 {
    1_i64
        .checked_shl(attempts.clamp(0, 30) as u32)
        .unwrap_or(MAX_DELETE_BACKOFF_SECONDS)
        .min(MAX_DELETE_BACKOFF_SECONDS)
}

/// Outcome of one deletion pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeletionStats {
    pub deleted: u64,
    pub retried: u64,
    pub skipped_referenced: u64,
}

/// Deletes due queued objects that nothing references. Claimed rows stay
/// locked during their bounded storage purge, so an attempt cannot be
/// attached and reaped concurrently. Failures are retried with backoff.
pub(super) async fn process_storage_deletions(
    db: &PgPool,
    store: &Storage,
    limit: i64,
) -> Result<DeletionStats, sqlx::Error> {
    let deadline = Instant::now() + PURGE_TIMEOUT;
    let mut stats = DeletionStats::default();
    let mut tx = db.begin().await?;
    let due = sqlx::query("SELECT d.object_key,d.attempts,(EXISTS (SELECT 1 FROM attachments a WHERE a.object_key=d.object_key) OR EXISTS (SELECT 1 FROM upload_reservations r WHERE r.object_key=d.object_key AND r.uploaded_at IS NOT NULL AND r.finalized_at IS NULL) OR EXISTS (SELECT 1 FROM public_attachment_copies p WHERE p.object_key=d.object_key AND p.retired_at IS NULL AND p.ready_at IS NOT NULL)) AS referenced FROM storage_deletions d WHERE d.not_before <= now() ORDER BY d.not_before LIMIT $1 FOR UPDATE OF d SKIP LOCKED")
        .bind(limit)
        .fetch_all(&mut *tx)
        .await?;
    for row in due {
        let key: String = row.get("object_key");
        if row.get::<bool, _>("referenced") {
            // Never delete a live object; the queue entry was stale.
            tracing::warn!("skipped deletion of a referenced storage object");
            sqlx::query("DELETE FROM storage_deletions WHERE object_key=$1")
                .bind(&key)
                .execute(&mut *tx)
                .await?;
            stats.skipped_referenced += 1;
            continue;
        }
        // Leave later rows due so the shared maintenance loop can return to draining outbox work.
        if Instant::now() >= deadline {
            break;
        }
        let retry = match tokio::time::timeout(PURGE_TIMEOUT, store.purge(&key)).await {
            Err(_) => {
                tracing::warn!(
                    error_kind = "storage purge timed out",
                    "storage purge failed; will retry"
                );
                true
            }
            Ok(Err(error)) => {
                tracing::warn!(error_kind = %error, "storage purge failed; will retry");
                true
            }
            Ok(Ok(())) => false,
        };
        if retry {
            sqlx::query("UPDATE storage_deletions SET attempts=attempts+1,not_before=now() + ($2::bigint * interval '1 second') WHERE object_key=$1")
                .bind(&key)
                .bind(delete_backoff_seconds(row.get::<i32, _>("attempts")))
                .execute(&mut *tx)
                .await?;
            stats.retried += 1;
            continue;
        }
        sqlx::query("DELETE FROM storage_deletions WHERE object_key=$1")
            .bind(&key)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE public_attachment_copies SET retired_at=COALESCE(retired_at,now()),purged_at=now() WHERE object_key=$1")
            .bind(&key)
            .execute(&mut *tx)
            .await?;
        // Retention removal debt clears only after the object deletion
        // and this durable completion update both succeed.
        sqlx::query("UPDATE attachment_removals SET purged_at=now() WHERE object_key=$1 AND purged_at IS NULL")
            .bind(&key)
            .execute(&mut *tx)
            .await?;
        stats.deleted += 1;
    }
    tx.commit().await?;
    Ok(stats)
}

/// One bounded storage maintenance pass: retire expired reservations and
/// copies, then process due deletions.
pub(super) async fn storage_maintenance(
    db: &PgPool,
    store: Option<&Storage>,
    limit: i64,
) -> Result<DeletionStats, sqlx::Error> {
    retire_expired_reservations(db, None, limit).await?;
    retire_expired_public_copies(db, limit).await?;
    // Recreate a lost queue reference without clearing debt. Purge is idempotent,
    // so a crash before the SQL commit safely retries; purged_at is recorded only
    // after a full purge.
    crate::attachment_retention::repair_retention_cleanup_queue(db, limit).await?;
    if let Err(error) = crate::draft_retention::expire_due(db, limit).await {
        tracing::warn!(
            error_kind = database_error_kind(&error),
            "draft retention expiry failed; continuing storage cleanup"
        );
    }
    match store {
        Some(store) => process_storage_deletions(db, store, limit).await,
        None => Ok(DeletionStats::default()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_single_byte_ranges() {
        assert_eq!(
            parse_single_range("bytes=2-5", 10),
            ByteRange::Partial { start: 2, end: 5 }
        );
        assert_eq!(
            parse_single_range("bytes=7-", 10),
            ByteRange::Partial { start: 7, end: 9 }
        );
        assert_eq!(
            parse_single_range("bytes=-3", 10),
            ByteRange::Partial { start: 7, end: 9 }
        );
        assert_eq!(
            parse_single_range("Bytes=2-5", 10),
            ByteRange::Partial { start: 2, end: 5 }
        );
        assert_eq!(parse_single_range("items=2-5", 10), ByteRange::Full);
    }

    #[test]
    fn rejects_invalid_or_unsatisfiable_byte_ranges() {
        for value in [
            "bytes=",
            "bytes=3-2",
            "bytes=10-",
            "bytes=-0",
            "bytes=+2-+5",
            "bytes=-+3",
            "bytes=0-1,3-4",
        ] {
            assert_eq!(parse_single_range(value, 10), ByteRange::Invalid);
        }
        assert_eq!(parse_single_range("bytes=0-0", 0), ByteRange::Invalid);
    }

    #[test]
    fn rejects_repeated_range_headers() {
        let mut headers = HeaderMap::new();
        headers.append("range", "bytes=0-1".parse().unwrap());
        headers.append("range", "bytes=3-4".parse().unwrap());
        assert_eq!(parse_range_headers(&headers, 10), ByteRange::Invalid);
    }

    #[test]
    fn delete_backoff_grows_and_is_capped() {
        assert_eq!(delete_backoff_seconds(0), 1);
        assert_eq!(delete_backoff_seconds(3), 8);
        assert_eq!(delete_backoff_seconds(12), MAX_DELETE_BACKOFF_SECONDS);
        assert_eq!(delete_backoff_seconds(i32::MAX), MAX_DELETE_BACKOFF_SECONDS);
        assert_eq!(delete_backoff_seconds(-5), 1);
    }

    #[test]
    fn public_names_and_media_are_restricted() {
        assert_eq!(
            safe_public_name("../photo.png").as_deref(),
            Some("photo.png")
        );
        assert_eq!(safe_public_name(".."), None);
        assert_eq!(image_media_type(b"<svg/>"), None);
        assert_eq!(image_media_type(b"\x89PNG\r\n\x1a\nx"), Some("image/png"));
    }

    #[cfg(unix)]
    #[test]
    fn concurrent_spool_directory_initialization_returns_one_path() {
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
        let threads: Vec<_> = (0..2)
            .map(|_| {
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    spool_dir().unwrap()
                })
            })
            .collect();
        barrier.wait();
        let paths: Vec<_> = threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect();
        assert_eq!(paths[0], paths[1]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spool_directory_and_files_are_private() {
        use std::os::unix::fs::MetadataExt;

        let (first, second) = tokio::join!(Spool::create(), Spool::create());
        let first = first.unwrap();
        let second = second.unwrap();
        let directory = first.path.parent().unwrap();
        assert_eq!(directory, second.path.parent().unwrap());
        let name = directory.file_name().unwrap().to_str().unwrap();
        let suffix = name
            .strip_prefix(&format!("peppy-spool-{}-", std::process::id()))
            .expect("spool directory must include the process ID");
        assert_eq!(suffix.len(), 32);
        assert!(suffix.bytes().all(|byte| byte.is_ascii_hexdigit()));
        let metadata = std::fs::symlink_metadata(directory).unwrap();
        assert!(metadata.file_type().is_dir());
        assert!(!metadata.file_type().is_symlink());
        assert_eq!(metadata.mode() & 0o7777, 0o700);
        let uid = std::process::Command::new("id").arg("-u").output().unwrap();
        assert!(uid.status.success());
        let uid: u32 = std::str::from_utf8(&uid.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_eq!(metadata.uid(), uid);
        assert_eq!(
            std::fs::metadata(&first.path).unwrap().mode() & 0o7777,
            0o600
        );
    }

    #[tokio::test]
    async fn spool_file_is_removed_when_dropped_mid_request() {
        let spool = Spool::create().await.unwrap();
        let path = spool.path.clone();
        assert!(path.exists());
        drop(spool);
        assert!(!path.exists());
    }
}
