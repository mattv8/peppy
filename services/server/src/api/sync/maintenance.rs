//! Outbox drain, replay-log retention and background maintenance.

use super::*;

/// Result of one outbox drain pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DrainStats {
    pub published: u64,
    pub deleted: u64,
}

/// Claims due outbox references, publishes their committed cursor as an
/// in-process latency hint, marks them delivered, and deletes delivered
/// references older than the retention. Delivery is at-least-once: a crash
/// before commit republishes, which receivers ignore by cursor. Hints are never
/// authoritative; sockets also rescan committed rows on a timer.
pub async fn drain_outbox(
    db: &PgPool,
    hints: &broadcast::Sender<(Uuid, i64)>,
    batch_size: i64,
    delivered_retention: Duration,
) -> Result<DrainStats, sqlx::Error> {
    let batch_size = batch_size.max(1);
    let mut tx = db.begin().await?;
    let due = sqlx::query("SELECT vault_id,cursor,kind FROM outbox_jobs WHERE delivered_at IS NULL AND available_at<=now() ORDER BY available_at,vault_id,cursor LIMIT $1 FOR UPDATE SKIP LOCKED")
        .bind(batch_size)
        .fetch_all(&mut *tx)
        .await?;
    let mut vaults = Vec::with_capacity(due.len());
    let mut cursors = Vec::with_capacity(due.len());
    let mut kinds = Vec::with_capacity(due.len());
    for row in &due {
        vaults.push(row.get::<Uuid, _>("vault_id"));
        cursors.push(row.get::<i64, _>("cursor"));
        kinds.push(row.get::<String, _>("kind"));
    }
    if !due.is_empty() {
        sqlx::query("UPDATE outbox_jobs o SET delivered_at=now(),attempts=o.attempts+1 FROM UNNEST($1::uuid[],$2::bigint[],$3::text[]) AS d(vault_id,cursor,kind) WHERE o.vault_id=d.vault_id AND o.cursor=d.cursor AND o.kind=d.kind")
            .bind(&vaults)
            .bind(&cursors)
            .bind(&kinds)
            .execute(&mut *tx)
            .await?;
    }
    // Publish while the claim is held; if commit fails the jobs are retried.
    for (vault, cursor) in vaults.iter().zip(&cursors) {
        let _ = hints.send((*vault, *cursor));
    }
    tx.commit().await?;
    let deleted = sqlx::query("DELETE FROM outbox_jobs WHERE ctid IN (SELECT ctid FROM outbox_jobs WHERE delivered_at IS NOT NULL AND delivered_at < now() - ($1::bigint * interval '1 millisecond') LIMIT $2)")
        .bind(interval_millis(delivered_retention))
        .bind(batch_size)
        .execute(db)
        .await?
        .rows_affected();
    Ok(DrainStats {
        published: cursors.len() as u64,
        deleted,
    })
}

/// Progress of the devices that still count toward a vault's replay floor, as
/// the lowest cursor among them (NULL when none counts). A device counts when it
/// is not revoked and either reported within the retention (its stored cursor)
/// or has no report and was paired within the retention (cursor 0). Expects
/// `$1` = retention in milliseconds, `d` = `devices` and `c` = `device_cursors`.
pub(super) const COUNTED_PROGRESS: &str = "MIN(CASE WHEN d.revoked_at IS NULL AND c.reported_at >= now() - ($1::bigint * interval '1 millisecond') THEN c.receive_cursor WHEN d.revoked_at IS NULL AND c.device_id IS NULL AND d.created_at >= now() - ($1::bigint * interval '1 millisecond') THEN 0 END)";

pub(super) fn compute_prune_cut(
    floor: i64,
    age_cut: i64,
    progress_cut: Option<i64>,
    newest: i64,
    chunk_limit: i64,
) -> i64 {
    age_cut
        .max(progress_cut.map_or(age_cut, |cursor| cursor.min(newest)))
        .min(floor.saturating_add(chunk_limit))
}

