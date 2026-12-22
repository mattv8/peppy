//! Device and vault lifecycle: owner bootstrap, rename, revoke, and delete.

use super::*;

pub(in crate::api) enum RevocationSource {
    Device,
    Instance,
}

pub(in crate::api) async fn revoke_device_transaction(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    vault_id: Uuid,
    device_id: Uuid,
    has_worker: bool,
    source: RevocationSource,
) -> ApiResult<()> {
    let (lookup_sql, lookup, owner_count, device, mcp_device, credential, fence, wake) =
        match source {
            RevocationSource::Instance => (
                "SELECT role, revoked_at IS NULL active FROM devices WHERE vault_id=$1 AND device_id=$2 FOR UPDATE",
                "instance_revoke_lookup",
                "instance_revoke_owner_count",
                "instance_revoke_device",
                "instance_revoke_mcp_device",
                "instance_revoke_credential",
                "instance_revoke_fence",
                "instance_revoke_wake_effects",
            ),
            RevocationSource::Device => (
                "SELECT role,revoked_at IS NULL active FROM devices WHERE vault_id=$1 AND device_id=$2 FOR UPDATE",
                "revoke_target_lookup",
                "revoke_owner_count",
                "revoke_device",
                "revoke_mcp_device",
                "revoke_credential",
                "revoke_fence",
                "revoke_wake_effects",
            ),
        };
    let target = sqlx::query(lookup_sql)
        .bind(vault_id)
        .bind(device_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|error| database_unavailable(&error, lookup))?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "device_not_found"))?;
    if !target.get::<bool, _>("active") {
        return Err(ApiError(StatusCode::CONFLICT, "device_already_revoked"));
    }
    if target.get::<String, _>("role") == "owner" {
        let owners: i64 = sqlx::query_scalar("SELECT count(*) FROM devices WHERE vault_id=$1 AND role='owner' AND revoked_at IS NULL")
            .bind(vault_id).fetch_one(&mut **tx).await.map_err(|error| database_unavailable(&error, owner_count))?;
        if owners <= 1 {
            return Err(ApiError(StatusCode::CONFLICT, "last_active_owner"));
        }
    }
    sqlx::query("DELETE FROM device_cursors WHERE vault_id=$1 AND device_id=$2")
        .bind(vault_id)
        .bind(device_id)
        .execute(&mut **tx)
        .await
        .map_err(|error| database_unavailable(&error, "revoke_device_cursor"))?;
    sqlx::query("UPDATE devices SET revoked_at=now() WHERE vault_id=$1 AND device_id=$2")
        .bind(vault_id)
        .bind(device_id)
        .execute(&mut **tx)
        .await
        .map_err(|error| database_unavailable(&error, device))?;
    revoke_mcp_device(tx, vault_id, device_id, has_worker)
        .await
        .map_err(|error| database_unavailable(&error, mcp_device))?;
    revoke_connector_device(tx, vault_id, device_id)
        .await
        .map_err(|error| database_unavailable(&error, "revoke_connector_device"))?;
    sqlx::query(
        "UPDATE device_credentials SET revoked_at=now() WHERE vault_id=$1 AND device_id=$2",
    )
    .bind(vault_id)
    .bind(device_id)
    .execute(&mut **tx)
    .await
    .map_err(|error| database_unavailable(&error, credential))?;
    fence_revoked_device_work(tx, vault_id, device_id)
        .await
        .map_err(|error| database_unavailable(&error, fence))?;
    revoke_wake_effects(tx, vault_id, device_id)
        .await
        .map_err(|error| database_unavailable(&error, wake))?;
    Ok(())
}

