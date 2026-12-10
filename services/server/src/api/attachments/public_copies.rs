//! Published attachment copies, public download, revocation and expiry.

use super::*;

fn public_token() -> String {
    let mut bytes = [0u8; 32];
    bytes[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    bytes[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    URL_SAFE_NO_PAD.encode(bytes)
}

pub(super) fn safe_public_name(name: &str) -> Option<String> {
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

pub(super) fn image_media_type(bytes: &[u8]) -> Option<&'static str> {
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

pub(in crate::api) async fn create_public_copy(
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

pub(in crate::api) async fn revoke_public_copy(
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

pub(in crate::api) async fn download_public_copy(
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

/// Retires expired public copies and queues their objects in one statement.
pub(in crate::api) async fn retire_expired_public_copies(
    db: &PgPool,
    limit: i64,
) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query("WITH retired AS (UPDATE public_attachment_copies SET retired_at=now() WHERE ctid IN (SELECT ctid FROM public_attachment_copies WHERE retired_at IS NULL AND expires_at <= now() ORDER BY expires_at LIMIT $1 FOR UPDATE SKIP LOCKED) RETURNING object_key,vault_id) INSERT INTO storage_deletions(object_key,vault_id,reason) SELECT object_key,vault_id,'public_copy' FROM retired ON CONFLICT (object_key) DO UPDATE SET not_before=now()")
        .bind(limit)
        .execute(db)
        .await?
        .rows_affected())
}
