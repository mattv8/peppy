//! Attachment reservation, upload, finalize and private download handlers.

use super::*;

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

pub(super) fn upload_slot(state: &ApiState) -> ApiResult<tokio::sync::OwnedSemaphorePermit> {
    state
        .upload_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS, "too_many_uploads"))
}

/// Creates and verifies a private process-scoped spool directory once.
pub(super) fn spool_dir() -> std::io::Result<PathBuf> {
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
pub(super) struct Spool {
    pub(super) path: PathBuf,
    file: Option<tokio::fs::File>,
}

impl Spool {
    pub(super) async fn create() -> ApiResult<Self> {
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
    pub(super) async fn fill(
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

pub(in crate::api) async fn reserve_attachment(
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

pub(in crate::api) async fn upload_attachment(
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
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT declared_bytes,declared_sha256 FROM upload_reservations WHERE {OPEN_RESERVATION}"
    )))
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
    let previous = sqlx::query(sqlx::AssertSqlSafe(format!("SELECT object_key,declared_bytes,declared_sha256,uploaded_at IS NOT NULL AS uploaded FROM upload_reservations WHERE {OPEN_RESERVATION} FOR UPDATE")))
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

pub(in crate::api) async fn finalize_attachment(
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

pub(in crate::api) async fn download_attachment(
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
pub(super) enum ByteRange {
    Full,
    Partial { start: u64, end: u64 },
    Invalid,
}

pub(super) fn parse_range_headers(headers: &HeaderMap, total: i64) -> ByteRange {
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

pub(super) fn parse_single_range(value: &str, total: i64) -> ByteRange {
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
