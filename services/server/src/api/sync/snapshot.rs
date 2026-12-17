//! Immutable ciphertext snapshot download, manifest and generations.

use super::*;

#[derive(Serialize)]
pub(super) struct SnapshotPage {
    pub(super) high_water_cursor: String,
    pub(super) compaction_generation: String,
    pub(super) next_after: Option<String>,
    pub(super) records: Vec<CursorRecord>,
}

/// `GET /v1/snapshot` — fixes a cut for immutable ciphertext record paging.
pub(in crate::api) async fn snapshot_start(
    State(s): State<ApiState>,
    h: HeaderMap,
) -> ApiResult<Json<Value>> {
    let p = auth_with_mode(&s, &h).await?;
    authorize(&s, &p, Operation::Export).await?;
    let read = async {
        let mut tx = read_only_snapshot(&s.db, p.vault).await?;
        let row = sqlx::query(
            "SELECT next_cursor,replay_floor_cursor,compaction_generation,key_epoch,profile_fingerprint FROM vaults WHERE vault_id=$1",
        )
        .bind(p.vault)
        .fetch_one(&mut *tx)
        .await?;
        let marks = Watermarks {
            high_water: row.get("next_cursor"),
            replay_floor: row.get("replay_floor_cursor"),
            compaction_generation: row.get("compaction_generation"),
        };
        let count: i64 = peppy_apm::child(
            peppy_apm::Operation::DbQuery,
            sqlx::query_scalar(
                "SELECT COUNT(*) FROM encrypted_records WHERE vault_id=$1 AND cursor<=$2",
            )
            .bind(p.vault)
            .bind(marks.high_water)
            .fetch_one(&mut *tx),
            peppy_apm::Outcome::from_result,
        )
        .await?;
        let compaction_active: bool = sqlx::query_scalar(ROSTER_FENCED)
            .bind(p.vault)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok::<_, sqlx::Error>((marks, row, count, compaction_active))
    };
    let (marks, row, count, compaction_active) = peppy_apm::child(
        peppy_apm::Operation::DbTransaction,
        read,
        peppy_apm::Outcome::from_result,
    )
    .await
    .map_err(|error| database_unavailable(&error, "snapshot_start"))?;
    // `compaction_supported` means this server stores compaction metadata and
    // fences snapshot pages by generation, so clients always send the fence.
    // Physical deletion is separately gated on every non-revoked device having
    // declared that it fences (`compaction_active`).
    Ok(Json(json!({
        "snapshot_version": 1,
        "compaction_supported": true,
        "origin_tags_supported": true,
        "compaction_active": compaction_active,
        "compaction_generation": marks.compaction_generation.to_string(),
        "vault_id": p.vault,
        "high_water_cursor": marks.high_water.to_string(),
        "record_count": count.to_string(),
        "replay_floor_cursor": marks.replay_floor.to_string(),
        "key_epoch": row.get::<i32, _>("key_epoch"),
        "profile_fingerprint": row.get::<String, _>("profile_fingerprint"),
        "max_page_size": MAX_PAGE,
        "manifest_supported": true,
        "max_manifest_page_size": MAX_MANIFEST_PAGE,
    })))
}

#[derive(Deserialize)]
pub(in crate::api) struct SnapshotPageQuery {
    high_water: String,
    compaction_generation: Option<String>,
    after: Option<String>,
    limit: Option<u16>,
}

pub(super) struct SnapshotPageRequest {
    pub(super) high_water: i64,
    pub(super) compaction_generation: Option<i64>,
    pub(super) after: i64,
}