pub(in crate::api) async fn revoke_wake_effects(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    vault_id: Uuid,
    device_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE device_wake_routes SET revoked_at=now() WHERE vault_id=$1 AND device_id=$2 AND revoked_at IS NULL")
        .bind(vault_id)
        .bind(device_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM device_wake_jobs WHERE vault_id=$1 AND device_id=$2")
        .bind(vault_id)
        .bind(device_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub(in crate::api) async fn fence_revoked_device_work(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    vault_id: Uuid,
    device_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE phone_invitations SET state='denied' WHERE vault_id=$1 AND owner_device_id=$2 AND state IN ('waiting','claimed','approved','confirmed')")
        .bind(vault_id).bind(device_id).execute(&mut **tx).await?;
    sqlx::query("UPDATE computer_enrollments SET state='cancelled' WHERE vault_id=$1 AND owner_device_id=$2 AND state IN ('waiting','approved')")
        .bind(vault_id).bind(device_id).execute(&mut **tx).await?;
    sqlx::query("WITH fenced AS (DELETE FROM upload_reservations WHERE vault_id=$1 AND device_id=$2 AND finalized_at IS NULL RETURNING object_key,uploaded_at) INSERT INTO storage_deletions(object_key,vault_id,reason) SELECT object_key,$1,'upload_attempt' FROM fenced WHERE uploaded_at IS NOT NULL ON CONFLICT(object_key) DO UPDATE SET not_before=now()")
        .bind(vault_id).bind(device_id).execute(&mut **tx).await?;
    Ok(())
}

#[derive(Serialize)]
pub struct Credential {
    pub device_token: String,
    pub vault_id: Uuid,
    pub device_id: Uuid,
    pub role: String,
}

/// Test fixture helper for creating an owner with nonsecret crypto metadata.
/// The server never receives or derives a passphrase.
pub async fn create_owner(
    db: &PgPool,
    public_key_profile: Value,
    check_header: Vec<u8>,
    profile_fingerprint: String,
    key_epoch: u32,
) -> Result<Credential, String> {
    let vault = validate_profile(&public_key_profile, &profile_fingerprint, key_epoch)
        .map_err(str::to_owned)?;
    let device = Uuid::new_v4();
    let t = credential_token();
    let mut tx = scope::begin(db, vault).await.map_err(|e| e.to_string())?;
    bootstrap_owner(
        &mut tx,
        OwnerBootstrap {
            vault_id: vault,
            device_id: device,
            public_key_profile,
            encrypted_vault_check_header: check_header,
            profile_fingerprint: profile_fingerprint.clone(),
            key_epoch,
            credential_digest: Sha256::digest(t.as_bytes()).into(),
        },
    )
    .await?;
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(Credential {
        device_token: t,
        vault_id: vault,
        device_id: device,
        role: "owner".into(),
    })
}

#[derive(Serialize)]
pub(in crate::api) struct VaultResponse {
    pub(in crate::api) vault_id: Uuid,
    pub(in crate::api) public_key_profile: Value,
    pub(in crate::api) encrypted_vault_check_header: String,
    pub(in crate::api) key_epoch: u32,
    pub(in crate::api) profile_fingerprint: String,
    pub(in crate::api) device_id: Uuid,
    pub(in crate::api) role: String,
    pub(in crate::api) owner_only_events: bool,
    pub(in crate::api) owner_promotion: bool,
}
pub(in crate::api) async fn vault_header(
    State(s): State<ApiState>,
    h: HeaderMap,
) -> ApiResult<Json<VaultResponse>> {
    let p = authenticated(&s, &h, Operation::Read).await?;
    let mut tx = scope::begin(&s.db, p.vault)
        .await
        .map_err(|error| database_unavailable(&error, "vault_header_begin"))?;
    // Encoded here: PostgreSQL's encode(...,'base64') inserts a newline every 76 characters.
    let r=sqlx::query("SELECT vault_id,public_key_profile,encrypted_vault_check_header,key_epoch,profile_fingerprint FROM vaults WHERE vault_id=$1").bind(p.vault).fetch_one(&mut *tx).await.map_err(|error| database_unavailable(&error, "vault_header"))?;
    let owner_promotion = if s.instance_origin.is_some() {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM vault_admission_keys WHERE vault_id=$1 AND key_epoch=$2 AND profile_fingerprint=$3)")
            .bind(p.vault)
            .bind(r.get::<i32, _>("key_epoch"))
            .bind(r.get::<String, _>("profile_fingerprint"))
            .fetch_one(&mut *tx)
            .await
            .map_err(|error| database_unavailable(&error, "vault_header_admission_key"))?
    } else {
        false
    };
    Ok(Json(VaultResponse {
        vault_id: r.get("vault_id"),
        public_key_profile: r.get("public_key_profile"),
        encrypted_vault_check_header: STANDARD
            .encode(r.get::<Vec<u8>, _>("encrypted_vault_check_header")),
        key_epoch: r.get::<i32, _>("key_epoch") as u32,
        profile_fingerprint: r.get("profile_fingerprint"),
        device_id: p.device,
        role: p.role,
        owner_only_events: true,
        owner_promotion,
    }))
}

pub(in crate::api) const SETUP_WINDOW: Duration = Duration::from_secs(60 * 60);

pub(in crate::api) fn fresh_claim_is_authorized(
    policy: crate::instance::ClaimPolicy,
    started: std::time::Instant,
    now: std::time::Instant,
    token: &str,
) -> bool {
    match policy {
        crate::instance::ClaimPolicy::Open => now.duration_since(started) < SETUP_WINDOW,
        _ => policy.authorizes(token),
    }
}

pub(in crate::api) fn claim_policy_error(
    policy: crate::instance::ClaimPolicy,
    token: &str,
) -> ApiError {
    match policy {
        crate::instance::ClaimPolicy::Open => {
            ApiError(StatusCode::FORBIDDEN, "setup_window_closed")
        }
        crate::instance::ClaimPolicy::Disabled => {
            ApiError(StatusCode::CONFLICT, "instance_already_claimed")
        }
        _ if !policy.authorizes(token) => ApiError(StatusCode::UNAUTHORIZED, "invalid_setup_token"),
        _ => ApiError(StatusCode::FORBIDDEN, "setup_window_closed"),
    }
}

pub(in crate::api) async fn instance_account_admission(
    state: &ApiState,
    peer: Option<IpAddr>,
    operation: admission::AdmissionOperation,
    code: &'static str,
) -> ApiResult<()> {
    let mut admissions = state.instance_account_admissions.lock().await;
    let source = admission::source_digest(operation.as_str().as_bytes(), peer);
    if !admissions.admit(source) {
        return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, code));
    }
    drop(admissions);
    admission::admit_durably(&state.db, operation, source)
        .await
        .map_err(|error| match error {
            admission::AdmissionError::Limited => ApiError(StatusCode::TOO_MANY_REQUESTS, code),
            admission::AdmissionError::Database(error) => {
                database_unavailable(&error, "instance_admission")
            }
        })
}

