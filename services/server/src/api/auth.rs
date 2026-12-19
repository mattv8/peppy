//! Principal authentication, revalidation, and profile checks.

use super::*;

#[derive(Clone)]
pub(in crate::api) struct Principal {
    pub(in crate::api) vault: Uuid,
    pub(in crate::api) device: Uuid,
    pub(in crate::api) role: String,
    pub(in crate::api) token_digest: Vec<u8>,
}

pub(in crate::api) fn access_principal(principal: &Principal) -> AccessPrincipal {
    AccessPrincipal {
        vault_id: principal.vault,
        device_id: principal.device,
        role: principal.role.clone(),
    }
}

pub(in crate::api) async fn authorize(
    s: &ApiState,
    principal: &Principal,
    operation: Operation,
) -> ApiResult<()> {
    if s.policy
        .authorize(access_principal(principal), operation)
        .await
    {
        Ok(())
    } else {
        Err(ApiError(StatusCode::FORBIDDEN, "operation_not_permitted"))
    }
}

pub(in crate::api) async fn attachment_quota(s: &ApiState, principal: &Principal) -> Option<i64> {
    s.policy
        .attachment_quota_bytes(access_principal(principal))
        .await
}

pub(in crate::api) async fn authorize_resolved(
    s: &ApiState,
    vault: Uuid,
    device: Uuid,
    operation: Operation,
) -> ApiResult<()> {
    if s.policy
        .authorize(
            AccessPrincipal {
                vault_id: vault,
                device_id: device,
                role: "public".into(),
            },
            operation,
        )
        .await
    {
        Ok(())
    } else {
        Err(ApiError(StatusCode::FORBIDDEN, "operation_not_permitted"))
    }
}

pub(in crate::api) async fn authenticated(
    s: &ApiState,
    headers: &HeaderMap,
    operation: Operation,
) -> ApiResult<Principal> {
    let principal = authenticated_without_presence(s, headers, operation).await?;
    touch_authenticated_presence(s, &principal).await;
    Ok(principal)
}

pub(in crate::api) async fn authenticated_without_presence(
    s: &ApiState,
    headers: &HeaderMap,
    operation: Operation,
) -> ApiResult<Principal> {
    let principal = auth_with_mode(s, headers).await?;
    authorize(s, &principal, operation).await?;
    Ok(principal)
}

pub(in crate::api) async fn touch_authenticated_presence(s: &ApiState, principal: &Principal) {
    if reserve_presence_touch(&s.presence_touches, principal.vault, principal.device) {
        crate::presence::touch_best_effort(&s.db, principal.vault, principal.device).await;
    }
}

pub(in crate::api) const PRESENCE_TOUCH_CACHE_LIMIT: usize = 1_024;
pub(in crate::api) const PRESENCE_TOUCH_CACHE_TTL: Duration = Duration::from_secs(60);

pub(in crate::api) fn reserve_presence_touch(
    touches: &std::sync::Mutex<HashMap<(Uuid, Uuid), std::time::Instant>>,
    vault_id: Uuid,
    device_id: Uuid,
) -> bool {
    let now = std::time::Instant::now();
    let mut touches = touches.lock().expect("presence touch cache lock poisoned");
    if touches.get(&(vault_id, device_id)).is_some_and(|seen| {
        now.duration_since(*seen) < Duration::from_secs(crate::presence::TOUCH_SECONDS as u64)
    }) {
        return false;
    }
    touches.retain(|_, seen| now.duration_since(*seen) <= PRESENCE_TOUCH_CACHE_TTL);
    if touches.len() >= PRESENCE_TOUCH_CACHE_LIMIT {
        touches.clear();
    }
    touches.insert((vault_id, device_id), now);
    true
}
pub(in crate::api) async fn auth_direct(db: &PgPool, headers: &HeaderMap) -> ApiResult<Principal> {
    let bearer = headers
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or(ApiError(StatusCode::UNAUTHORIZED, "missing_bearer"))?;
    if bearer.len() != TOKEN_BYTES_HEX || !bearer.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ApiError(StatusCode::UNAUTHORIZED, "invalid_bearer"));
    }
    let digest = Sha256::digest(bearer.as_bytes());
    let row = sqlx::query("SELECT c.vault_id,c.device_id,d.role,c.token_digest FROM device_credentials c JOIN devices d ON d.vault_id=c.vault_id AND d.device_id=c.device_id WHERE c.token_digest=$1 AND c.revoked_at IS NULL AND d.revoked_at IS NULL")
        .bind(digest.as_slice()).fetch_optional(db).await.map_err(|error| database_unavailable(&error, "api_query"))?.ok_or(ApiError(StatusCode::UNAUTHORIZED,"invalid_bearer"))?;
    Ok(Principal {
        vault: row.get("vault_id"),
        device: row.get("device_id"),
        role: row.get("role"),
        token_digest: row.get("token_digest"),
    })
}