/// Prunes the eligible contiguous prefix of each vault's transport log and
/// advances `replay_floor_cursor` in bounded `PRUNE_TX_CHUNK_ROWS` transactions
/// (up to `PRUNE_BATCH_ROWS` per vault per pass), releasing `vaults FOR UPDATE`
/// between chunks so concurrent ingests can interleave. Immutable
/// `encrypted_records` are never touched. Returns the number of rows removed.
///
/// A row is eligible when it is older than the retention (the cap) or when every
/// counted device has already received it (progress). The floor moves to the
/// greater of the age cut (rows older than the retention) and the progress cut
/// (the lowest cursor of the counted devices).
/// Candidate vaults are the union of two bounded sets: vaults with rows older
/// than the retention (`event_log_created_at`), and vaults whose progress cut is
/// above their floor, largest distance first (a full pass over `devices` and
/// `device_cursors`). Each set is capped at `PRUNE_BATCH_VAULTS`; a pruned vault
/// leaves its set, so the others rotate in.
pub async fn prune_replay_log(db: &PgPool, retention: Duration) -> Result<u64, sqlx::Error> {
    let retention = interval_millis(retention);
    let aged: Vec<Uuid> = sqlx::query_scalar("SELECT DISTINCT vault_id FROM event_log WHERE created_at < now() - ($1::bigint * interval '1 millisecond') LIMIT $2")
        .bind(retention)
        .bind(PRUNE_BATCH_VAULTS)
        .fetch_all(db)
        .await?;
    let progressed: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT p.vault_id FROM (SELECT d.vault_id, {COUNTED_PROGRESS} AS progress FROM devices d LEFT JOIN device_cursors c ON c.vault_id=d.vault_id AND c.device_id=d.device_id GROUP BY d.vault_id) p JOIN vaults v ON v.vault_id=p.vault_id WHERE p.progress > v.replay_floor_cursor AND EXISTS (SELECT 1 FROM event_log e WHERE e.vault_id=v.vault_id) ORDER BY p.progress - v.replay_floor_cursor DESC LIMIT $2"
    )))
    .bind(retention)
    .bind(PRUNE_BATCH_VAULTS)
    .fetch_all(db)
    .await?;
    let mut vaults = aged;
    for vault in progressed {
        if !vaults.contains(&vault) {
            vaults.push(vault);
        }
    }
    let mut removed = 0;
    for vault in vaults {
        let mut remaining = PRUNE_BATCH_ROWS;
        while remaining > 0 {
            let chunk_limit = remaining.min(PRUNE_TX_CHUNK_ROWS);
            let mut tx = db.begin().await?;
            // Ingest allocates cursors under this lock, so no cursor can appear
            // below the computed cut while it is held.
            let Some(floor): Option<i64> = sqlx::query_scalar(
                "SELECT replay_floor_cursor FROM vaults WHERE vault_id=$1 FOR UPDATE",
            )
            .bind(vault)
            .fetch_optional(&mut *tx)
            .await?
            else {
                tx.commit().await?;
                break;
            };
            let bounds = sqlx::query("SELECT (SELECT MIN(cursor) FROM event_log WHERE vault_id=$1 AND created_at >= now() - ($2::bigint * interval '1 millisecond')) AS youngest, (SELECT MAX(cursor) FROM event_log WHERE vault_id=$1) AS newest")
                .bind(vault)
                .bind(retention)
                .fetch_one(&mut *tx)
                .await?;
            let youngest: Option<i64> = bounds.get("youngest");
            let newest: Option<i64> = bounds.get("newest");
            let Some(newest) = newest else {
                tx.commit().await?;
                break;
            };
            let age_cut = youngest.map_or(newest, |cursor| cursor - 1);
            // NULL (no counted device) means no progress cut. Never pass the newest
            // cursor here: that would prune rows nobody has received.
            let progress_cut: Option<i64> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT {COUNTED_PROGRESS} FROM devices d LEFT JOIN device_cursors c ON c.vault_id=d.vault_id AND c.device_id=d.device_id WHERE d.vault_id=$2"
            )))
            .bind(retention)
            .bind(vault)
            .fetch_one(&mut *tx)
            .await?;
            let cut = compute_prune_cut(floor, age_cut, progress_cut, newest, chunk_limit);
            if cut <= floor {
                tx.commit().await?;
                break;
            }
            removed += sqlx::query("DELETE FROM event_log WHERE vault_id=$1 AND cursor<=$2")
                .bind(vault)
                .bind(cut)
                .execute(&mut *tx)
                .await?
                .rows_affected();
            sqlx::query("UPDATE vaults SET replay_floor_cursor=$2 WHERE vault_id=$1")
                .bind(vault)
                .bind(cut)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            let advanced = cut - floor;
            remaining = remaining.saturating_sub(advanced);
            if advanced < chunk_limit {
                break;
            }
        }
    }
    Ok(removed)
}

/// Starts the bounded in-process maintenance loop. It stops when the router's
/// hint sender is dropped or the pool closes; there is no separate worker.
pub(in crate::api) fn spawn_maintenance(
    db: PgPool,
    hints: &broadcast::Sender<(Uuid, i64)>,
    storage: Option<Storage>,
    options: TransportOptions,
) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        tracing::warn!("no tokio runtime; outbox drain and replay pruning are disabled");
        return;
    };
    let weak = hints.downgrade();
    runtime.spawn(async move {
        let mut drain = tokio::time::interval(options.outbox_drain_interval);
        drain.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut prune = tokio::time::interval(options.replay_prune_interval);
        prune.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut cleanup = tokio::time::interval(options.storage_cleanup_interval);
        cleanup.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = drain.tick() => {
                    let Some(hints) = weak.upgrade() else { return };
                    if db.is_closed() { return; }
                    if let Err(error) = drain_outbox(&db, &hints, options.outbox_batch_size, options.outbox_delivered_retention).await {
                        tracing::warn!(error_kind = %error, "outbox drain failed");
                    }
                }
                _ = prune.tick() => {
                    if weak.strong_count() == 0 || db.is_closed() { return; }
                    match prune_replay_log(&db, options.replay_retention).await {
                        Ok(0) => {}
                        Ok(rows) => tracing::info!(rows, "pruned replay log rows"),
                        Err(error) => tracing::warn!(error_kind = %error, "replay pruning failed"),
                    }
                    match compact_records(&db).await {
                        Ok(0) => {}
                        Ok(rows) => tracing::info!(rows, "physically compacted superseded records"),
                        Err(error) => tracing::warn!(error_kind = %error, "record compaction failed"),
                    }
                }
                _ = cleanup.tick() => {
                    if weak.strong_count() == 0 || db.is_closed() { return; }
                    if let Err(error) = super::super::attachments::storage_maintenance(&db, storage.as_ref(), options.storage_cleanup_batch).await {
                        tracing::warn!(error_kind = %error, "storage cleanup failed");
                    }
                }
            }
        }
    });
}