/// Validated, caller-selected material for an atomic owner bootstrap. Hosted
/// provisioning supplies a client-held credential digest and keeps its grant
/// consumption and account link in the same transaction. This function never
/// commits the transaction and never receives the replayable credential.
pub struct OwnerBootstrap {
    pub vault_id: Uuid,
    pub device_id: Uuid,
    pub public_key_profile: Value,
    pub encrypted_vault_check_header: Vec<u8>,
    pub profile_fingerprint: String,
    pub key_epoch: u32,
    pub credential_digest: [u8; 32],
}

pub async fn bootstrap_owner(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    bootstrap: OwnerBootstrap,
) -> Result<(), String> {
    let profile_vault = validate_profile(
        &bootstrap.public_key_profile,
        &bootstrap.profile_fingerprint,
        bootstrap.key_epoch,
    )
    .map_err(str::to_owned)?;
    if profile_vault != bootstrap.vault_id || bootstrap.device_id.is_nil() {
        return Err("bootstrap vault or device id is invalid".into());
    }
    if bootstrap.encrypted_vault_check_header.is_empty()
        || bootstrap.encrypted_vault_check_header.len() > 1_048_576
    {
        return Err("invalid encrypted vault check header".into());
    }
    scope::set(tx, bootstrap.vault_id)
        .await
        .map_err(|error| error.to_string())?;
    sqlx::query("INSERT INTO vaults(vault_id,public_key_profile,encrypted_vault_check_header,key_epoch,profile_fingerprint) VALUES($1,$2,$3,$4,$5)")
        .bind(bootstrap.vault_id).bind(&bootstrap.public_key_profile).bind(&bootstrap.encrypted_vault_check_header).bind(bootstrap.key_epoch as i32).bind(&bootstrap.profile_fingerprint).execute(&mut **tx).await.map_err(|e|e.to_string())?;
    sqlx::query("INSERT INTO vault_key_profiles(vault_id,key_epoch,public_key_profile,encrypted_vault_check_header,profile_fingerprint,created_by_device_id,activated_at) SELECT vault_id,key_epoch,public_key_profile,encrypted_vault_check_header,profile_fingerprint,$2,now() FROM vaults WHERE vault_id=$1")
        .bind(bootstrap.vault_id).bind(bootstrap.device_id).execute(&mut **tx).await.map_err(|e|e.to_string())?;
    sqlx::query("INSERT INTO devices(vault_id,device_id,role,public_key,profile_fingerprint,key_epoch) VALUES($1,$2,'owner',$3,$4,$5)")
        .bind(bootstrap.vault_id).bind(bootstrap.device_id).bind(&bootstrap.public_key_profile).bind(&bootstrap.profile_fingerprint).bind(bootstrap.key_epoch as i32).execute(&mut **tx).await.map_err(|e|e.to_string())?;
    sqlx::query("INSERT INTO device_credentials(token_digest,vault_id,device_id) VALUES($1,$2,$3)")
        .bind(bootstrap.credential_digest.as_slice())
        .bind(bootstrap.vault_id)
        .bind(bootstrap.device_id)
        .execute(&mut **tx)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}