pub(in crate::api) async fn auth_with_mode(
    s: &ApiState,
    headers: &HeaderMap,
) -> ApiResult<Principal> {
    let bearer = headers
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or(ApiError(StatusCode::UNAUTHORIZED, "missing_bearer"))?;
    if !s.rls_enforced {
        return auth_direct(&s.db, headers).await;
    }
    if bearer.len() != TOKEN_BYTES_HEX || !bearer.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ApiError(StatusCode::UNAUTHORIZED, "invalid_bearer"));
    }
    let digest = Sha256::digest(bearer.as_bytes());
    let resolver = if s.row_security {
        "peppy.resolve_device_credential"
    } else {
        "community_resolve_device_credential"
    };
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT vault_id,device_id,role,token_digest FROM {resolver}($1)"
    )))
    .bind(digest.as_slice())
    .fetch_optional(&s.db)
    .await
    .map_err(|error| database_unavailable(&error, "credential_resolve"))?
    .ok_or(ApiError(StatusCode::UNAUTHORIZED, "invalid_bearer"))?;
    Ok(Principal {
        vault: row.get("vault_id"),
        device: row.get("device_id"),
        role: row.get("role"),
        token_digest: row.get("token_digest"),
    })
}

/// Re-check the exact bearer credential after serializing on the vault row.
/// The initial HTTP authentication can otherwise become stale while waiting for
/// a concurrent revocation/delete transaction to release that lock.
pub(in crate::api) async fn revalidate_principal(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    principal: &Principal,
) -> ApiResult<String> {
    sqlx::query_scalar("SELECT d.role FROM device_credentials c JOIN devices d ON d.vault_id=c.vault_id AND d.device_id=c.device_id WHERE c.token_digest=$1 AND c.vault_id=$2 AND c.device_id=$3 AND c.revoked_at IS NULL AND d.revoked_at IS NULL")
        .bind(&principal.token_digest)
        .bind(principal.vault)
        .bind(principal.device)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|error| database_unavailable(&error, "principal_revalidate"))?
        .ok_or(ApiError(StatusCode::UNAUTHORIZED, "invalid_bearer"))
}
pub(in crate::api) fn owner(p: &Principal) -> ApiResult<()> {
    if p.role == "owner" {
        Ok(())
    } else {
        Err(ApiError(StatusCode::FORBIDDEN, "owner_required"))
    }
}
pub(in crate::api) fn credential_token() -> String {
    (0..3)
        .map(|_| Uuid::new_v4().simple().to_string())
        .collect()
}
pub(in crate::api) fn profile_ok(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub(in crate::api) fn validate_profile(
    profile: &Value,
    fingerprint: &str,
    epoch: u32,
) -> Result<Uuid, &'static str> {
    if !profile_ok(fingerprint) || epoch == 0 {
        return Err("invalid profile fingerprint or epoch");
    }
    let object = profile
        .as_object()
        .ok_or("public key profile must be an object")?;
    if object.get("crypto_suite").and_then(Value::as_u64) != Some(1) {
        return Err("unsupported crypto suite");
    }
    if object.get("key_epoch").and_then(Value::as_u64) != Some(epoch.into()) {
        return Err("profile epoch mismatch");
    }
    let vault: Uuid = object
        .get("vault_id")
        .and_then(Value::as_str)
        .ok_or("profile vault id missing")?
        .parse()
        .map_err(|_| "invalid profile vault id")?;
    let salt = object
        .get("salt")
        .and_then(Value::as_array)
        .ok_or("profile salt missing")?;
    if salt.len() != 16 || salt.iter().any(|v| v.as_u64().is_none_or(|b| b > 255)) {
        return Err("invalid profile salt");
    }
    let mut digest = Sha256::new();
    digest.update(b"peppy-key-profile-v1\0");
    digest.update(1u16.to_be_bytes());
    for byte in salt {
        digest.update([byte.as_u64().expect("validated") as u8]);
    }
    digest.update(vault.as_bytes());
    digest.update(epoch.to_be_bytes());
    if hex::encode(digest.finalize()) != fingerprint {
        return Err("profile fingerprint mismatch");
    }
    Ok(vault)
}
