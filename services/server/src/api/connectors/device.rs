//! Owner device enrollment and status for the network connector worker (`/v1/connectors/*`).
//!
//! Mirrors the MCP device flow in `api/mcp.rs`: prepare, activate and complete run through the
//! connector worker, and each finalizes in lock order under the vault row. Cleanup revokes worker
//! installs that a completion will not finalize, and retries devices marked `cleanup_pending`.

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    middleware,
    response::Response,
    routing::{get, post},
};
use peppy_hosted_api::connectors::{
    CONNECTOR_BODY_MAX_BYTES, ConnectorActivationRequest, ConnectorActivationResponse,
    ConnectorCompletionRequest, ConnectorEnablePreparation, ConnectorLoginFlow, ConnectorNetwork,
    ConnectorStatus, ConnectorStatusState, ConnectorWorkerActivateRequest,
    ConnectorWorkerActivateResponse, ConnectorWorkerCancelRequest, ConnectorWorkerCompleteRequest,
    ConnectorWorkerCompleteResponse, ConnectorWorkerEmptyRequest, ConnectorWorkerNetworkDescriptor,
    ConnectorWorkerNetworksResponse, ConnectorWorkerPrepareRequest, ConnectorWorkerPrepareResponse,
    ConnectorWorkerRevokeRequest, ConnectorWorkerStatusRequest, ConnectorWorkerStatusResponse,
};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::time::Duration;
use uuid::Uuid;

use super::worker::{ConnectorWorkerClient, WorkerError, WorkerPath, map_worker_error};
use crate::api::{
    ApiError, ApiResult, ApiState, EnrollmentAuthorizationRequest, EnrollmentOperation, Operation,
    Principal, authenticated, database_unavailable, owner, revalidate_principal, scope,
    unique_conflict,
};

pub(crate) fn spawn_cleanup_maintenance(pool: sqlx::PgPool, worker: Option<ConnectorWorkerClient>) {
    let Some(worker) = worker else {
        return;
    };
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        loop {
            interval.tick().await;
            if cleanup_pending_once(&pool, &worker).await.is_err() {
                tracing::warn!(
                    category = "connector_cleanup",
                    code = "connector_cleanup_database",
                    "Connector cleanup maintenance failed"
                );
            }
        }
    });
}

