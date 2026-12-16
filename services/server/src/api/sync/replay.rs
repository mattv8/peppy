//! Replay queries, cursors, the event/snapshot record shapes and resume.

use super::*;

/// One committed envelope, kept as the database's serialized JSON so pages
/// are moved into the response without building or cloning a `Value` tree.
pub(in crate::api) struct CursorRecord {
    pub cursor: i64,
    pub envelope: Box<RawValue>,
}

impl Serialize for CursorRecord {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut record = serializer.serialize_struct("CursorRecord", 2)?;
        record.serialize_field("cursor", &self.cursor.to_string())?;
        record.serialize_field("envelope", &self.envelope)?;
        record.end()
    }
}

/// WebSocket `event` frame.
pub(in crate::api) struct EventFrame(CursorRecord);

impl EventFrame {
    pub(in crate::api) fn new(record: CursorRecord) -> Self {
        Self(record)
    }
}

impl Serialize for EventFrame {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut frame = serializer.serialize_struct("EventFrame", 3)?;
        frame.serialize_field("type", "event")?;
        frame.serialize_field("cursor", &self.0.cursor.to_string())?;
        frame.serialize_field("envelope", &self.0.envelope)?;
        frame.end()
    }
}

/// Source table for a budgeted page. Both are trusted constants.
#[derive(Clone, Copy)]
pub(super) enum PageSource {
    TransportLog,
    ImmutableRecords,
}

/// Reads rows in `(after, upper]` in cursor order, at most `limit` rows and at
/// most `PAGE_BYTE_BUDGET` serialized bytes (always at least one row). The
/// budget is applied in SQL, so oversized pages are never transferred.
pub(super) async fn fetch_budgeted(
    tx: &mut Transaction<'_, Postgres>,
    source: PageSource,
    vault: Uuid,
    after: i64,
    upper: i64,
    limit: i64,
) -> Result<Vec<CursorRecord>, sqlx::Error> {
    let table = match source {
        PageSource::TransportLog => "event_log",
        PageSource::ImmutableRecords => "encrypted_records",
    };
    let query = format!(
        "SELECT cursor,body FROM (SELECT cursor,body,row_number() OVER w AS position,sum(octet_length(body)) OVER w AS running FROM (SELECT cursor,envelope::text AS body FROM {table} WHERE vault_id=$1 AND cursor>$2 AND cursor<=$3 ORDER BY cursor LIMIT $4) page WINDOW w AS (ORDER BY cursor)) sized WHERE position=1 OR running<=$5 ORDER BY cursor"
    );
    let rows = peppy_apm::child(
        peppy_apm::Operation::DbQuery,
        sqlx::query(&query)
            .bind(vault)
            .bind(after)
            .bind(upper)
            .bind(limit)
            .bind(PAGE_BYTE_BUDGET)
            .fetch_all(&mut **tx),
        peppy_apm::Outcome::from_result,
    )
    .await?;
    rows.into_iter()
        .map(|row| {
            let body: String = row.get("body");
            Ok(CursorRecord {
                cursor: row.get("cursor"),
                envelope: RawValue::from_string(body)
                    .map_err(|error| sqlx::Error::Decode(Box::new(error)))?,
            })
        })
        .collect()
}

/// Cursor to request next, or `None` when `records` reached `upper`.
pub(super) fn next_after(records: &[CursorRecord], upper: i64) -> Option<String> {
    next_after_cursor(records.last().map(|record| record.cursor), upper)
}

pub(super) fn next_after_cursor(last: Option<i64>, upper: i64) -> Option<String> {
    last.filter(|cursor| *cursor < upper)
        .map(|cursor| cursor.to_string())
}

pub(in crate::api) enum ReplayPage {
    Rows {
        high_water: i64,
        replay_floor: i64,
        rows: Vec<CursorRecord>,
    },
    Resync(Resync),
}

/// Reads one budgeted replay page after `after` from a single consistent
/// snapshot of the vault watermarks and transport log. Pruning moves the floor
/// and deletes rows atomically, so a page never silently skips a pruned cursor.
pub(in crate::api) async fn replay_page(
    db: &PgPool,
    vault: Uuid,
    after: i64,
    limit: i64,
) -> Result<ReplayPage, sqlx::Error> {
    peppy_apm::child(
        peppy_apm::Operation::Sync,
        peppy_apm::child(
            peppy_apm::Operation::DbTransaction,
            replay_page_inner(db, vault, after, limit),
            peppy_apm::Outcome::from_result,
        ),
        peppy_apm::Outcome::from_result,
    )
    .await
}