pub(in crate::api) fn normalize_device_name(name: &str) -> ApiResult<String> {
    let name = name.trim();
    crate::enrollment::validate_device_name(name)
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "invalid_device_name"))?;
    Ok(name.to_owned())
}

pub(in crate::api) async fn rename_device(
    State(s): State<ApiState>,
    h: HeaderMap,
    Path(device_id): Path<Uuid>,
    Json(request): Json<DeviceRenameRequest>,
) -> ApiResult<StatusCode> {
    let p = authenticated(&s, &h, Operation::Revoke).await?;
    let name = normalize_device_name(&request.name)?;
    let mut tx = scope::begin(&s.db, p.vault)
        .await
        .map_err(|error| database_unavailable(&error, "rename_begin"))?;
    sqlx::query("SELECT 1 FROM vaults WHERE vault_id=$1 FOR UPDATE")
        .bind(p.vault)
        .execute(&mut *tx)
        .await
        .map_err(|error| database_unavailable(&error, "rename_vault_lock"))?;
    revalidate_principal(&mut tx, &p).await?;
    withdraw_legacy_retention_mutation(&mut tx, &h, p.vault, p.device).await?;
    let active: bool = sqlx::query_scalar(
        "SELECT revoked_at IS NULL FROM devices WHERE vault_id=$1 AND device_id=$2 FOR UPDATE",
    )
    .bind(p.vault)
    .bind(device_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|error| database_unavailable(&error, "rename_target_lookup"))?
    .ok_or(ApiError(StatusCode::NOT_FOUND, "device_not_found"))?;
    if !active {
        return Err(ApiError(StatusCode::CONFLICT, "device_already_revoked"));
    }
    sqlx::query("UPDATE devices SET name=$3 WHERE vault_id=$1 AND device_id=$2")
        .bind(p.vault)
        .bind(device_id)
        .bind(name)
        .execute(&mut *tx)
        .await
        .map_err(|error| database_unavailable(&error, "rename_device"))?;
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "rename_commit"))?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod device_name_tests {
    use super::normalize_device_name;

    #[test]
    fn normalizes_and_validates_device_names() {
        assert_eq!(normalize_device_name("  Phone  ").unwrap(), "Phone");
        assert!(normalize_device_name(&"é".repeat(64)).is_ok());
        for invalid in ["", "  ", "a\nb", &"a".repeat(129)] {
            let error = normalize_device_name(invalid).unwrap_err();
            assert_eq!(error.0, axum::http::StatusCode::BAD_REQUEST);
            assert_eq!(error.1, "invalid_device_name");
        }
    }
}