async fn cleanup_pending_once(
    pool: &sqlx::PgPool,
    worker: &ConnectorWorkerClient,
) -> Result<(), sqlx::Error> {
    let jobs = sqlx::query("SELECT id,vault_id,worker_device_id,operation_id,owner_device_id,revoke_device FROM connector_cleanup_jobs ORDER BY last_attempt_at ASC NULLS FIRST LIMIT 32")
        .fetch_all(pool)
        .await?;
    for job in jobs {
        cleanup_job(pool, worker, &job).await?;
    }
    let candidates = sqlx::query(
        "SELECT id,vault_id FROM connector_operations WHERE (state IN ('prepared','activated') AND expires_at <= clock_timestamp()) OR cleanup_pending",
    )
    .fetch_all(pool)
    .await?;
    for candidate in candidates {
        cleanup_operation(pool, worker, candidate.get("vault_id"), candidate.get("id")).await?;
    }
    let devices = sqlx::query("SELECT vault_id,device_id FROM connector_devices WHERE cleanup_pending=TRUE ORDER BY cleanup_last_attempt_at ASC NULLS FIRST LIMIT 32")
        .fetch_all(pool)
        .await?;
    for device in devices {
        let vault_id: Uuid = device.get("vault_id");
        let device_id: Uuid = device.get("device_id");
        let mut tx = scope::begin(pool, vault_id).await?;
        connector_enable_lock(&mut tx, vault_id).await?;
        sqlx::query("UPDATE connector_devices SET cleanup_attempts=cleanup_attempts+1,cleanup_last_attempt_at=clock_timestamp() WHERE vault_id=$1 AND device_id=$2 AND cleanup_pending=TRUE")
            .bind(vault_id)
            .bind(device_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        if !revoke_worker_device(worker, vault_id, device_id).await {
            tracing::warn!(
                category = "connector_cleanup",
                code = "connector_worker_revoke_failed",
                "Connector device cleanup will retry"
            );
            continue;
        }
        let mut tx = scope::begin(pool, vault_id).await?;
        connector_enable_lock(&mut tx, vault_id).await?;
        sqlx::query("UPDATE connector_devices SET cleanup_pending=FALSE WHERE vault_id=$1 AND device_id=$2 AND cleanup_pending=TRUE")
            .bind(vault_id)
            .bind(device_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
    }
    Ok(())
}

/// Drains one durable obligation left by a before-delete trigger. The row is cleared only after
/// every owed worker call is acknowledged; a failed call keeps it for the next sweep.
async fn cleanup_job(
    pool: &sqlx::PgPool,
    worker: &ConnectorWorkerClient,
    job: &sqlx::postgres::PgRow,
) -> Result<(), sqlx::Error> {
    let job_id: Uuid = job.get("id");
    let vault_id: Uuid = job.get("vault_id");
    let worker_device_id: Uuid = job.get("worker_device_id");
    let operation_id: Option<Uuid> = job.get("operation_id");
    let owner_device_id: Option<Uuid> = job.get("owner_device_id");
    let revoke_device: bool = job.get("revoke_device");
    let mut tx = scope::begin(pool, vault_id).await?;
    connector_enable_lock(&mut tx, vault_id).await?;
    sqlx::query("UPDATE connector_cleanup_jobs SET attempts=attempts+1,last_attempt_at=clock_timestamp() WHERE id=$1")
        .bind(job_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let cancelled = match (operation_id, owner_device_id) {
        (Some(operation_id), Some(owner_device_id)) => {
            cancel_worker_claimant(worker, vault_id, owner_device_id, operation_id).await
        }
        _ => true,
    };
    let revoked = !revoke_device || revoke_worker_device(worker, vault_id, worker_device_id).await;
    if !(cancelled && revoked) {
        tracing::warn!(
            category = "connector_cleanup",
            code = "connector_worker_cleanup_failed",
            "Connector cleanup job will retry"
        );
        return Ok(());
    }
    let mut tx = scope::begin(pool, vault_id).await?;
    connector_enable_lock(&mut tx, vault_id).await?;
    sqlx::query("DELETE FROM connector_cleanup_jobs WHERE id=$1")
        .bind(job_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

async fn cleanup_operation(
    pool: &sqlx::PgPool,
    worker: &ConnectorWorkerClient,
    vault_id: Uuid,
    operation_id: Uuid,
) -> Result<(), sqlx::Error> {
    let mut tx = scope::begin(pool, vault_id).await?;
    connector_enable_lock(&mut tx, vault_id).await?;
    let Some(operation) = sqlx::query(
        "SELECT owner_device_id,worker_device_id,state FROM connector_operations WHERE id=$1 AND vault_id=$2 AND ((state IN ('prepared','activated') AND expires_at <= clock_timestamp()) OR cleanup_pending) FOR UPDATE",
    )
    .bind(operation_id)
    .bind(vault_id)
    .fetch_optional(&mut *tx)
    .await?
    else {
        tx.commit().await?;
        return Ok(());
    };
    let owner_device_id: Uuid = operation.get("owner_device_id");
    let worker_device_id: Uuid = operation.get("worker_device_id");
    // Only a prepared claimant is known to hold no installed device. Activated operations, and
    // operations revoked earlier with cleanup pending, may already have installed it.
    let may_be_installed = operation.get::<String, _>("state") != "prepared";
    sqlx::query("UPDATE connector_operations SET state='revoked',cleanup_pending=TRUE WHERE id=$1 AND vault_id=$2")
        .bind(operation_id)
        .bind(vault_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    let cancelled = cancel_worker_claimant(worker, vault_id, owner_device_id, operation_id).await;
    let revoked =
        !may_be_installed || revoke_worker_device(worker, vault_id, worker_device_id).await;
    if !(cancelled && revoked) {
        tracing::warn!(
            category = "connector_cleanup",
            code = "connector_worker_cleanup_failed",
            "Connector operation cleanup will retry"
        );
        return Ok(());
    }
    let mut tx = scope::begin(pool, vault_id).await?;
    connector_enable_lock(&mut tx, vault_id).await?;
    sqlx::query("UPDATE connector_operations SET cleanup_pending=FALSE WHERE id=$1 AND vault_id=$2 AND state='revoked'")
        .bind(operation_id)
        .bind(vault_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

async fn cancel_worker_claimant(
    worker: &ConnectorWorkerClient,
    vault_id: Uuid,
    owner_device_id: Uuid,
    invitation_id: Uuid,
) -> bool {
    worker
        .post_no_content(
            WorkerPath::Cancel,
            &ConnectorWorkerCancelRequest {
                vault_id,
                owner_device_id,
                invitation_id,
            },
        )
        .await
        .is_ok()
}

async fn revoke_worker_device(
    worker: &ConnectorWorkerClient,
    vault_id: Uuid,
    device_id: Uuid,
) -> bool {
    worker
        .post_no_content(
            WorkerPath::Revoke,
            &ConnectorWorkerRevokeRequest {
                vault_id,
                device_id,
            },
        )
        .await
        .is_ok()
}

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/v1/connectors", get(status))
        .route("/v1/connectors/device/prepare", post(prepare))
        .route("/v1/connectors/device/activate", post(activate))
        .route("/v1/connectors/device/complete", post(complete))
        .layer(DefaultBodyLimit::max(CONNECTOR_BODY_MAX_BYTES as usize))
        .layer(middleware::map_response(no_store))
}

async fn no_store(mut response: Response) -> Response {
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}

async fn status(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> ApiResult<Json<ConnectorStatus>> {
    let principal = authenticated(&state, &headers, Operation::Read).await?;
    owner(&principal)?;
    let mut tx = scope::begin(&state.db, principal.vault)
        .await
        .map_err(|error| database_unavailable(&error, "connector_status_begin"))?;
    let device_id: Option<Uuid> = sqlx::query_scalar(
        "SELECT c.device_id FROM connector_devices c JOIN devices d ON d.vault_id=c.vault_id AND d.device_id=c.device_id \
         WHERE c.vault_id=$1 AND c.cleanup_pending=FALSE AND d.revoked_at IS NULL \
         ORDER BY c.created_at DESC LIMIT 1",
    )
    .bind(principal.vault)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|error| database_unavailable(&error, "connector_status_query"))?;
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "connector_status_commit"))?;
    Ok(Json(
        connector_status(&state, principal.vault, device_id).await,
    ))
}

async fn prepare(
    State(state): State<ApiState>,
    headers: HeaderMap,
    // Bodyless: the extractor only bounds whatever the client sends, so an oversized body is refused.
    _body: Bytes,
) -> ApiResult<Json<ConnectorEnablePreparation>> {
    let principal = authenticated(&state, &headers, Operation::Revoke).await?;
    owner(&principal)?;
    authorize_custody(
        &state,
        &headers,
        &principal,
        EnrollmentOperation::CreateComputerEnrollment,
    )
    .await?;
    let worker = connector_worker(&state)?;
    let mut tx =
        connector_advisory_locked_transaction(&state, &principal, "connector_prepare_lock").await?;
    require_current_owner(&mut tx, &principal).await?;
    let live_device: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM connector_devices c JOIN devices d ON d.vault_id=c.vault_id AND d.device_id=c.device_id WHERE c.vault_id=$1 AND c.cleanup_pending=FALSE AND d.revoked_at IS NULL)",
    )
    .bind(principal.vault)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| database_unavailable(&error, "connector_prepare_device"))?;
    if live_device {
        return Err(ApiError(StatusCode::CONFLICT, "connector_device_conflict"));
    }
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM connector_operations WHERE vault_id=$1 AND owner_device_id=$2 AND state='activated' AND expires_at > clock_timestamp())",
    )
    .bind(principal.vault)
    .bind(principal.device)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| database_unavailable(&error, "connector_prepare_active"))?;
    if active {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "connector_enable_in_progress",
        ));
    }
    let prepared: ConnectorWorkerPrepareResponse = worker
        .post(
            WorkerPath::Prepare,
            &ConnectorWorkerPrepareRequest {
                vault_id: principal.vault,
                owner_device_id: principal.device,
            },
        )
        .await
        .map_err(map_worker_error)?;
    let device_id = prepared.pairing.recipient.device.device_id;
    // Operation rows are written only after the worker call, and only once the vault row is locked:
    // vault deletion locks the vault row and then cascades into these rows, so no operation row may
    // be locked while this transaction still waits for the vault row.
    if let Err(rejection) = confirm_owner_under_vault_lock(&mut tx, &principal).await {
        cancel_new_claimant(&state, &principal, prepared.operation_id).await;
        return Err(rejection);
    }
    let superseded = sqlx::query(
        "UPDATE connector_operations SET state='revoked',cleanup_pending=(state='activated') WHERE vault_id=$1 AND owner_device_id=$2 AND state IN ('prepared','activated') AND (state='prepared' OR expires_at <= clock_timestamp()) RETURNING id",
    )
    .bind(principal.vault)
    .bind(principal.device)
    .fetch_all(&mut *tx)
    .await
    .map_err(|error| database_unavailable(&error, "connector_prepare_supersede"))?;
    let result = sqlx::query("INSERT INTO connector_operations(id,vault_id,owner_device_id,worker_device_id,state) VALUES($1,$2,$3,$4,'prepared')")
        .bind(prepared.operation_id)
        .bind(principal.vault)
        .bind(principal.device)
        .bind(device_id)
        .execute(&mut *tx)
        .await
        .map_err(|error| unique_conflict(error, "connector_enable_in_progress", "connector_prepare_insert"));
    if let Err(error) = result {
        cancel_new_claimant(&state, &principal, prepared.operation_id).await;
        return Err(error);
    }
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "connector_prepare_commit"))?;
    for operation in superseded {
        let _ = cancel_worker_claimant(
            worker,
            principal.vault,
            principal.device,
            operation.get("id"),
        )
        .await;
    }
    Ok(Json(ConnectorEnablePreparation {
        operation_id: prepared.operation_id,
        pairing: prepared.pairing,
    }))
}