async fn replay_page_inner(
    db: &PgPool,
    vault: Uuid,
    after: i64,
    limit: i64,
) -> Result<ReplayPage, sqlx::Error> {
    let mut tx = read_only_snapshot(db, vault).await?;
    let marks = watermarks(&mut tx, vault).await?;
    if let Some(resync) = Resync::classify(after, marks.high_water, marks.replay_floor) {
        tx.commit().await?;
        return Ok(ReplayPage::Resync(resync));
    }
    let rows = fetch_budgeted(
        &mut tx,
        PageSource::TransportLog,
        vault,
        after,
        marks.high_water,
        limit,
    )
    .await?;
    tx.commit().await?;
    Ok(ReplayPage::Rows {
        high_water: marks.high_water,
        replay_floor: marks.replay_floor,
        rows,
    })
}

/// Watermarks used by the WebSocket handshake before replay begins.
pub(in crate::api) async fn position(
    db: &PgPool,
    vault: Uuid,
    cursor: i64,
) -> Result<Result<(i64, i64), Resync>, sqlx::Error> {
    let mut tx = read_only_snapshot(db, vault).await?;
    let marks = watermarks(&mut tx, vault).await?;
    tx.commit().await?;
    Ok(
        match Resync::classify(cursor, marks.high_water, marks.replay_floor) {
            Some(resync) => Err(resync),
            None => Ok((marks.high_water, marks.replay_floor)),
        },
    )
}

#[derive(Serialize)]
pub(super) struct EventsPage {
    pub(super) high_water_cursor: String,
    pub(super) replay_floor_cursor: String,
    pub(super) next_after: Option<String>,
    pub(super) events: Vec<CursorRecord>,
}

#[derive(Deserialize)]
pub(in crate::api) struct EventsQuery {
    after: Option<String>,
    limit: Option<u16>,
}

/// `GET /v1/events?after=&limit=` — retained transport replay.
pub(in crate::api) async fn events(
    State(s): State<ApiState>,
    h: HeaderMap,
    Query(q): Query<EventsQuery>,
) -> Result<Response, ApiError> {
    let p = auth_with_mode(&s, &h).await?;
    authorize(&s, &p, Operation::Sync).await?;
    if !still_active(&s, &p)
        .await
        .map_err(|error| database_unavailable(&error, "events_replay_revalidate"))?
    {
        return Err(ApiError(StatusCode::UNAUTHORIZED, "invalid_bearer"));
    }
    let after = parse_cursor(q.after.as_deref().unwrap_or("0"))?;
    match replay_page(&s.db, p.vault, after, page_limit(q.limit))
        .await
        .map_err(|error| database_unavailable(&error, "events_replay"))?
    {
        ReplayPage::Resync(resync) => Ok(resync.into_response()),
        ReplayPage::Rows {
            high_water,
            replay_floor,
            rows,
        } => {
            let next = next_after(&rows, high_water);
            record_device_cursor(&s.db, p.vault, p.device, after, next.is_none(), false).await;
            Ok(Json(EventsPage {
                high_water_cursor: high_water.to_string(),
                replay_floor_cursor: replay_floor.to_string(),
                next_after: next,
                events: rows,
            })
            .into_response())
        }
    }
}