pub(super) async fn snapshot_preamble(
    state: &ApiState,
    principal: &Principal,
    query: &SnapshotPageQuery,
    operation: &'static str,
) -> Result<Result<(SnapshotPageRequest, Transaction<'static, Postgres>), Resync>, ApiError> {
    let high_water = parse_cursor(&query.high_water)?;
    let compaction_generation = query
        .compaction_generation
        .as_deref()
        .map(parse_cursor)
        .transpose()?;
    let after = parse_cursor(query.after.as_deref().unwrap_or("0"))?;
    if after > high_water {
        return Err(ApiError(StatusCode::BAD_REQUEST, "invalid_cursor"));
    }
    let check_resync = |marks: &Watermarks| -> Option<Resync> {
        // Pre-compaction clients remain compatible until physical deletion. At
        // that point a missing generation fails closed instead of returning a
        // partial fixed-cut import.
        let generation_changed = compaction_generation
            .map_or(marks.compaction_generation != 0, |generation| {
                generation != marks.compaction_generation
            });
        if high_water > marks.high_water || generation_changed {
            Some(Resync {
                reason: if high_water > marks.high_water {
                    ResyncReason::CursorAhead
                } else {
                    ResyncReason::CompactionGenerationChanged
                },
                high_water: marks.high_water,
                replay_floor: marks.replay_floor,
            })
        } else {
            None
        }
    };
    let mut tx = read_only_snapshot(&state.db, principal.vault)
        .await
        .map_err(|error| database_unavailable(&error, operation))?;
    let row = sqlx::query(
        "SELECT v.next_cursor,v.replay_floor_cursor,v.compaction_generation,COALESCE(d.compaction_generation_fence,FALSE) AS fenced FROM vaults v LEFT JOIN devices d ON d.vault_id=v.vault_id AND d.device_id=$2 WHERE v.vault_id=$1",
    )
    .bind(principal.vault)
    .bind(principal.device)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| database_unavailable(&error, operation))?;
    let marks = Watermarks {
        high_water: row.get("next_cursor"),
        replay_floor: row.get("replay_floor_cursor"),
        compaction_generation: row.get("compaction_generation"),
    };
    let fenced: bool = row.get("fenced");
    if compaction_generation.is_some() && !fenced {
        // Commit the read-only snapshot before acquiring a write transaction
        // so we never hold two pool connections simultaneously. Sending the
        // fence is itself the device's declaration that it restarts a cut when
        // the generation changes.
        tx.commit()
            .await
            .map_err(|error| database_unavailable(&error, operation))?;
        declare_compaction_fence(&state.db, principal.vault, principal.device)
            .await
            .map_err(|error| database_unavailable(&error, "snapshot_compaction_declare"))?;
        if let Some(resync) = check_resync(&marks) {
            return Ok(Err(resync));
        }
        tx = read_only_snapshot(&state.db, principal.vault)
            .await
            .map_err(|error| database_unavailable(&error, operation))?;
        let marks = watermarks(&mut tx, principal.vault)
            .await
            .map_err(|error| database_unavailable(&error, operation))?;
        if let Some(resync) = check_resync(&marks) {
            tx.commit()
                .await
                .map_err(|error| database_unavailable(&error, operation))?;
            return Ok(Err(resync));
        }
    } else if let Some(resync) = check_resync(&marks) {
        tx.commit()
            .await
            .map_err(|error| database_unavailable(&error, operation))?;
        return Ok(Err(resync));
    }
    Ok(Ok((
        SnapshotPageRequest {
            high_water,
            compaction_generation,
            after,
        },
        tx,
    )))
}

/// `GET /v1/snapshot/records?high_water=&after=&limit=` — one stable page under a fixed cut.
///
/// Records are immutable and cursors are allocated in commit order under the
/// vault lock, so every page at or below `high_water` is stable without holding
/// a server-side snapshot session.
pub(in crate::api) async fn snapshot_records(
    State(s): State<ApiState>,
    h: HeaderMap,
    Query(q): Query<SnapshotPageQuery>,
) -> Result<Response, ApiError> {
    let p = auth_with_mode(&s, &h).await?;
    authorize(&s, &p, Operation::Export).await?;
    let limit = page_limit(q.limit);
    let (request, mut tx) = match snapshot_preamble(&s, &p, &q, "snapshot_records").await? {
        Ok(context) => context,
        Err(resync) => return Ok(resync.into_response()),
    };
    let rows = fetch_budgeted(
        &mut tx,
        PageSource::ImmutableRecords,
        p.vault,
        request.after,
        request.high_water,
        limit,
    )
    .await
    .map_err(|error| database_unavailable(&error, "snapshot_records"))?;
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "snapshot_records"))?;
    Ok(Json(SnapshotPage {
        high_water_cursor: request.high_water.to_string(),
        compaction_generation: request
            .compaction_generation
            .unwrap_or_default()
            .to_string(),
        next_after: next_after(&rows, request.high_water),
        records: rows,
    })
    .into_response())
}

