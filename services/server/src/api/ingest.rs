//! Ciphertext ingest: commit, publisher pin, and receipts.

use super::*;

/// Bitmask stored in `encrypted_records.wire_flags` mirroring wire envelope
/// fields so manifest and compaction scans avoid detoasting JSONB envelopes.
pub(in crate::api) const WIRE_FLAG_COMPACTION: i16 = 1 << 0;
pub(in crate::api) const WIRE_FLAG_ORIGIN_TAG: i16 = 1 << 1;
pub(in crate::api) const WIRE_FLAG_OWNER_ONLY: i16 = 1 << 2;
pub(in crate::api) const WIRE_FLAG_PUBLISHER_PIN: i16 = 1 << 3;

pub(in crate::api) fn envelope_wire_flags(e: &Envelope, protected: bool) -> i16 {
    let mut flags = 0_i16;
    if e.compaction.is_some() {
        flags |= WIRE_FLAG_COMPACTION;
    }
    if e.origin_tag.is_some() {
        flags |= WIRE_FLAG_ORIGIN_TAG;
    }
    if e.owner_only {
        flags |= WIRE_FLAG_OWNER_ONLY;
    }
    if protected {
        flags |= WIRE_FLAG_PUBLISHER_PIN;
    }
    flags
}

pub(in crate::api) async fn ingest(
    State(s): State<ApiState>,
    h: HeaderMap,
    Json(e): Json<Envelope>,
) -> ApiResult<Json<Accepted>> {
    ingest_with_mode(s, h, e, false).await
}

pub(in crate::api) async fn ingest_publisher_pin(
    State(s): State<ApiState>,
    h: HeaderMap,
    Json(e): Json<Envelope>,
) -> ApiResult<Json<Accepted>> {
    ingest_with_mode(s, h, e, true).await
}

