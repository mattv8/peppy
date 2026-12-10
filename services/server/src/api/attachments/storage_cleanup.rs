//! Reservation expiry and the durable object-deletion worker.

use super::*;

/// Removes expired, unfinalized reservations (optionally one vault) and queues
/// any uploaded object in the same statement. Bounded by `limit`.
pub(in crate::api) async fn retire_expired_reservations(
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
pub(super) async fn retire_expired_reservations_for_vault(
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

/// Exponential retry delay for failed object deletes.
pub(in crate::api) fn delete_backoff_seconds(attempts: i32) -> i64 {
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
pub(in crate::api) async fn process_storage_deletions(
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
pub(in crate::api) async fn storage_maintenance(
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