fn request_fingerprint<T: serde::Serialize>(request: &T) -> ApiResult<Vec<u8>> {
    let canonical = serde_json::to_vec(request)
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "connector_request_invalid"))?;
    Ok(Sha256::digest(canonical).to_vec())
}

async fn activate(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(request): Json<ConnectorActivationRequest>,
) -> ApiResult<Json<ConnectorActivationResponse>> {
    let principal = authenticated(&state, &headers, Operation::Revoke).await?;
    owner(&principal)?;
    authorize_custody(
        &state,
        &headers,
        &principal,
        EnrollmentOperation::ApproveComputerEnrollment,
    )
    .await?;
    let worker = connector_worker(&state)?;
    let fingerprint = request_fingerprint(&request.status)?;
    let call = begin_operation_call(&state, request.operation_id).await?;
    let result = activate_under_call(&state, &principal, worker, request, fingerprint).await;
    end_operation_call(call).await;
    result
}

/// The activation body. The caller holds the operation's call lock, so a concurrent activation or
/// completion of the same operation is refused rather than racing this worker call.
async fn activate_under_call(
    state: &ApiState,
    principal: &Principal,
    worker: &ConnectorWorkerClient,
    request: ConnectorActivationRequest,
    fingerprint: Vec<u8>,
) -> ApiResult<Json<ConnectorActivationResponse>> {
    let mut tx =
        connector_advisory_locked_transaction(state, principal, "connector_activate_begin").await?;
    require_current_owner(&mut tx, principal).await?;
    let operation = sqlx::query("SELECT worker_device_id,state,activation_fingerprint,expires_at <= clock_timestamp() expired FROM connector_operations WHERE id=$1 AND vault_id=$2 AND owner_device_id=$3")
        .bind(request.operation_id)
        .bind(principal.vault)
        .bind(principal.device)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| database_unavailable(&error, "connector_activate_lookup"))?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "connector_operation_not_found"))?;
    let operation_state: String = operation.get("state");
    let expired: bool = operation.get("expired");
    if operation_state != "completed" && expired {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "connector_operation_invalid",
        ));
    }
    if operation_state != "prepared"
        && (operation_state != "activated"
            || operation
                .get::<Option<Vec<u8>>, _>("activation_fingerprint")
                .as_deref()
                != Some(fingerprint.as_slice()))
    {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "connector_operation_invalid",
        ));
    }
    let worker_device_id: Uuid = operation.get("worker_device_id");
    // The activated row is the cleanup obligation. It is committed before the worker can install
    // anything, so a vault deletion or a crash during the worker call still leaves cancel and
    // revoke work behind (the deletion trigger, or the expiry sweep).
    let activating = operation_state == "prepared";
    if activating {
        let transition = sqlx::query("UPDATE connector_operations SET state='activated',activation_fingerprint=$4 WHERE id=$1 AND vault_id=$2 AND worker_device_id=$3 AND state='prepared' AND expires_at > clock_timestamp()")
            .bind(request.operation_id)
            .bind(principal.vault)
            .bind(worker_device_id)
            .bind(&fingerprint)
            .execute(&mut *tx)
            .await
            .map_err(|error| database_unavailable(&error, "connector_activate_update"))?;
        if transition.rows_affected() != 1 {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "connector_operation_invalid",
            ));
        }
    }
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "connector_activate_obligation_commit"))?;
    let response = match worker
        .post::<_, ConnectorWorkerActivateResponse>(
            WorkerPath::Activate,
            &ConnectorWorkerActivateRequest {
                vault_id: principal.vault,
                operation_id: request.operation_id,
                status: request.status,
            },
        )
        .await
    {
        Ok(response) => response,
        Err(error) => {
            // A rejection means the worker installed nothing, so the claimant may be prepared again.
            // Any other failure may have installed it, and the obligation stays for the sweep.
            if activating && matches!(error, WorkerError::Rejected { .. }) {
                release_rejected_activation(state, principal, request.operation_id, &fingerprint)
                    .await?;
            }
            return Err(map_worker_error(error));
        }
    };
    // Finalize in lock order: vault row, then operation row. A vanished operation means the vault
    // or operation was deleted while the worker call ran; its deletion queued the cleanup.
    let mut tx =
        connector_advisory_locked_transaction(state, principal, "connector_activate_finish")
            .await?;
    lock_vault_row(&mut tx, principal.vault, "connector_activate_vault_lock").await?;
    let locked_state = locked_operation_state(
        &mut tx,
        principal.vault,
        principal.device,
        request.operation_id,
    )
    .await?
    .ok_or(ApiError(
        StatusCode::NOT_FOUND,
        "connector_operation_not_found",
    ))?;
    if locked_state != "activated" {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "connector_operation_invalid",
        ));
    }
    require_current_owner(&mut tx, principal).await?;
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "connector_activate_finish_commit"))?;
    Ok(Json(ConnectorActivationResponse {
        confirm: response.confirm,
    }))
}

