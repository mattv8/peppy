use std::{net::SocketAddr, sync::Arc};

use axum::{
    Extension, Json, Router,
    extract::{ConnectInfo, State, rejection::JsonRejection},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use ipnet::IpNet;
use peppy_crypto::enrollment::{
    EnrollmentContext, EnrollmentPurpose, EnrollmentRole as CryptoEnrollmentRole,
    verify_admission_signature,
};
use peppy_hosted_api::enrollment::{
    EnrollmentRole, PromoteOwnerRequest, PromoteOwnerResponse, routes::ENROLLMENT_PROMOTE_OWNER,
};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::api::{
    AccessPolicy, AccessPrincipal, EnrollmentAuthorization, EnrollmentAuthorizationRequest,
    EnrollmentOperation, Operation, admission,
};
use crate::enrollment::{
    canonical_configured_origin,
    manual::resolve_client_ip,
    owner_authorization::{OwnerAuthorizationError, resolve_device_credential},
};
use crate::scope;

#[derive(Clone)]
pub struct PromotionRouterState {
    db: PgPool,
    policy: Arc<dyn AccessPolicy>,
    authorization: Arc<dyn EnrollmentAuthorization>,
    hosted: bool,
    rls_enforced: bool,
    canonical_origin: String,
    admissions: Arc<tokio::sync::Mutex<admission::LocalAdmissions>>,
    trusted_proxy_cidrs: Arc<Vec<IpNet>>,
}

impl PromotionRouterState {
    pub fn new(
        db: PgPool,
        policy: Arc<dyn AccessPolicy>,
        authorization: Arc<dyn EnrollmentAuthorization>,
        hosted: bool,
        rls_enforced: bool,
        origin: String,
        trusted_proxy_cidrs: Vec<IpNet>,
    ) -> Result<Self, &'static str> {
        Ok(Self {
            db,
            policy,
            authorization,
            hosted,
            rls_enforced,
            canonical_origin: canonical_configured_origin(&origin)?,
            admissions: Arc::new(tokio::sync::Mutex::new(admission::LocalAdmissions::new())),
            trusted_proxy_cidrs: Arc::new(trusted_proxy_cidrs),
        })
    }
}

pub fn router(state: PromotionRouterState) -> Router {
    Router::new()
        .route(ENROLLMENT_PROMOTE_OWNER, post(promote_owner))
        .with_state(state)
}

