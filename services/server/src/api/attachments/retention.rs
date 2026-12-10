//! Reference registration, retention uses and release authority.

use super::*;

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

pub(in crate::api) async fn device_attachment_storage_status(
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

pub(super) fn retention_class_name(class: AttachmentRetentionClass) -> &'static str {
    match class {
        AttachmentRetentionClass::Protected => "protected",
        AttachmentRetentionClass::MessageMedia => "message_media",
    }
}

pub(super) async fn removal_error(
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
pub(super) struct RetentionVictims {
    pub(super) count: usize,
    pub(super) bytes: i64,
}

/// Tombstones just enough safe oldest message-media objects to satisfy an
/// admission. The caller holds the vault row lock and has already established
/// that hosted policy permits cleanup. This function performs no storage I/O.
pub(super) async fn mark_retention_victims(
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
pub(in crate::api) async fn register_retention_use(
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
pub(in crate::api) async fn set_retention_capability(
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

pub(in crate::api) async fn release_retention_use(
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

#[derive(Deserialize)]
pub(in crate::api) struct RegisterAttachmentReferences {
    references: Vec<AttachmentReference>,
}

#[derive(Deserialize, Clone)]
pub(in crate::api) struct AttachmentReference {
    producer_device_id: String,
    producer_sequence: String,
}

/// Register the caller's own records that reference a reference-tracked
/// attachment. Native hosts call this before publishing envelopes that embed
/// the attachment in their ciphertext; the record need not be ingested yet.
/// Only a live attachment accepts registrations: once released, the attachment
/// is gone and late registrations are rejected rather than resurrecting it.
/// Idempotent: duplicate registrations are accepted.
pub(in crate::api) async fn register_attachment_references(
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
pub(in crate::api) struct ReleaseAttachment {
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
pub(in crate::api) async fn release_attachment(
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