/// Returns a prepared operation to `prepared` after the worker rejected its activation outright.
async fn release_rejected_activation(
    state: &ApiState,
    principal: &Principal,
    operation_id: Uuid,
    fingerprint: &[u8],
) -> ApiResult<()> {
    let mut tx =
        connector_advisory_locked_transaction(state, principal, "connector_activate_release")
            .await?;
    sqlx::query("UPDATE connector_operations SET state='prepared',activation_fingerprint=NULL WHERE id=$1 AND vault_id=$2 AND owner_device_id=$3 AND state='activated' AND activation_fingerprint=$4")
        .bind(operation_id)
        .bind(principal.vault)
        .bind(principal.device)
        .bind(fingerprint)
        .execute(&mut *tx)
        .await
        .map_err(|error| database_unavailable(&error, "connector_activate_release_update"))?;
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "connector_activate_release_commit"))?;
    Ok(())
}

async fn complete(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Json(request): Json<ConnectorCompletionRequest>,
) -> ApiResult<Json<ConnectorStatus>> {
    let principal = authenticated(&state, &headers, Operation::Revoke).await?;
    owner(&principal)?;
    authorize_custody(
        &state,
        &headers,
        &principal,
        EnrollmentOperation::ConfirmComputerEnrollment,
    )
    .await?;
    let worker = connector_worker(&state)?;
    let fingerprint = request_fingerprint(&request.admission)?;
    let call = begin_operation_call(&state, request.operation_id).await?;
    let result = complete_under_call(&state, &principal, worker, request, fingerprint).await;
    end_operation_call(call).await;
    result
}

