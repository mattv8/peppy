//! Connector login routes: owner-only proxies to the connector worker's `login_*` endpoints.
//!
//! Every response is `Cache-Control: no-store`. Logs carry only the route template, the status
//! and the latency; request fields, QR data, codes and account identifiers are never logged.

use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, Mutex, MutexGuard},
    time::Instant,
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, MatchedPath, Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header::CACHE_CONTROL},
    middleware::{self, Next},
    response::Response,
    routing::{get, post},
};
use peppy_domain::DeviceId;
use peppy_hosted_api::connectors::{
    CONNECTOR_BODY_MAX_BYTES, ConnectorWorkerLoginCancelRequest, ConnectorWorkerLoginInputRequest,
    ConnectorWorkerLoginStartRequest, ConnectorWorkerLoginStartResponse,
    ConnectorWorkerLoginStepsRequest, ConnectorWorkerLoginStepsResponse, LoginInputRequest,
    LoginStartRequest, LoginStartResponse, LoginSteps,
};
use serde::Deserialize;
use uuid::Uuid;

use super::worker::{ConnectorWorkerClient, WorkerPath, map_worker_error};
use crate::{
    api::{
        ApiError, ApiResult, ApiState, Operation, PeerAddress, Principal, authenticated,
        database_unavailable, owner, revalidate_principal,
    },
    live::LiveRateLimiter,
    scope,
};

/// Starts and inputs per device and per resolved address, per window.
const LOGIN_RATE_LIMIT: usize = 10;
/// Concurrent `steps` long polls allowed per vault.
const STEPS_POLLS_PER_VAULT: usize = 2;

const SQL_ENABLED_DEVICE: &str = "SELECT c.device_id FROM connector_devices c JOIN devices d ON d.vault_id=c.vault_id AND d.device_id=c.device_id WHERE c.vault_id=$1 AND c.cleanup_pending=FALSE AND d.revoked_at IS NULL ORDER BY c.created_at DESC LIMIT 1";

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route(
            "/v1/connectors/login/start",
            post(start).layer(DefaultBodyLimit::max(CONNECTOR_BODY_MAX_BYTES as usize)),
        )
        .route(
            "/v1/connectors/login/{login_id}/input",
            post(input).layer(DefaultBodyLimit::max(CONNECTOR_BODY_MAX_BYTES as usize)),
        )
        .route(
            "/v1/connectors/login/{login_id}/cancel",
            post(cancel).layer(DefaultBodyLimit::max(CONNECTOR_BODY_MAX_BYTES as usize)),
        )
        .route("/v1/connectors/login/{login_id}/steps", get(steps))
        .layer(middleware::from_fn(observe))
}

/// Marks every connector route `no-store` and logs its template, status and latency only.
pub(super) async fn observe(request: Request, next: Next) -> Response {
    let started = Instant::now();
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map_or("unmatched", MatchedPath::as_str)
        .to_owned();
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    tracing::info!(
        route = %route,
        status = response.status().as_u16(),
        latency_ms = started.elapsed().as_millis() as u64,
        "connector request"
    );
    response
}

/// The owner's authenticated context for one connector worker call.
pub(super) struct ConnectorContext {
    pub(super) worker: ConnectorWorkerClient,
    pub(super) vault: Uuid,
    pub(super) device: Uuid,
}

/// Authenticates an owner, then resolves the worker and the vault's enabled connector device.
pub(super) async fn connector_context(
    state: &ApiState,
    headers: &HeaderMap,
    operation: Operation,
) -> ApiResult<ConnectorContext> {
    let principal = authenticated(state, headers, operation).await?;
    owner(&principal)?;
    let worker = state.connector_worker.clone().ok_or(ApiError(
        StatusCode::SERVICE_UNAVAILABLE,
        "connector_unavailable",
    ))?;
    let device = enabled_device(state, &principal).await?;
    Ok(ConnectorContext {
        worker,
        vault: principal.vault,
        device,
    })
}

async fn enabled_device(state: &ApiState, principal: &Principal) -> ApiResult<Uuid> {
    let mut tx = scope::begin(&state.db, principal.vault)
        .await
        .map_err(|error| database_unavailable(&error, "connector_device_begin"))?;
    if revalidate_principal(&mut tx, principal).await? != "owner" {
        return Err(ApiError(StatusCode::FORBIDDEN, "owner_required"));
    }
    let device: Option<Uuid> = sqlx::query_scalar(SQL_ENABLED_DEVICE)
        .bind(principal.vault)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| database_unavailable(&error, "connector_device_query"))?;
    tx.commit()
        .await
        .map_err(|error| database_unavailable(&error, "connector_device_commit"))?;
    device.ok_or(ApiError(StatusCode::CONFLICT, "connector_not_enabled"))
}

/// Limits starts and inputs separately, per device and per resolved address.
pub(super) fn admit_login_attempt(
    limiter: &Mutex<LiveRateLimiter>,
    device: Uuid,
    peer: Option<IpAddr>,
) -> ApiResult<()> {
    if lock(limiter).allow(DeviceId(device), peer) {
        Ok(())
    } else {
        Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "connector_login_rate_limited",
        ))
    }
}