/// Best-effort durable replay progress. A failed report never changes the
/// replay response or WebSocket handshake outcome.
///
/// A report that loses the race with pruning is simply not recorded. Its
/// device's next request is classified by `Resync::classify` against the real
/// floor, so the device either continues (its cursor is at or above the floor)
/// or is told to resync. Recorded cursors bound how far the floor moves; they
/// are not what makes replay correct.
///
/// Lock order: the vault row first, then `device_cursors`. Pruning and
/// revocation take the vault row first too, so no path waits for the vault
/// row while holding a `device_cursors` row. The decision read takes no lock; the
/// share lock on the vault row is taken only when a write is due. It waits for
/// the pruner's `FOR UPDATE`, so the floor read after it is the committed floor.
pub(in crate::api) async fn record_device_cursor(
    db: &PgPool,
    vault: Uuid,
    device: Uuid,
    cursor: i64,
    last_page: bool,
    hello: bool,
) {
    let result = async {
        let mut tx = crate::scope::begin(db, vault).await?;
        // Mirrors the upsert's WHERE below; the upsert stays the final arbiter.
        let stored: Option<(i64, bool)> = sqlx::query_as("SELECT receive_cursor, reported_at < now()-interval '5 minutes' FROM device_cursors WHERE vault_id=$1 AND device_id=$2")
            .bind(vault)
            .bind(device)
            .fetch_optional(&mut *tx)
            .await?;
        let due = match stored {
            None => true,
            Some((stored, stale)) => {
                cursor < stored || stale || (cursor != stored && (last_page || hello))
            }
        };
        if !due {
            return tx.commit().await;
        }
        // A cursor below the floor read under the share lock was pruned: not recorded.
        let floor: i64 = sqlx::query_scalar("SELECT replay_floor_cursor FROM vaults WHERE vault_id=$1 FOR SHARE")
            .bind(vault)
            .fetch_one(&mut *tx)
            .await?;
        if cursor < floor {
            return tx.commit().await;
        }
        sqlx::query("INSERT INTO device_cursors(vault_id,device_id,receive_cursor,reported_at) VALUES($1,$2,$3,now()) ON CONFLICT(vault_id,device_id) DO UPDATE SET receive_cursor=EXCLUDED.receive_cursor,reported_at=now() WHERE EXCLUDED.receive_cursor < device_cursors.receive_cursor OR device_cursors.reported_at < now()-interval '5 minutes' OR (EXCLUDED.receive_cursor <> device_cursors.receive_cursor AND ($4 OR $5))")
            .bind(vault)
            .bind(device)
            .bind(cursor)
            .bind(last_page)
            .bind(hello)
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    }
    .await;
    if let Err(error) = result {
        tracing::warn!(error_kind = %error, "device cursor report failed");
    }
}

#[derive(Deserialize)]
pub(in crate::api) struct PendingQuery {
    after: Option<String>,
    limit: Option<u16>,
}

/// `GET /v1/commands/pending` — references to commands without a receipt from
/// their original target gateway. Gateways see only commands targeted to them.
/// This is read-only reconciliation data; it never retargets or re-identifies.
pub(in crate::api) async fn pending_commands(
    State(s): State<ApiState>,
    h: HeaderMap,
    Query(q): Query<PendingQuery>,
) -> ApiResult<Json<Value>> {
    let p = auth_with_mode(&s, &h).await?;
    authorize(&s, &p, Operation::Sync).await?;
    let after = parse_cursor(q.after.as_deref().unwrap_or("0"))?;
    let mut tx = crate::scope::begin(&s.db, p.vault)
        .await
        .map_err(|error| database_unavailable(&error, "pending_commands_begin"))?;
    let is_executor = p.role == "gateway"
        || (p.role == "owner"
            && sqlx::query_scalar::<_, i32>(
                "SELECT 1 FROM device_capabilities WHERE vault_id=$1 AND device_id=$2",
            )
            .bind(p.vault)
            .bind(p.device)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|error| database_unavailable(&error, "pending_commands_capability_lookup"))?
            .is_some());
    let gateway_filter = is_executor.then_some(p.device);
    let rows = sqlx::query("SELECT c.command_id,c.producer_device_id,c.gateway_device_id,c.cursor FROM commands c WHERE c.vault_id=$1 AND ($2::uuid IS NULL OR c.gateway_device_id=$2) AND c.cursor>$3 AND NOT EXISTS (SELECT 1 FROM command_receipts r WHERE r.vault_id=c.vault_id AND r.command_id=c.command_id AND r.gateway_device_id=c.gateway_device_id) AND NOT EXISTS (SELECT 1 FROM devices d WHERE d.vault_id=c.vault_id AND d.device_id=c.producer_device_id AND d.revoked_at IS NOT NULL) ORDER BY c.cursor LIMIT $4")
        .bind(p.vault)
        .bind(gateway_filter)
        .bind(after)
        .bind(page_limit(q.limit))
        .fetch_all(&mut *tx)
        .await
        .map_err(|error| database_unavailable(&error, "pending_commands"))?;
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "pending_commands_commit"))?;
    Ok(Json(json!({
        "commands": rows.into_iter().map(|row| json!({
            "command_id": row.get::<Uuid, _>("command_id"),
            "producer_device_id": row.get::<Uuid, _>("producer_device_id"),
            "gateway_device_id": row.get::<Uuid, _>("gateway_device_id"),
            "cursor": row.get::<i64, _>("cursor").to_string(),
        })).collect::<Vec<_>>()
    })))
}