pub(in crate::api) async fn revoke_device(
    State(s): State<ApiState>,
    h: HeaderMap,
    Path(device_id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    let p = authenticated(&s, &h, Operation::Revoke).await?;
    if device_id != p.device {
        owner(&p)?;
    }
    let mut tx = scope::begin(&s.db, p.vault)
        .await
        .map_err(|error| database_unavailable(&error, "revoke_begin"))?;
    // Serialize every roster change on the vault row.
    sqlx::query("SELECT 1 FROM vaults WHERE vault_id=$1 FOR UPDATE")
        .bind(p.vault)
        .execute(&mut *tx)
        .await
        .map_err(|error| database_unavailable(&error, "revoke_vault_lock"))?;
    let caller_role = revalidate_principal(&mut tx, &p).await?;
    withdraw_legacy_retention_mutation(&mut tx, &h, p.vault, p.device).await?;
    if device_id != p.device && caller_role != "owner" {
        return Err(ApiError(StatusCode::FORBIDDEN, "owner_required"));
    }
    revoke_device_transaction(
        &mut tx,
        p.vault,
        device_id,
        s.mcp_worker.is_some(),
        RevocationSource::Device,
    )
    .await?;
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "revoke_commit"))?;
    mcp::spawn_grant_fences(&s, p.vault, Some(device_id), None);
    crate::presence::revoke_best_effort(&s.db, p.vault, device_id).await;
    let _ = s.presence_changed.send(p.vault);
    Ok(StatusCode::NO_CONTENT)
}

/// Marks the connector device for worker cleanup. The cleanup loop calls the worker's revoke.
pub(in crate::api) async fn revoke_connector_device(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    vault_id: Uuid,
    device_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE connector_devices SET cleanup_pending=TRUE WHERE vault_id=$1 AND device_id=$2",
    )
    .bind(vault_id)
    .bind(device_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(in crate::api) async fn revoke_mcp_device(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    vault_id: Uuid,
    device_id: Uuid,
    has_worker: bool,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE mcp_devices SET cleanup_pending=TRUE WHERE vault_id=$1 AND device_id=$2")
        .bind(vault_id)
        .bind(device_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("UPDATE mcp_grants SET revoked_at=now(),fence_pending=$3,fence_attempts=0,fence_next_at=CASE WHEN $3 THEN now() ELSE NULL END WHERE vault_id=$1 AND device_id=$2 AND revoked_at IS NULL")
        .bind(vault_id).bind(device_id).bind(has_worker).execute(&mut **tx).await?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::api) struct VaultDeleteRequest {
    pub(in crate::api) vault_id: Uuid,
}

/// Deletes one vault and queues its objects. The caller supplies a scoped
/// transaction; this primitive takes the vault lock but never commits.
pub async fn delete_vault_in_transaction(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    vault_id: Uuid,
) -> Result<(), sqlx::Error> {
    // Hosted account deletion starts its own transaction. Scope it here rather
    // than relying on every caller to remember the RLS invariant.
    scope::set(tx, vault_id).await?;
    sqlx::query("SELECT 1 FROM vaults WHERE vault_id=$1 FOR UPDATE")
        .bind(vault_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("INSERT INTO storage_deletions(object_key,vault_id,reason) SELECT object_key,$1,'vault_deleted' FROM (SELECT object_key FROM upload_reservations WHERE vault_id=$1 UNION SELECT object_key FROM attachments WHERE vault_id=$1 UNION SELECT object_key FROM attachment_removals WHERE vault_id=$1 UNION SELECT object_key FROM public_attachment_copies WHERE vault_id=$1) keys ON CONFLICT(object_key) DO UPDATE SET reason='vault_deleted',not_before=GREATEST(storage_deletions.not_before,now())")
        .bind(vault_id).execute(&mut **tx).await?;
    sqlx::query("SET LOCAL peppy.compaction = 'on'")
        .execute(&mut **tx)
        .await?;
    sqlx::query("SET LOCAL peppy.vault_delete = 'on'")
        .execute(&mut **tx)
        .await?;
    for table in [
        "device_wake_jobs",
        "device_wake_routes",
        "command_receipts",
        "commands",
        "device_cursors",
        "device_capabilities",
        "attachment_record_references",
        "attachment_retention_uses",
        "attachment_retention_devices",
        "attachment_removals",
        "record_supersessions",
        "record_compaction",
        "compacted_records",
        "event_log",
        "encrypted_records",
        "public_attachment_copies",
        "attachments",
        "upload_reservations",
        "outbox_jobs",
        "vault_key_profiles",
        "phone_invitations",
        "computer_enrollments",
        "device_credentials",
        "devices",
    ] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM {table} WHERE vault_id=$1"
        )))
        .bind(vault_id)
        .execute(&mut **tx)
        .await?;
    }
    sqlx::query("DELETE FROM vaults WHERE vault_id=$1")
        .bind(vault_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub(in crate::api) async fn delete_vault(
    State(s): State<ApiState>,
    h: HeaderMap,
    Json(x): Json<VaultDeleteRequest>,
) -> ApiResult<StatusCode> {
    let p = authenticated(&s, &h, Operation::DeleteVault).await?;
    owner(&p)?;
    if x.vault_id != p.vault {
        return Err(ApiError(StatusCode::CONFLICT, "vault_id_mismatch"));
    }
    let mut tx = scope::begin(&s.db, p.vault)
        .await
        .map_err(|error| database_unavailable(&error, "vault_delete_begin"))?;
    sqlx::query("SELECT 1 FROM vaults WHERE vault_id=$1 FOR UPDATE")
        .bind(p.vault)
        .execute(&mut *tx)
        .await
        .map_err(|error| database_unavailable(&error, "vault_delete_lock"))?;
    if revalidate_principal(&mut tx, &p).await? != "owner" {
        return Err(ApiError(StatusCode::FORBIDDEN, "owner_required"));
    }
    delete_vault_in_transaction(&mut tx, p.vault)
        .await
        .map_err(|error| database_unavailable(&error, "vault_delete"))?;
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "vault_delete_commit"))?;
    Ok(StatusCode::NO_CONTENT)
}