#[derive(Clone)]
pub(in crate::api) struct ConnectorLoginState {
    start_limiter: Arc<Mutex<LiveRateLimiter>>,
    input_limiter: Arc<Mutex<LiveRateLimiter>>,
    steps_polls: Arc<Mutex<HashMap<Uuid, usize>>>,
}

impl ConnectorLoginState {
    pub(in crate::api) fn new() -> Self {
        Self {
            start_limiter: Arc::new(Mutex::new(LiveRateLimiter::with_limit(LOGIN_RATE_LIMIT))),
            input_limiter: Arc::new(Mutex::new(LiveRateLimiter::with_limit(LOGIN_RATE_LIMIT))),
            steps_polls: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

/// Counts open `steps` long polls per vault. The slot is released on drop.
struct PollSlot(Arc<Mutex<HashMap<Uuid, usize>>>, Uuid);

impl PollSlot {
    fn acquire(polls: &Arc<Mutex<HashMap<Uuid, usize>>>, vault: Uuid) -> ApiResult<Self> {
        let mut counts = lock(polls);
        let open = counts.entry(vault).or_insert(0);
        if *open >= STEPS_POLLS_PER_VAULT {
            return Err(ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "connector_login_polls_busy",
            ));
        }
        *open += 1;
        Ok(Self(Arc::clone(polls), vault))
    }
}

impl Drop for PollSlot {
    fn drop(&mut self) {
        let mut polls = lock(&self.0);
        if let Some(open) = polls.get_mut(&self.1) {
            *open = open.saturating_sub(1);
            if *open == 0 {
                polls.remove(&self.1);
            }
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

async fn start(
    State(state): State<ApiState>,
    headers: HeaderMap,
    PeerAddress(peer): PeerAddress,
    Json(body): Json<LoginStartRequest>,
) -> ApiResult<Json<LoginStartResponse>> {
    let context = connector_context(&state, &headers, Operation::Publish).await?;
    admit_login_attempt(&state.connector_login.start_limiter, context.device, peer)?;
    let response: ConnectorWorkerLoginStartResponse = context
        .worker
        .post(
            WorkerPath::LoginStart,
            &ConnectorWorkerLoginStartRequest {
                vault_id: context.vault,
                device_id: context.device,
                network: body.network,
                flow: body.flow,
            },
        )
        .await
        .map_err(map_worker_error)?;
    Ok(Json(LoginStartResponse {
        login_id: response.login_id,
    }))
}

async fn input(
    State(state): State<ApiState>,
    headers: HeaderMap,
    PeerAddress(peer): PeerAddress,
    Path(login_id): Path<Uuid>,
    Json(body): Json<LoginInputRequest>,
) -> ApiResult<StatusCode> {
    let context = connector_context(&state, &headers, Operation::Publish).await?;
    admit_login_attempt(&state.connector_login.input_limiter, context.device, peer)?;
    context
        .worker
        .post_no_content(
            WorkerPath::LoginInput,
            &ConnectorWorkerLoginInputRequest {
                vault_id: context.vault,
                device_id: context.device,
                login_id,
                fields: body.fields,
            },
        )
        .await
        .map_err(map_worker_error)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn cancel(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(login_id): Path<Uuid>,
    _body: Bytes,
) -> ApiResult<StatusCode> {
    let context = connector_context(&state, &headers, Operation::Revoke).await?;
    context
        .worker
        .post_no_content(
            WorkerPath::LoginCancel,
            &ConnectorWorkerLoginCancelRequest {
                vault_id: context.vault,
                device_id: context.device,
                login_id,
            },
        )
        .await
        .map_err(map_worker_error)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct StepsQuery {
    #[serde(default)]
    after: u64,
}

async fn steps(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path(login_id): Path<Uuid>,
    Query(query): Query<StepsQuery>,
) -> ApiResult<Json<LoginSteps>> {
    let context = connector_context(&state, &headers, Operation::Read).await?;
    let _slot = PollSlot::acquire(&state.connector_login.steps_polls, context.vault)?;
    let response: ConnectorWorkerLoginStepsResponse = context
        .worker
        .post(
            WorkerPath::LoginSteps,
            &ConnectorWorkerLoginStepsRequest {
                vault_id: context.vault,
                device_id: context.device,
                login_id,
                after: query.after,
            },
        )
        .await
        .map_err(map_worker_error)?;
    Ok(Json(LoginSteps {
        steps: response.steps,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poll_slots_are_isolated_and_released_on_drop() {
        let first = ConnectorLoginState::new();
        let second = ConnectorLoginState::new();
        let vault = Uuid::new_v4();
        let slot = PollSlot::acquire(&first.steps_polls, vault).unwrap();
        let other = PollSlot::acquire(&first.steps_polls, vault).unwrap();
        assert!(PollSlot::acquire(&first.steps_polls, vault).is_err());
        assert!(PollSlot::acquire(&second.steps_polls, vault).is_ok());
        drop(slot);
        assert!(PollSlot::acquire(&first.steps_polls, vault).is_ok());
        drop(other);
        assert!(lock(&first.steps_polls).is_empty());
    }
}