/// The completion body. The caller holds the operation's call lock, so it cannot run while this
/// operation's activation worker call is in flight.
async fn complete_under_call(
    state: &ApiState,
    principal: &Principal,
    worker: &ConnectorWorkerClient,
    request: ConnectorCompletionRequest,
    fingerprint: Vec<u8>,
) -> ApiResult<Json<ConnectorStatus>> {
    let mut tx =
        connector_advisory_locked_transaction(state, principal, "connector_complete_begin").await?;
    require_current_owner(&mut tx, principal).await?;
    let operation = sqlx::query("SELECT worker_device_id,state,completion_fingerprint,expires_at <= clock_timestamp() expired FROM connector_operations WHERE id=$1 AND vault_id=$2 AND owner_device_id=$3")
        .bind(request.operation_id)
        .bind(principal.vault)
        .bind(principal.device)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| database_unavailable(&error, "connector_complete_lookup"))?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "connector_operation_not_found"))?;
    let device_id: Uuid = operation.get("worker_device_id");
    let operation_state: String = operation.get("state");
    let expired: bool = operation.get("expired");
    if operation_state != "completed" && expired {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "connector_operation_invalid",
        ));
    }
    if request.admission.vault_id != principal.vault || request.admission.device_id != device_id {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "connector_operation_invalid",
        ));
    }
    if operation_state == "completed" {
        if operation
            .get::<Option<Vec<u8>>, _>("completion_fingerprint")
            .as_deref()
            != Some(fingerprint.as_slice())
        {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "connector_operation_invalid",
            ));
        }
        tx.commit()
            .await
            .map_err(|error| database_unavailable(&error, "connector_complete_replay_commit"))?;
        return Ok(Json(
            connector_status(state, principal.vault, Some(device_id)).await,
        ));
    }
    if operation_state != "activated" {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "connector_operation_invalid",
        ));
    }
    ensure_no_other_live_connector_device(&mut tx, principal, device_id).await?;
    let installed: ConnectorWorkerCompleteResponse = worker
        .post(
            WorkerPath::Complete,
            &ConnectorWorkerCompleteRequest {
                vault_id: principal.vault,
                operation_id: request.operation_id,
                admission: request.admission,
            },
        )
        .await
        .map_err(map_worker_error)?;
    if installed.device_id != device_id {
        cleanup_rejected_completion(
            state,
            &mut tx,
            principal.vault,
            request.operation_id,
            device_id,
        )
        .await?;
        tx.commit()
            .await
            .map_err(|error| database_unavailable(&error, "connector_complete_mismatch_commit"))?;
        return Err(ApiError(
            StatusCode::BAD_GATEWAY,
            "connector_worker_invalid",
        ));
    }
    if let Err(rejection) =
        finalize_installed_completion(&mut tx, principal, request.operation_id, device_id).await
    {
        cleanup_rejected_completion(
            state,
            &mut tx,
            principal.vault,
            request.operation_id,
            device_id,
        )
        .await?;
        tx.commit()
            .await
            .map_err(|error| database_unavailable(&error, "connector_complete_rejection_commit"))?;
        return Err(rejection);
    }
    let transition = sqlx::query("UPDATE connector_operations SET state='completed',completion_fingerprint=$3 WHERE id=$1 AND vault_id=$2 AND owner_device_id=$4 AND state='activated' AND expires_at > clock_timestamp()")
        .bind(request.operation_id)
        .bind(principal.vault)
        .bind(&fingerprint)
        .bind(principal.device)
        .execute(&mut *tx)
        .await
        .map_err(|error| database_unavailable(&error, "connector_complete_update"))?;
    if transition.rows_affected() != 1 {
        cleanup_rejected_completion(
            state,
            &mut tx,
            principal.vault,
            request.operation_id,
            device_id,
        )
        .await?;
        tx.commit()
            .await
            .map_err(|error| database_unavailable(&error, "connector_complete_cleanup_commit"))?;
        return Err(ApiError(
            StatusCode::CONFLICT,
            "connector_operation_invalid",
        ));
    }
    sqlx::query("INSERT INTO connector_devices(vault_id,device_id,networks) VALUES($1,$2,$3) ON CONFLICT (vault_id,device_id) DO NOTHING")
        .bind(principal.vault)
        .bind(device_id)
        .bind(&installed.networks)
        .execute(&mut *tx)
        .await
        .map_err(|error| database_unavailable(&error, "connector_complete_register"))?;
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "connector_complete_register_commit"))?;
    Ok(Json(
        connector_status(state, principal.vault, Some(device_id)).await,
    ))
}