pub(in crate::api) async fn devices(
    State(s): State<ApiState>,
    h: HeaderMap,
) -> ApiResult<Json<DeviceRosterResponse>> {
    let p = authenticated(&s, &h, Operation::Read).await?;
    let mut tx = scope::begin(&s.db, p.vault)
        .await
        .map_err(|error| database_unavailable(&error, "devices_begin"))?;
    let rows = sqlx::query("SELECT d.device_id,d.name,d.role,d.revoked_at IS NOT NULL revoked,d.kind,d.profile_fingerprint,d.key_epoch,EXISTS(SELECT 1 FROM device_wake_routes routes WHERE routes.vault_id=d.vault_id AND routes.device_id=d.device_id AND routes.revoked_at IS NULL) wake_route FROM devices d WHERE d.vault_id=$1 ORDER BY d.created_at")
        .bind(p.vault).fetch_all(&mut *tx).await.map_err(|error| database_unavailable(&error, "api_query"))?;
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "devices_commit"))?;
    let presence_by_device = crate::presence::lookup_many_best_effort(
        &s.db,
        p.vault,
        &rows
            .iter()
            .map(|row| (row.get("device_id"), row.get("revoked")))
            .collect::<Vec<_>>(),
    )
    .await;
    let mut devices = Vec::with_capacity(rows.len());
    for row in rows {
        let device_id = row.get("device_id");
        let revoked = row.get("revoked");
        let presence = presence_by_device.get(&device_id).cloned();
        let wake_route = row.get("wake_route");
        devices.push(DeviceRosterDevice {
            device_id,
            name: row.get("name"),
            role: row.get("role"),
            revoked,
            kind: row.get("kind"),
            profile_fingerprint: row.get("profile_fingerprint"),
            key_epoch: row.get::<i32, _>("key_epoch") as u32,
            presence,
            wake_route,
        });
    }
    Ok(Json(DeviceRosterResponse { devices }))
}