pub(in crate::api) async fn ingest_with_mode(
    s: ApiState,
    h: HeaderMap,
    e: Envelope,
    pin_mode: bool,
) -> ApiResult<Json<Accepted>> {
    let protected = e
        .origin_tag
        .as_ref()
        .is_some_and(is_publisher_pin_origin_tag);
    if !pin_mode && protected {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_envelope",
        ));
    }
    let p = authenticated(&s, &h, Operation::Send).await?;
    if e.vault_id.0 != p.vault || e.producer_device_id.0 != p.device {
        return Err(ApiError(StatusCode::FORBIDDEN, "producer_not_authorized"));
    }
    e.validate()
        .map_err(|_| ApiError(StatusCode::UNPROCESSABLE_ENTITY, "invalid_envelope"))?;
    if protected != pin_mode
        || (protected
            && (e.origin_tag != Some(publisher_pin_origin_tag(e.envelope_id))
                || e.purpose != EnvelopePurpose::Event
                || e.owner_only
                || e.route.is_some()
                || e.compaction.is_some()
                || e.ciphertext.len() > 8 * 1024))
    {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_envelope",
        ));
    }
    let digest = e
        .wire_digest()
        .map_err(|_| ApiError(StatusCode::UNPROCESSABLE_ENTITY, "invalid_envelope"))?;
    if e.producer_sequence.0 > i64::MAX as u64
        || e.compaction.as_ref().is_some_and(|compaction| {
            compaction
                .supersedes
                .iter()
                .any(|reference| reference.producer_sequence.0 > i64::MAX as u64)
        })
    {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_envelope",
        ));
    }
    let wire_flags = envelope_wire_flags(&e, protected);
    let (accepted, committed_cursor) = peppy_apm::child(
        peppy_apm::Operation::DbTransaction,
        async {
            let mut tx = scope::begin(&s.db, p.vault)
                .await
                .map_err(|error| database_unavailable(&error, "ingest_begin"))?;
            // Lock first: cursor allocation, duplicate detection and key-epoch cutover
            // are all serialized per vault, so concurrent identical retries resolve to
            // `duplicate:true` rather than a unique-violation conflict.
            let vault_meta = peppy_apm::child(
                peppy_apm::Operation::DbQuery,
                sqlx::query(
                    "SELECT key_epoch,profile_fingerprint,CASE WHEN $2 THEN public_key_profile->'crypto_suite' END AS pin_crypto_suite FROM vaults WHERE vault_id=$1 FOR UPDATE",
                )
                .bind(p.vault)
                .bind(pin_mode)
                .fetch_one(&mut *tx),
                peppy_apm::Outcome::from_result,
            )
            .await
            .map_err(|error| database_unavailable(&error, "ingest_vault_lock"))?;
            let role = revalidate_principal(&mut tx, &p).await?;
            if e.owner_only && role != "owner" {
                return Err(ApiError(StatusCode::FORBIDDEN, "owner_required"));
            }
            if protected {
                // Hold the relation lock through admission so a concurrent downgrade cannot
                // remove the guard between this check and the insert.
                sqlx::query("LOCK TABLE encrypted_records IN ROW EXCLUSIVE MODE")
                    .execute(&mut *tx)
                    .await
                    .map_err(|error| database_unavailable(&error, "pin_retention_lock"))?;
                let guarded: bool = sqlx::query_scalar("SELECT (SELECT count(*)=2 FROM pg_catalog.pg_trigger t JOIN pg_catalog.pg_proc f ON f.oid=t.tgfoid WHERE t.tgrelid='encrypted_records'::regclass AND NOT t.tgisinternal AND t.tgenabled IN ('O','A') AND ((t.tgname='publisher_pin_admit_v1' AND f.proname='publisher_pin_admit_v1' AND t.tgtype=23) OR (t.tgname='publisher_pin_retain_v1' AND f.proname='publisher_pin_retain_v1' AND t.tgtype=11))) AND EXISTS (SELECT 1 FROM pg_catalog.pg_index i JOIN pg_catalog.pg_class c ON c.oid=i.indexrelid JOIN pg_catalog.pg_am am ON am.oid=c.relam JOIN pg_catalog.pg_attribute v ON v.attrelid=i.indrelid AND v.attname='vault_id' JOIN pg_catalog.pg_attribute e ON e.attrelid=i.indrelid AND e.attname='envelope_id' WHERE i.indrelid='encrypted_records'::regclass AND c.relname='encrypted_records_vault_envelope_idx' AND am.amname='btree' AND i.indisvalid AND i.indisready AND NOT i.indisunique AND i.indnkeyatts=2 AND i.indnatts=2 AND i.indkey[0]=v.attnum AND i.indkey[1]=e.attnum AND i.indpred IS NULL AND i.indexprs IS NULL)")
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(|error| database_unavailable(&error, "pin_retention_guard"))?;
                if !guarded {
                    return Err(ApiError(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "publisher_pin_retention_unavailable",
                    ));
                }
                let lower = peppy_protocol::PUBLISHER_PIN_ORIGIN_PREFIX.to_vec();
                let mut upper = lower.clone();
                *upper.last_mut().expect("nonempty pin prefix") += 1;
                let has_tombstone: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM compacted_records WHERE vault_id=$1 AND origin_tag >= $2 AND origin_tag < $3)")
                    .bind(p.vault).bind(lower).bind(upper)
                    .fetch_one(&mut *tx).await
                    .map_err(|error| database_unavailable(&error, "pin_compacted_history"))?;
                if has_tombstone {
                    return Err(ApiError(StatusCode::CONFLICT, "idempotency_conflict"));
                }
                sqlx::query("SELECT set_config('peppy.publisher_pin_admit', 'on', true)")
                    .execute(&mut *tx)
                    .await
                    .map_err(|error| database_unavailable(&error, "pin_admission_setting"))?;
            }
            withdraw_legacy_retention_mutation(&mut tx, &h, p.vault, p.device).await?;
            // Identity lives in the immutable records, which outlive transport-log
            // pruning. A retry stays observable after a key epoch or route changes.
            let compacted = peppy_apm::child(
                peppy_apm::Operation::DbQuery,
                async {
                    if let Some(command_id) = e.command_id {
                        sqlx::query("SELECT original_cursor,cipher_digest,origin_tag FROM compacted_records WHERE vault_id=$1 AND producer_device_id=$2 AND producer_sequence=$3 UNION ALL SELECT original_cursor,cipher_digest,origin_tag FROM compacted_records WHERE vault_id=$1 AND producer_device_id=$2 AND envelope_id=$4 UNION ALL SELECT original_cursor,cipher_digest,origin_tag FROM compacted_records WHERE vault_id=$1 AND producer_device_id=$2 AND command_id=$5 AND command_id IS NOT NULL LIMIT 1")
                            .bind(p.vault)
                            .bind(p.device)
                            .bind(e.producer_sequence.0 as i64)
                            .bind(e.envelope_id.0)
                            .bind(command_id.0)
                            .fetch_optional(&mut *tx)
                            .await
                    } else {
                        sqlx::query("SELECT original_cursor,cipher_digest,origin_tag FROM compacted_records WHERE vault_id=$1 AND producer_device_id=$2 AND producer_sequence=$3 UNION ALL SELECT original_cursor,cipher_digest,origin_tag FROM compacted_records WHERE vault_id=$1 AND producer_device_id=$2 AND envelope_id=$4 LIMIT 1")
                            .bind(p.vault)
                            .bind(p.device)
                            .bind(e.producer_sequence.0 as i64)
                            .bind(e.envelope_id.0)
                            .fetch_optional(&mut *tx)
                            .await
                    }
                },
                peppy_apm::Outcome::from_result,
            )
            .await
            .map_err(|error| database_unavailable(&error, "ingest_compacted_duplicate_lookup"))?;
            if let Some(row) = compacted {
                let stored: Option<Vec<u8>> = row.get("origin_tag");
                let stored_protected = stored
                    .as_deref()
                    .is_some_and(|tag| tag.starts_with(peppy_protocol::PUBLISHER_PIN_ORIGIN_PREFIX));
                if !protected && !stored_protected && row.get::<Vec<u8>, _>("cipher_digest") == digest {
                    return Ok((
                        Accepted {
                            cursor: row.get::<i64, _>("original_cursor").to_string(),
                            duplicate: true,
                            origin_duplicate: false,
                        },
                        None,
                    ));
                }
                return Err(ApiError(StatusCode::CONFLICT, "idempotency_conflict"));
            }
            let existing = peppy_apm::child(
                peppy_apm::Operation::DbQuery,
                async {
                    if let Some(command_id) = e.command_id {
                        sqlx::query("SELECT cursor,cipher_digest,origin_tag,CASE WHEN $6 THEN envelope END AS envelope,envelope->>'origin_tag' AS wire_origin_tag FROM encrypted_records WHERE vault_id=$1 AND producer_device_id=$2 AND producer_sequence=$3 UNION ALL SELECT cursor,cipher_digest,origin_tag,CASE WHEN $6 THEN envelope END AS envelope,envelope->>'origin_tag' AS wire_origin_tag FROM encrypted_records WHERE vault_id=$1 AND producer_device_id=$2 AND envelope_id=$4 UNION ALL SELECT cursor,cipher_digest,origin_tag,CASE WHEN $6 THEN envelope END AS envelope,envelope->>'origin_tag' AS wire_origin_tag FROM encrypted_records WHERE vault_id=$1 AND producer_device_id=$2 AND command_id=$5 AND command_id IS NOT NULL LIMIT 1")
                            .bind(p.vault)
                            .bind(p.device)
                            .bind(e.producer_sequence.0 as i64)
                            .bind(e.envelope_id.0)
                            .bind(command_id.0)
                            .bind(pin_mode)
                            .fetch_optional(&mut *tx)
                            .await
                    } else {
                        sqlx::query("SELECT cursor,cipher_digest,origin_tag,CASE WHEN $5 THEN envelope END AS envelope,envelope->>'origin_tag' AS wire_origin_tag FROM encrypted_records WHERE vault_id=$1 AND producer_device_id=$2 AND producer_sequence=$3 UNION ALL SELECT cursor,cipher_digest,origin_tag,CASE WHEN $5 THEN envelope END AS envelope,envelope->>'origin_tag' AS wire_origin_tag FROM encrypted_records WHERE vault_id=$1 AND producer_device_id=$2 AND envelope_id=$4 LIMIT 1")
                            .bind(p.vault)
                            .bind(p.device)
                            .bind(e.producer_sequence.0 as i64)
                            .bind(e.envelope_id.0)
                            .bind(pin_mode)
                            .fetch_optional(&mut *tx)
                            .await
                    }
                },
                peppy_apm::Outcome::from_result,
            )
            .await
            .map_err(|error| database_unavailable(&error, "ingest_duplicate_lookup"))?;
            if let Some(row) = existing {
                let stored: Option<Vec<u8>> = row.get("origin_tag");
                let stored_wire_tag = row
                    .get::<Option<String>, _>("wire_origin_tag")
                    .and_then(|tag| STANDARD.decode(tag).ok());
                let stored_protected = stored
                    .as_deref()
                    .is_some_and(|tag| tag.starts_with(peppy_protocol::PUBLISHER_PIN_ORIGIN_PREFIX))
                    || stored_wire_tag
                        .as_deref()
                        .is_some_and(|tag| tag.starts_with(peppy_protocol::PUBLISHER_PIN_ORIGIN_PREFIX));
                if row.get::<Vec<u8>, _>("cipher_digest") == digest
                    && (!(protected || stored_protected)
                        || (protected
                            && stored.as_deref() == e.origin_tag.as_ref().map(|tag| tag.as_slice())
                            && stored_wire_tag.as_deref() == stored.as_deref()
                            && row.get::<serde_json::Value, _>("envelope")
                                == serde_json::to_value(&e).map_err(|_| {
                                    ApiError(StatusCode::UNPROCESSABLE_ENTITY, "invalid_envelope")
                                })?))
                {
                    let c: i64 = row.get("cursor");
                    return Ok((
                        Accepted {
                            cursor: c.to_string(),
                            duplicate: true,
                            origin_duplicate: false,
                        },
                        None,
                    ));
                }
                return Err(ApiError(StatusCode::CONFLICT, "idempotency_conflict"));
            }
            if protected {
                let collision: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM encrypted_records WHERE vault_id=$1 AND envelope_id=$2 AND publisher_pin_marked(origin_tag,envelope))")
                    .bind(p.vault)
                    .bind(e.envelope_id.0)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(|error| database_unavailable(&error, "pin_identity_lookup"))?;
                if collision {
                    return Err(ApiError(StatusCode::CONFLICT, "idempotency_conflict"));
                }
            }
            let indexed_origin_tag = if let Some(origin_tag) = e.origin_tag {
                let existing = sqlx::query("SELECT cursor,producer_device_id FROM encrypted_records WHERE vault_id=$1 AND origin_tag=$2 UNION ALL SELECT original_cursor AS cursor,producer_device_id FROM compacted_records WHERE vault_id=$1 AND origin_tag=$2 LIMIT 1")
                    .bind(p.vault)
                    .bind(origin_tag.to_vec())
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(|error| database_unavailable(&error, "ingest_origin_duplicate_lookup"))?;
                match existing {
                    Some(_) if protected => {
                        return Err(ApiError(StatusCode::CONFLICT, "idempotency_conflict"));
                    }
                    Some(row) if row.get::<Uuid, _>("producer_device_id") != p.device => {
                        tracing::info!(vault_id = %p.vault, "origin tag duplicate");
                        return Ok((
                            Accepted {
                                cursor: row.get::<i64, _>("cursor").to_string(),
                                duplicate: true,
                                origin_duplicate: true,
                            },
                            None,
                        ));
                    }
                    Some(_) => None,
                    None => Some(origin_tag),
                }
            } else {
                None
            };
            let current_epoch = vault_meta.get::<i32, _>("key_epoch") as u32;
            let current_fingerprint: String = vault_meta.get("profile_fingerprint");
            if protected && (current_epoch != e.key_epoch || current_fingerprint != e.profile_fingerprint) {
                return Err(ApiError(StatusCode::CONFLICT, "retired_key_epoch"));
            }
            if protected
                && vault_meta
                    .get::<Option<serde_json::Value>, _>("pin_crypto_suite")
                    .and_then(|suite| suite.as_u64())
                    != Some(u64::from(e.crypto_suite))
            {
                return Err(ApiError(StatusCode::CONFLICT, "key_profile_mismatch"));
            }
            match e.purpose {
                // New carrier commands are only accepted under the active epoch.
                EnvelopePurpose::Command => {
                    if current_epoch != e.key_epoch || current_fingerprint != e.profile_fingerprint {
                        return Err(ApiError(StatusCode::CONFLICT, "retired_key_epoch"));
                    }
                }
                // Events may lag a manual rotation but must name an activated profile.
                EnvelopePurpose::Event => {
                    let known: Option<i32> = sqlx::query_scalar("SELECT 1 FROM vault_key_profiles WHERE vault_id=$1 AND key_epoch=$2 AND profile_fingerprint=$3 AND activated_at IS NOT NULL")
                        .bind(p.vault)
                        .bind(i32::try_from(e.key_epoch).unwrap_or(-1))
                        .bind(&e.profile_fingerprint)
                        .fetch_optional(&mut *tx)
                        .await
                        .map_err(|error| database_unavailable(&error, "ingest_key_profile"))?;
                    if known.is_none() {
                        return Err(ApiError(StatusCode::CONFLICT, "key_epoch_not_active"));
                    }
                }
            }
            if let Some(route) = &e.route {
                let gateway_device_id = match route {
                    peppy_protocol::GatewayRoute::Carrier {
                        gateway_device_id, ..
                    }
                    | peppy_protocol::GatewayRoute::RcsLink { gateway_device_id } => gateway_device_id.0,
                };
                let gateway:Option<i32>=sqlx::query_scalar("SELECT 1 FROM devices d WHERE d.vault_id=$1 AND d.device_id=$2 AND d.revoked_at IS NULL AND (d.role='gateway' OR (d.role='owner' AND EXISTS (SELECT 1 FROM device_capabilities c WHERE c.vault_id=d.vault_id AND c.device_id=d.device_id)))").bind(p.vault).bind(gateway_device_id).fetch_optional(&mut *tx).await.map_err(|error| database_unavailable(&error, "ingest_route_lookup"))?;
                if gateway.is_none() {
                    return Err(ApiError(StatusCode::FORBIDDEN, "gateway_not_authorized"));
                }
            }
            let payload = serde_json::to_value(&e)
                .map_err(|_| ApiError(StatusCode::UNPROCESSABLE_ENTITY, "invalid_envelope"))?;
            let purpose = match e.purpose {
                EnvelopePurpose::Event => "event",
                EnvelopePurpose::Command => "command",
            };
            let c: i64 = peppy_apm::child(
                peppy_apm::Operation::DbQuery,
                async {
                    let c: i64 = sqlx::query_scalar(
                        "UPDATE vaults SET next_cursor=next_cursor+1 WHERE vault_id=$1 RETURNING next_cursor",
                    )
                    .bind(p.vault)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(|error| database_unavailable(&error, "ingest_cursor"))?;
                    sqlx::query("INSERT INTO event_log(vault_id,cursor,envelope_id,producer_device_id,producer_sequence,purpose,command_id,cipher_digest,envelope) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)").bind(p.vault).bind(c).bind(e.envelope_id.0).bind(p.device).bind(e.producer_sequence.0 as i64).bind(purpose).bind(e.command_id.map(|v|v.0)).bind(digest.as_slice()).bind(&payload).execute(&mut *tx).await.map_err(|error| insert_error(error, "ingest_event_insert"))?;
                    sqlx::query("INSERT INTO encrypted_records(vault_id,producer_device_id,envelope_id,cursor,producer_sequence,purpose,command_id,cipher_digest,envelope,origin_tag,wire_flags) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)")
                        .bind(p.vault)
                        .bind(p.device)
                        .bind(e.envelope_id.0)
                        .bind(c)
                        .bind(e.producer_sequence.0 as i64)
                        .bind(purpose)
                        .bind(e.command_id.map(|v| v.0))
                        .bind(digest.as_slice())
                        .bind(&payload)
                        .bind(indexed_origin_tag.map(|tag| tag.to_vec()))
                        .bind(wire_flags)
                        .execute(&mut *tx)
                        .await
                        .map_err(|error| insert_error(error, "ingest_record_insert"))?;
                    // Compaction is opaque bookkeeping only. The envelope digest intentionally
                    // excludes it so a retry against an older server remains idempotent; the
                    // first accepted arrival is consequently authoritative for this metadata.
                    if let Some(compaction) = &e.compaction {
                        sqlx::query("INSERT INTO record_compaction(vault_id,cursor,compaction_key,terminal) VALUES($1,$2,$3,$4)")
                            .bind(p.vault)
                            .bind(c)
                            .bind(&compaction.key)
                            .bind(compaction.terminal)
                            .execute(&mut *tx)
                            .await
                            .map_err(|error| insert_error(error, "ingest_compaction_insert"))?;
                        if !compaction.supersedes.is_empty() {
                            let target_devices: Vec<_> = compaction
                                .supersedes
                                .iter()
                                .map(|reference| reference.producer_device_id.0)
                                .collect();
                            let target_sequences: Vec<_> = compaction
                                .supersedes
                                .iter()
                                .map(|reference| reference.producer_sequence.0 as i64)
                                .collect();
                            sqlx::query("INSERT INTO record_supersessions(vault_id,by_cursor,target_producer_device_id,target_producer_sequence) SELECT $1,$2,target_device,target_sequence FROM UNNEST($3::uuid[],$4::bigint[]) AS targets(target_device,target_sequence)")
                                .bind(p.vault)
                                .bind(c)
                                .bind(target_devices)
                                .bind(target_sequences)
                                .execute(&mut *tx)
                                .await
                                .map_err(|error| insert_error(error, "ingest_supersession_insert"))?;
                        }
                    }
                    if let Some(id) = e.command_id {
                        let gateway = match e.route.as_ref().expect("validated route") {
                            peppy_protocol::GatewayRoute::Carrier {
                                gateway_device_id, ..
                            }
                            | peppy_protocol::GatewayRoute::RcsLink { gateway_device_id } => gateway_device_id.0,
                        };
                        sqlx::query("INSERT INTO commands(vault_id,producer_device_id,command_id,gateway_device_id,cipher_digest,cursor) VALUES($1,$2,$3,$4,$5,$6)").bind(p.vault).bind(p.device).bind(id.0).bind(gateway).bind(digest.as_slice()).bind(c).execute(&mut *tx).await.map_err(|error| insert_error(error, "ingest_command_insert"))?;
                    }
                    // A lightweight reference only; the envelope stays in the log/records.
                    sqlx::query("INSERT INTO outbox_jobs(vault_id,cursor,kind) VALUES($1,$2,'sync')")
                        .bind(p.vault)
                        .bind(c)
                        .execute(&mut *tx)
                        .await
                        .map_err(|error| database_unavailable(&error, "ingest_outbox_insert"))?;
                    // Wake routes are device-scoped and coalesced; ciphertext remains opaque and
                    // no event type (including contacts) is inspected here.
                    sqlx::query("INSERT INTO device_wake_jobs(vault_id,device_id,cursor,job_id,opaque_nonce) SELECT r.vault_id,r.device_id,$2,gen_random_uuid(),encode(uuid_send(gen_random_uuid()) || uuid_send(gen_random_uuid()),'base64') FROM device_wake_routes r JOIN devices d ON d.vault_id=r.vault_id AND d.device_id=r.device_id WHERE r.vault_id=$1 AND r.revoked_at IS NULL AND d.revoked_at IS NULL AND r.device_id<>$3 ON CONFLICT(vault_id,device_id) DO UPDATE SET cursor=GREATEST(device_wake_jobs.cursor,EXCLUDED.cursor),job_id=CASE WHEN device_wake_jobs.cursor < EXCLUDED.cursor THEN EXCLUDED.job_id ELSE device_wake_jobs.job_id END,opaque_nonce=CASE WHEN device_wake_jobs.cursor < EXCLUDED.cursor THEN EXCLUDED.opaque_nonce ELSE device_wake_jobs.opaque_nonce END,attempts=CASE WHEN device_wake_jobs.cursor < EXCLUDED.cursor THEN 0 ELSE device_wake_jobs.attempts END,lease_token=CASE WHEN device_wake_jobs.cursor < EXCLUDED.cursor THEN NULL ELSE device_wake_jobs.lease_token END,lease_until=CASE WHEN device_wake_jobs.cursor < EXCLUDED.cursor THEN NULL ELSE device_wake_jobs.lease_until END,available_at=CASE WHEN device_wake_jobs.cursor < EXCLUDED.cursor THEN now() WHEN device_wake_jobs.lease_until IS NULL OR device_wake_jobs.lease_until <= now() THEN LEAST(device_wake_jobs.available_at,now()) ELSE device_wake_jobs.available_at END")
                        .bind(p.vault).bind(c).bind(p.device).execute(&mut *tx).await.map_err(|error| database_unavailable(&error, "ingest_wake_enqueue"))?;
                    Ok::<_, ApiError>(c)
                },
                peppy_apm::Outcome::from_result,
            )
            .await?;
            peppy_apm::child(
                peppy_apm::Operation::DbQuery,
                tx.commit(),
                peppy_apm::Outcome::from_result,
            )
            .await
            .map_err(|error| database_unavailable(&error, "ingest_commit"))?;
            Ok::<_, ApiError>((
                Accepted {
                    cursor: c.to_string(),
                    duplicate: false,
                    origin_duplicate: false,
                },
                Some(c),
            ))
        },
        peppy_apm::Outcome::from_result,
    )
    .await?;
    if let Some(c) = committed_cursor {
        // Immediate latency hint; the outbox drainer republishes and sockets rescan.
        let _ = s.committed.send((p.vault, c));
    }
    Ok(Json(accepted))
}