/// Builds the public status. A device id means the device is enabled and the worker is asked for
/// its state; without one, the worker only lists the networks it can run.
async fn connector_status(
    state: &ApiState,
    vault_id: Uuid,
    device_id: Option<Uuid>,
) -> ConnectorStatus {
    let mut view = ConnectorStatus {
        available: connector_available(state),
        worker_reachable: false,
        enabled: device_id.is_some(),
        device_id,
        networks: Vec::new(),
        status: ConnectorStatusState::Unavailable,
        waiting_devices: Vec::new(),
    };
    let Some(worker) = state.connector_worker.as_ref() else {
        return view;
    };
    match device_id {
        None => {
            if let Ok(response) = worker
                .post::<_, ConnectorWorkerNetworksResponse>(
                    WorkerPath::Networks,
                    &ConnectorWorkerEmptyRequest {},
                )
                .await
            {
                view.worker_reachable = true;
                view.networks = public_networks(response.networks);
            }
        }
        Some(device_id) => {
            if let Ok(response) = worker
                .post::<_, ConnectorWorkerStatusResponse>(
                    WorkerPath::Status,
                    &ConnectorWorkerStatusRequest {
                        vault_id,
                        device_id,
                    },
                )
                .await
            {
                view.worker_reachable = true;
                view.status = response.state;
                view.networks = public_networks(response.networks);
                view.waiting_devices = response.waiting_devices;
            }
        }
    }
    view
}

