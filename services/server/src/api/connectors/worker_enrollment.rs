//! Worker-enrollment primitives shared by the connector device flow (`connectors/device.rs`) and
//! the MCP device flow (`api/mcp.rs`). Each flow passes its own lock domain, tables, and error
//! labels and codes, so both keep their existing transaction and wire behavior.

use axum::http::{HeaderMap, StatusCode};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::api::{
    ApiError, ApiResult, ApiState, EnrollmentAuthorizationRequest, EnrollmentOperation, Principal,
    database_unavailable, revalidate_principal, scope,
};

/// The device and operation tables of one worker-enrollment flow.
#[derive(Clone, Copy)]
pub(in crate::api) struct WorkerEnrollmentTables {
    pub(in crate::api) devices_table: &'static str,
    pub(in crate::api) operations_table: &'static str,
}

pub(in crate::api) fn request_fingerprint<T: serde::Serialize>(
    request: &T,
    invalid_code: &'static str,
) -> ApiResult<Vec<u8>> {
    let canonical =
        serde_json::to_vec(request).map_err(|_| ApiError(StatusCode::BAD_REQUEST, invalid_code))?;
    Ok(Sha256::digest(canonical).to_vec())
}

/// Opens a vault-scoped transaction holding the flow's enable lock for the principal's vault.
pub(in crate::api) async fn advisory_locked_transaction<'a>(
    state: &'a ApiState,
    principal: &Principal,
    lock_domain: &'static str,
    operation: &'static str,
) -> Result<sqlx::Transaction<'a, sqlx::Postgres>, ApiError> {
    let mut tx = scope::begin(&state.db, principal.vault)
        .await
        .map_err(|error| database_unavailable(&error, operation))?;
    enable_lock(&mut tx, principal.vault, lock_domain)
        .await
        .map_err(|error| database_unavailable(&error, operation))?;
    Ok(tx)
}

pub(in crate::api) async fn enable_lock(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    vault_id: Uuid,
    lock_domain: &'static str,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::text || $2::text, 0))")
        .bind(lock_domain)
        .bind(vault_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub(in crate::api) async fn lock_vault_row(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    vault_id: Uuid,
    operation: &'static str,
) -> ApiResult<()> {
    sqlx::query("SELECT 1 FROM vaults WHERE vault_id=$1 FOR UPDATE")
        .bind(vault_id)
        .execute(&mut **tx)
        .await
        .map_err(|error| database_unavailable(&error, operation))?;
    Ok(())
}

pub(in crate::api) async fn require_current_owner(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    principal: &Principal,
) -> ApiResult<()> {
    if revalidate_principal(tx, principal).await? != "owner" {
        return Err(ApiError(StatusCode::FORBIDDEN, "owner_required"));
    }
    Ok(())
}

pub(in crate::api) async fn confirm_owner_under_vault_lock(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    principal: &Principal,
    operation: &'static str,
) -> ApiResult<()> {
    lock_vault_row(tx, principal.vault, operation).await?;
    require_current_owner(tx, principal).await
}

pub(in crate::api) async fn authorize_custody(
    state: &ApiState,
    headers: &HeaderMap,
    principal: &Principal,
    operation: EnrollmentOperation,
    unauthorized_code: &'static str,
) -> ApiResult<()> {
    let context = state
        .enrollment_authorization
        .authorize_enrollment(EnrollmentAuthorizationRequest {
            headers: headers.clone(),
            method: axum::http::Method::POST,
            operation,
            vault_id: Some(principal.vault),
        })
        .await
        .map_err(|status| ApiError(status, unauthorized_code))?;
    if context.vault_id != principal.vault {
        return Err(ApiError(StatusCode::FORBIDDEN, "foreign_vault"));
    }
    Ok(())
}

/// Locks one operation row. Callers must already hold the vault row lock.
pub(in crate::api) async fn locked_operation_state(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tables: WorkerEnrollmentTables,
    vault_id: Uuid,
    owner_device_id: Uuid,
    operation_id: Uuid,
    operation: &'static str,
) -> ApiResult<Option<String>> {
    let sql = format!(
        "SELECT state FROM {} WHERE id=$1 AND vault_id=$2 AND owner_device_id=$3 FOR UPDATE",
        tables.operations_table
    );
    sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(sql))
        .bind(operation_id)
        .bind(vault_id)
        .bind(owner_device_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|error| database_unavailable(&error, operation))
}

/// Rejects a live device other than `device_id` already enrolled for the principal's vault.
pub(in crate::api) async fn ensure_no_other_live_device(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tables: WorkerEnrollmentTables,
    principal: &Principal,
    device_id: Uuid,
    operation: &'static str,
    conflict_code: &'static str,
) -> ApiResult<()> {
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM {} c JOIN devices d ON d.vault_id=c.vault_id AND d.device_id=c.device_id WHERE c.vault_id=$1 AND c.device_id<>$2 AND c.cleanup_pending=FALSE AND d.revoked_at IS NULL)",
        tables.devices_table
    );
    let live_device: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(principal.vault)
        .bind(device_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(|error| database_unavailable(&error, operation))?;
    if live_device {
        return Err(ApiError(StatusCode::CONFLICT, conflict_code));
    }
    Ok(())
}