/// The relay endpoint is an operator-fixed origin. This worker sends only the
/// route credential and opaque identifiers; it never handles provider or route
/// management credentials and it is entirely disabled when no relay is set.
pub(in crate::api) const WAKE_BATCH_SIZE: i64 = 16;
pub(in crate::api) const WAKE_LEASE_SECONDS: i64 = 30;
pub(in crate::api) const WAKE_MAX_ATTEMPTS: i32 = 8;
pub(in crate::api) const WAKE_MAX_AGE_HOURS: i64 = 24;

#[derive(Deserialize)]
pub(in crate::api) struct Receipt {
    pub(in crate::api) receipt: Value,
}
pub(in crate::api) async fn receipt(
    State(s): State<ApiState>,
    h: HeaderMap,
    Path(command_id): Path<Uuid>,
    Json(x): Json<Receipt>,
) -> ApiResult<StatusCode> {
    // Reporting an already-authorized command's outcome is sync bookkeeping,
    // not permission to send a new command. Keep it available in read-only mode.
    let p = authenticated(&s, &h, Operation::Sync).await?;
    if p.role != "owner" && p.role != "gateway" {
        return Err(ApiError(StatusCode::FORBIDDEN, "gateway_required"));
    }
    let mut tx = scope::begin(&s.db, p.vault)
        .await
        .map_err(|error| database_unavailable(&error, "receipt_begin"))?;
    let ok: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM commands WHERE vault_id=$1 AND command_id=$2 AND gateway_device_id=$3",
    )
    .bind(p.vault)
    .bind(command_id)
    .bind(p.device)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|error| database_unavailable(&error, "api_query"))?;
    if ok.is_none() {
        return Err(ApiError(StatusCode::FORBIDDEN, "receipt_not_targeted"));
    }
    sqlx::query("INSERT INTO command_receipts(vault_id,command_id,gateway_device_id,receipt) VALUES($1,$2,$3,$4) ON CONFLICT(vault_id,command_id,gateway_device_id) DO UPDATE SET receipt=EXCLUDED.receipt,created_at=now()").bind(p.vault).bind(command_id).bind(p.device).bind(x.receipt).execute(&mut *tx).await.map_err(|error| database_unavailable(&error, "api_query"))?;
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "receipt_commit"))?;
    Ok(StatusCode::NO_CONTENT)
}

pub(in crate::api) const LIVE_TICKET_SESSION_LIMIT: i64 = 6;
pub(in crate::api) const LIVE_TICKET_LIFETIME_REFUSED: &str = "live_ticket_lifetime_refused";