async fn promote_owner(
    State(state): State<PromotionRouterState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    request: Result<Json<PromoteOwnerRequest>, JsonRejection>,
) -> Result<Json<PromoteOwnerResponse>, Error> {
    let Json(request) = request.map_err(|_| {
        Error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_promotion_request",
        )
    })?;
    let (fingerprint, signature) = request.validate().map_err(|_| {
        Error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_promotion_request",
        )
    })?;
    let account = if state.hosted {
        Some(
            state
                .authorization
                .authorize_enrollment(EnrollmentAuthorizationRequest {
                    headers: headers.clone(),
                    method: Method::POST,
                    operation: EnrollmentOperation::PromoteOwner,
                    vault_id: None,
                })
                .await
                .map_err(|status| {
                    if status == StatusCode::FORBIDDEN {
                        Error(StatusCode::FORBIDDEN, "operation_not_permitted")
                    } else if status == StatusCode::SERVICE_UNAVAILABLE {
                        Error(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable")
                    } else {
                        Error(StatusCode::UNAUTHORIZED, "enrollment_unauthorized")
                    }
                })?,
        )
    } else {
        None
    };
    let cred = resolve_device_credential(&state.db, state.rls_enforced, state.hosted, &headers)
        .await
        .map_err(|error| match error {
            OwnerAuthorizationError::Database(error) => database(error),
            _ => Error(StatusCode::UNAUTHORIZED, "invalid_bearer"),
        })?;
    if account.is_some_and(|account| account.vault_id != cred.vault_id) {
        return Err(Error(StatusCode::FORBIDDEN, "foreign_vault"));
    }
    if !state
        .policy
        .authorize(
            AccessPrincipal {
                vault_id: cred.vault_id,
                device_id: cred.device_id,
                role: cred.role.clone(),
            },
            Operation::Publish,
        )
        .await
    {
        return Err(Error(StatusCode::FORBIDDEN, "operation_not_permitted"));
    }
    if !state.hosted
        && let Some(origin) = headers.get("origin")
    {
        let origin = origin
            .to_str()
            .map_err(|_| Error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_origin"))?;
        if canonical_configured_origin(origin)
            .map_err(|_| Error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_origin"))?
            != state.canonical_origin
        {
            return Err(Error(StatusCode::FORBIDDEN, "origin_mismatch"));
        }
    }
    let source_peer = peer.as_ref().map(|Extension(ConnectInfo(peer))| {
        resolve_client_ip(*peer, &headers, &state.trusted_proxy_cidrs)
    });
    let source = admission::authority_source_digest(
        b"promote-owner",
        cred.device_id.as_bytes(),
        source_peer,
    );
    if !state.admissions.lock().await.admit(source) {
        return Err(Error(StatusCode::TOO_MANY_REQUESTS, "promotion_limited"));
    }
    admission::admit_durably(
        &state.db,
        admission::AdmissionOperation::PromoteOwner,
        source,
    )
    .await
    .map_err(|error| match error {
        admission::AdmissionError::Limited => {
            Error(StatusCode::TOO_MANY_REQUESTS, "promotion_limited")
        }
        admission::AdmissionError::Database(error) => database(error),
    })?;

    let mut tx = scope::begin(&state.db, cred.vault_id)
        .await
        .map_err(database)?;
    let vault = sqlx::query(
        "SELECT profile_fingerprint, key_epoch FROM vaults WHERE vault_id=$1 FOR UPDATE",
    )
    .bind(cred.vault_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(database)?;
    let caller = sqlx::query("SELECT d.role, d.key_epoch, d.profile_fingerprint FROM device_credentials c JOIN devices d ON d.vault_id=c.vault_id AND d.device_id=c.device_id WHERE c.token_digest=$1 AND c.vault_id=$2 AND c.device_id=$3 AND c.revoked_at IS NULL AND d.revoked_at IS NULL FOR UPDATE")
        .bind(&cred.token_digest).bind(cred.vault_id).bind(cred.device_id)
        .fetch_optional(&mut *tx).await.map_err(database)?
        .ok_or(Error(StatusCode::UNAUTHORIZED, "invalid_bearer"))?;
    crate::attachment_retention::withdraw_legacy_retention_readiness_on_connection(
        &mut tx,
        &headers,
        cred.vault_id,
        cred.device_id,
    )
    .await
    .map_err(database)?;
    let vault_epoch: i32 = vault.get("key_epoch");
    let vault_fingerprint: String = vault.get("profile_fingerprint");
    if caller.get::<i32, _>("key_epoch") != vault_epoch
        || caller.get::<String, _>("profile_fingerprint") != vault_fingerprint
        || i64::from(request.key_epoch) != i64::from(vault_epoch)
        || request.profile_fingerprint != vault_fingerprint
    {
        return Err(Error(StatusCode::CONFLICT, "stale_device_epoch"));
    }
    let eligible: bool = sqlx::query_scalar("SELECT NOT EXISTS(SELECT 1 FROM mcp_devices WHERE vault_id=$1 AND device_id=$2) AND NOT EXISTS(SELECT 1 FROM connector_devices WHERE vault_id=$1 AND device_id=$2) AND NOT EXISTS(SELECT 1 FROM mcp_operations WHERE vault_id=$1 AND worker_device_id=$2) AND NOT EXISTS(SELECT 1 FROM connector_operations WHERE vault_id=$1 AND worker_device_id=$2)")
        .bind(cred.vault_id).bind(cred.device_id).fetch_one(&mut *tx).await.map_err(database)?;
    if !eligible {
        return Err(Error(StatusCode::FORBIDDEN, "device_not_eligible"));
    }
    let admission_key: Option<Vec<u8>> = sqlx::query_scalar("SELECT admission_public_key FROM vault_admission_keys WHERE vault_id=$1 AND key_epoch=$2 AND profile_fingerprint=$3")
        .bind(cred.vault_id).bind(vault_epoch).bind(&vault_fingerprint)
        .fetch_optional(&mut *tx).await.map_err(database)?;
    let admission_key: [u8; 32] = admission_key
        .and_then(|key| key.try_into().ok())
        .ok_or(Error(StatusCode::CONFLICT, "admission_key_unavailable"))?;
    let credential_digest: [u8; 32] = cred
        .token_digest
        .as_slice()
        .try_into()
        .map_err(|_| Error(StatusCode::UNAUTHORIZED, "invalid_bearer"))?;
    let context = EnrollmentContext {
        purpose: EnrollmentPurpose::OwnerPromotion,
        canonical_origin: state.canonical_origin,
        vault_id: cred.vault_id,
        fingerprint,
        key_epoch: request.key_epoch,
        enrollment_id: Uuid::nil(),
        server_nonce: [0; 32],
        owner_transfer_public_key: [0; 32],
        recipient_transfer_public_key: [0; 32],
        recipient_signing_public_key: [0; 32],
        device_id: cred.device_id,
        credential_digest,
        role: CryptoEnrollmentRole::Owner,
    };
    if !verify_admission_signature(&admission_key, &context, &signature).unwrap_or(false) {
        return Err(Error(StatusCode::FORBIDDEN, "invalid_admission_proof"));
    }
    let caller_role: String = caller.get("role");
    let already_owner = caller_role == "owner";
    if !already_owner {
        if caller_role == "gateway" {
            sqlx::query("INSERT INTO device_capabilities(vault_id, device_id, simulator, capabilities) VALUES ($1, $2, FALSE, '{}'::jsonb) ON CONFLICT (vault_id, device_id) DO NOTHING")
                .bind(cred.vault_id).bind(cred.device_id).execute(&mut *tx).await.map_err(database)?;
        }
        sqlx::query("UPDATE devices SET role='owner' WHERE vault_id=$1 AND device_id=$2")
            .bind(cred.vault_id)
            .bind(cred.device_id)
            .execute(&mut *tx)
            .await
            .map_err(database)?;
    }
    tx.commit().await.map_err(database)?;
    Ok(Json(PromoteOwnerResponse {
        vault_id: cred.vault_id,
        device_id: cred.device_id,
        role: EnrollmentRole::Owner,
        already_owner,
    }))
}

fn database(error: sqlx::Error) -> Error {
    tracing::warn!(
        operation = "owner_promotion",
        kind = crate::api::database_error_kind(&error),
        "database operation failed"
    );
    Error(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable")
}

struct Error(StatusCode, &'static str);
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (self.0, Json(serde_json::json!({"error": self.1}))).into_response()
    }
}