fn public_networks(networks: Vec<ConnectorWorkerNetworkDescriptor>) -> Vec<ConnectorNetwork> {
    networks
        .into_iter()
        .map(|network| ConnectorNetwork {
            id: network.id,
            name: network.name,
            send_supported: network.send_supported,
            login_flows: network
                .login_flows
                .into_iter()
                .filter(|flow| {
                    (1..=32).contains(&flow.id.len())
                        && flow.id.bytes().all(|byte| {
                            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'
                        })
                        && (1..=64).contains(&flow.label.chars().count())
                        && !flow.label.contains('\0')
                })
                .map(|flow| ConnectorLoginFlow {
                    id: flow.id,
                    kind: flow.kind,
                    label: flow.label,
                })
                .collect(),
        })
        .collect()
}

#[cfg(test)]
#[test]
fn public_networks_preserve_login_flows() {
    let network = serde_json::from_value(serde_json::json!({
        "id": "whatsapp", "name": "WhatsApp", "send_supported": true,
        "login_flows": [
            {"id": "qr", "kind": "qr", "label": "Scan QR code"},
            {"id": "bad-id", "kind": "input", "label": "Invalid"},
            {"id": "empty", "kind": "input", "label": ""},
            {"id": "code", "kind": "code", "label": "Link with phone number"}
        ]
    }))
    .unwrap();
    let networks = public_networks(vec![network]);
    assert_eq!(
        serde_json::to_value(&networks[0].login_flows).unwrap(),
        serde_json::json!([
            {"id": "qr", "kind": "qr", "label": "Scan QR code"},
            {"id": "code", "kind": "code", "label": "Link with phone number"}
        ])
    );
}

/// Finalizes an installed completion in lock order: advisory lock (held by the caller), then the
/// vault row, then the operation row, then the owner and recipient checks. A vanished operation
/// means the vault or operation was deleted while the worker call ran.
async fn finalize_installed_completion(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    principal: &Principal,
    operation_id: Uuid,
    device_id: Uuid,
) -> ApiResult<()> {
    lock_vault_row(tx, principal.vault, "connector_complete_vault_lock").await?;
    let state = locked_operation_state(tx, principal.vault, principal.device, operation_id)
        .await?
        .ok_or(ApiError(
            StatusCode::NOT_FOUND,
            "connector_operation_not_found",
        ))?;
    if state != "activated" {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "connector_operation_invalid",
        ));
    }
    require_current_owner(tx, principal).await?;
    ensure_no_other_live_connector_device(tx, principal, device_id).await?;
    let enrolled = sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM computer_enrollments c JOIN devices d ON d.vault_id=c.vault_id AND d.device_id=c.recipient_device_id WHERE c.vault_id=$1 AND c.owner_device_id=$2 AND c.recipient_device_id=$3 AND c.state='consumed' AND d.role='device' AND d.revoked_at IS NULL)")
        .bind(principal.vault)
        .bind(principal.device)
        .bind(device_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(|error| database_unavailable(&error, "connector_complete_device"))?;
    if !enrolled {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "connector_device_not_enrolled",
        ));
    }
    Ok(())
}

async fn ensure_no_other_live_connector_device(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    principal: &Principal,
    device_id: Uuid,
) -> ApiResult<()> {
    let live_device: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM connector_devices c JOIN devices d ON d.vault_id=c.vault_id AND d.device_id=c.device_id WHERE c.vault_id=$1 AND c.device_id<>$2 AND c.cleanup_pending=FALSE AND d.revoked_at IS NULL)",
    )
    .bind(principal.vault)
    .bind(device_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(|error| database_unavailable(&error, "connector_complete_device_conflict"))?;
    if live_device {
        return Err(ApiError(StatusCode::CONFLICT, "connector_device_conflict"));
    }
    Ok(())
}

/// Locks one operation row. Callers must already hold the vault row lock.
async fn locked_operation_state(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    vault_id: Uuid,
    owner_device_id: Uuid,
    operation_id: Uuid,
) -> ApiResult<Option<String>> {
    sqlx::query_scalar::<_, String>("SELECT state FROM connector_operations WHERE id=$1 AND vault_id=$2 AND owner_device_id=$3 FOR UPDATE")
        .bind(operation_id)
        .bind(vault_id)
        .bind(owner_device_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|error| database_unavailable(&error, "connector_operation_lock"))
}

async fn confirm_owner_under_vault_lock(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    principal: &Principal,
) -> ApiResult<()> {
    lock_vault_row(tx, principal.vault, "connector_owner_vault_lock").await?;
    require_current_owner(tx, principal).await
}

