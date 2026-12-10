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

mod public_copies;
mod retention;
mod storage_cleanup;
#[cfg(test)]
mod tests;
mod upload;

pub(in crate::api) use public_copies::*;
pub(in crate::api) use retention::*;
pub use storage_cleanup::*;
pub(in crate::api) use upload::*;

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