#[derive(Serialize)]
pub(super) struct SnapshotManifestEntry {
    pub(super) cursor: String,
    pub(super) digest: String,
    pub(super) flags: u8,
}

#[derive(Serialize)]
pub(super) struct SnapshotManifestPage {
    pub(super) high_water_cursor: String,
    pub(super) compaction_generation: String,
    pub(super) next_after: Option<String>,
    pub(super) entries: Vec<SnapshotManifestEntry>,
}

pub(super) async fn fetch_manifest(
    tx: &mut Transaction<'_, Postgres>,
    vault: Uuid,
    after: i64,
    upper: i64,
    limit: i64,
) -> Result<(Vec<SnapshotManifestEntry>, Option<i64>), sqlx::Error> {
    const _: () = assert!(WIRE_FLAG_COMPACTION == 1 && WIRE_FLAG_ORIGIN_TAG == 2);
    let rows = peppy_apm::child(
        peppy_apm::Operation::DbQuery,
        sqlx::query(
            "SELECT cursor, cipher_digest,
                CASE WHEN wire_flags IS NOT NULL THEN (wire_flags & 1) <> 0
                     ELSE COALESCE(jsonb_typeof(envelope->'compaction') <> 'null', FALSE) END AS has_compaction,
                CASE WHEN wire_flags IS NOT NULL THEN (wire_flags & 2) <> 0
                     ELSE COALESCE(jsonb_typeof(envelope->'origin_tag') <> 'null', FALSE) END AS has_origin_tag
         FROM encrypted_records
         WHERE vault_id=$1 AND cursor>$2 AND cursor<=$3
         ORDER BY cursor
         LIMIT $4",
        )
        .bind(vault)
        .bind(after)
        .bind(upper)
        .bind(limit)
        .fetch_all(&mut **tx),
        peppy_apm::Outcome::from_result,
    )
    .await?;
    let last = rows.last().map(|row| row.get::<i64, _>("cursor"));
    let entries = rows
        .into_iter()
        .map(|row| SnapshotManifestEntry {
            cursor: row.get::<i64, _>("cursor").to_string(),
            digest: hex::encode(row.get::<Vec<u8>, _>("cipher_digest")),
            flags: u8::from(row.get::<bool, _>("has_compaction"))
                | (u8::from(row.get::<bool, _>("has_origin_tag")) << 1),
        })
        .collect();
    Ok((entries, last))
}

/// `GET /v1/snapshot/manifest?high_water=&after=&limit=` — record digests for verified resync.
pub(in crate::api) async fn snapshot_manifest(
    State(s): State<ApiState>,
    h: HeaderMap,
    Query(q): Query<SnapshotPageQuery>,
) -> Result<Response, ApiError> {
    let p = auth_with_mode(&s, &h).await?;
    authorize(&s, &p, Operation::Export).await?;
    let limit = i64::from(q.limit.unwrap_or(1_000).clamp(1, MAX_MANIFEST_PAGE));
    let (request, mut tx) = match snapshot_preamble(&s, &p, &q, "snapshot_manifest").await? {
        Ok(context) => context,
        Err(resync) => return Ok(resync.into_response()),
    };
    let (entries, last) =
        fetch_manifest(&mut tx, p.vault, request.after, request.high_water, limit)
            .await
            .map_err(|error| database_unavailable(&error, "snapshot_manifest"))?;
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "snapshot_manifest"))?;
    Ok(Json(SnapshotManifestPage {
        high_water_cursor: request.high_water.to_string(),
        compaction_generation: request
            .compaction_generation
            .unwrap_or_default()
            .to_string(),
        next_after: next_after_cursor(last, request.high_water),
        entries,
    })
    .into_response())
}