pub(in crate::api) async fn capabilities(
    State(s): State<ApiState>,
    h: HeaderMap,
) -> ApiResult<Json<Value>> {
    let p = authenticated(&s, &h, Operation::Read).await?;
    let mut tx = scope::begin(&s.db, p.vault)
        .await
        .map_err(|error| database_unavailable(&error, "capabilities_begin"))?;
    let rows=sqlx::query("SELECT c.device_id,c.simulator,c.capabilities,c.updated_at FROM device_capabilities c JOIN devices d ON d.vault_id=c.vault_id AND d.device_id=c.device_id WHERE c.vault_id=$1 AND d.revoked_at IS NULL ORDER BY c.updated_at DESC").bind(p.vault).fetch_all(&mut *tx).await.map_err(|error| database_unavailable(&error, "api_query"))?;
    Ok(Json(
        json!({"capabilities":rows.into_iter().map(|r|json!({"device_id":r.get::<Uuid,_>("device_id"),"simulator":r.get::<bool,_>("simulator"),"capabilities":r.get::<Value,_>("capabilities")})).collect::<Vec<_>>()}),
    ))
}
#[derive(Deserialize)]
pub(in crate::api) struct CapabilityUpdate {
    pub(in crate::api) simulator: bool,
    pub(in crate::api) capabilities: Value,
}
pub(in crate::api) async fn update_capabilities(
    State(s): State<ApiState>,
    h: HeaderMap,
    Json(x): Json<CapabilityUpdate>,
) -> ApiResult<StatusCode> {
    let p = authenticated(&s, &h, Operation::Publish).await?;
    if p.role != "owner" && p.role != "gateway" {
        return Err(ApiError(StatusCode::FORBIDDEN, "gateway_required"));
    }
    let mut tx = scope::begin(&s.db, p.vault)
        .await
        .map_err(|error| database_unavailable(&error, "capability_update_begin"))?;
    sqlx::query("INSERT INTO device_capabilities(vault_id,device_id,simulator,capabilities) VALUES($1,$2,$3,$4) ON CONFLICT(vault_id,device_id) DO UPDATE SET simulator=EXCLUDED.simulator,capabilities=EXCLUDED.capabilities,updated_at=now() WHERE device_capabilities.simulator IS DISTINCT FROM EXCLUDED.simulator OR device_capabilities.capabilities IS DISTINCT FROM EXCLUDED.capabilities")
        .bind(p.vault).bind(p.device).bind(x.simulator).bind(x.capabilities).execute(&mut *tx).await.map_err(|error| database_unavailable(&error, "api_query"))?;
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "capability_update_commit"))?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
pub(in crate::api) struct Accepted {
    pub(in crate::api) cursor: String,
    pub(in crate::api) duplicate: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub(in crate::api) origin_duplicate: bool,
}

pub(in crate::api) fn is_false(value: &bool) -> bool {
    !value
}
/// Explicit opt-in is required from every non-revoked consumer before this
/// vault can delete immutable snapshot rows.
pub(in crate::api) async fn register_compaction_capability(
    State(s): State<ApiState>,
    h: HeaderMap,
) -> ApiResult<StatusCode> {
    let p = authenticated(&s, &h, Operation::Publish).await?;
    sync::declare_compaction_fence(&s.db, p.vault, p.device)
        .await
        .map_err(|error| database_unavailable(&error, "compaction_capability_register"))?;
    Ok(StatusCode::NO_CONTENT)
}
pub(crate) async fn withdraw_legacy_retention_mutation(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    headers: &HeaderMap,
    vault_id: Uuid,
    device_id: Uuid,
) -> ApiResult<()> {
    crate::attachment_retention::withdraw_legacy_retention_readiness_on_connection(
        tx, headers, vault_id, device_id,
    )
    .await
    .map_err(|error| database_unavailable(&error, "retention_readiness_withdraw"))
}