/// Best-effort cancel of a claimant minted by a prepare that could not be finalized.
async fn cancel_new_claimant(state: &ApiState, principal: &Principal, operation_id: Uuid) {
    if let Some(worker) = &state.connector_worker {
        let _ =
            cancel_worker_claimant(worker, principal.vault, principal.device, operation_id).await;
    }
}

async fn lock_vault_row(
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

/// Durable cleanup for a worker install that completion will not finalize. The operation is
/// revoked and the runtime revoke is attempted while the enable lock and vault row are still held;
/// cleanup_pending clears only after the worker acknowledges the revoke. A failed or unreachable
/// revoke leaves cleanup_pending set for the sweep to retry.
async fn cleanup_rejected_completion(
    state: &ApiState,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    vault_id: Uuid,
    operation_id: Uuid,
    device_id: Uuid,
) -> ApiResult<()> {
    sqlx::query("UPDATE connector_operations SET state='revoked',cleanup_pending=TRUE WHERE id=$1 AND vault_id=$2 AND state='activated'")
        .bind(operation_id)
        .bind(vault_id)
        .execute(&mut **tx)
        .await
        .map_err(|error| database_unavailable(&error, "connector_complete_cleanup"))?;
    if let Some(worker) = &state.connector_worker
        && revoke_worker_device(worker, vault_id, device_id).await
    {
        sqlx::query("UPDATE connector_operations SET cleanup_pending=FALSE WHERE id=$1 AND vault_id=$2 AND state='revoked'")
            .bind(operation_id)
            .bind(vault_id)
            .execute(&mut **tx)
            .await
            .map_err(|error| database_unavailable(&error, "connector_complete_cleanup_clear"))?;
    }
    Ok(())
}

fn connector_available(state: &ApiState) -> bool {
    state.connector_worker.is_some() && state.instance_origin.is_some()
}

fn connector_worker(state: &ApiState) -> ApiResult<&ConnectorWorkerClient> {
    state.connector_worker.as_ref().ok_or(ApiError(
        StatusCode::SERVICE_UNAVAILABLE,
        "connector_unavailable",
    ))
}

async fn authorize_custody(
    state: &ApiState,
    headers: &HeaderMap,
    principal: &Principal,
    operation: EnrollmentOperation,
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
        .map_err(|status| ApiError(status, "connector_enrollment_unauthorized"))?;
    if context.vault_id != principal.vault {
        return Err(ApiError(StatusCode::FORBIDDEN, "foreign_vault"));
    }
    Ok(())
}

/// Takes the operation's call lock without waiting, and holds it until the caller ends the call.
/// A second activation or completion of the same operation fails fast while one is in flight.
async fn begin_operation_call(
    state: &ApiState,
    operation_id: Uuid,
) -> ApiResult<sqlx::Transaction<'_, sqlx::Postgres>> {
    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|error| database_unavailable(&error, "connector_operation_call_begin"))?;
    let acquired: bool = sqlx::query_scalar(
        "SELECT pg_try_advisory_xact_lock(hashtextextended('peppy:connector-operation:' || $1::text, 0))",
    )
    .bind(operation_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| database_unavailable(&error, "connector_operation_call_lock"))?;
    if !acquired {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "connector_enable_in_progress",
        ));
    }
    Ok(tx)
}

/// Releases the call lock. Nothing was written, so a rollback only ends the transaction; if it
/// fails, closing the connection releases the lock as well.
async fn end_operation_call(call: sqlx::Transaction<'_, sqlx::Postgres>) {
    let _ = call.rollback().await;
}

async fn connector_advisory_locked_transaction<'a>(
    state: &'a ApiState,
    principal: &Principal,
    operation: &'static str,
) -> Result<sqlx::Transaction<'a, sqlx::Postgres>, ApiError> {
    let mut tx = scope::begin(&state.db, principal.vault)
        .await
        .map_err(|error| database_unavailable(&error, operation))?;
    connector_enable_lock(&mut tx, principal.vault)
        .await
        .map_err(|error| database_unavailable(&error, operation))?;
    Ok(tx)
}

async fn connector_enable_lock(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    vault_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended('peppy:connector-enable:' || $1::text, 0))",
    )
    .bind(vault_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn require_current_owner(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    principal: &Principal,
) -> ApiResult<()> {
    if revalidate_principal(tx, principal).await? != "owner" {
        return Err(ApiError(StatusCode::FORBIDDEN, "owner_required"));
    }
    Ok(())
}
