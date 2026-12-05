//! Internal worker HTTP API (`/internal/connector/*`, server → worker only).
//!
//! Every route needs the control bearer, compared in constant time; bodies are capped at 64 KiB
//! and parsed strictly after authorization. The service behind the router owns all state.

use std::{
    fs,
    future::Future,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::Arc,
    time::Duration,
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use peppy_hosted_api::connectors::{
    ConnectorWorkerAccountsRequest, ConnectorWorkerAccountsResponse,
    ConnectorWorkerActivateRequest, ConnectorWorkerActivateResponse, ConnectorWorkerCancelRequest,
    ConnectorWorkerCompleteRequest, ConnectorWorkerCompleteResponse, ConnectorWorkerEmptyRequest,
    ConnectorWorkerLoginCancelRequest, ConnectorWorkerLoginInputRequest,
    ConnectorWorkerLoginStartRequest, ConnectorWorkerLoginStartResponse,
    ConnectorWorkerLoginStepsRequest, ConnectorWorkerLoginStepsResponse,
    ConnectorWorkerLogoutRequest, ConnectorWorkerNetworksResponse, ConnectorWorkerPrepareRequest,
    ConnectorWorkerPrepareResponse, ConnectorWorkerRevokeRequest, ConnectorWorkerStatusRequest,
    ConnectorWorkerStatusResponse,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::json;

use crate::login::{LoginError, STEPS_WAIT_MAX};

/// Body cap for every internal route.
pub const BODY_MAX_BYTES: usize = 64 * 1024;
/// Upper bound on the control token file; a valid token is 32+ bytes of text.
const TOKEN_FILE_MAX_BYTES: u64 = 4096;
const TOKEN_MIN_BYTES: usize = 32;

/// Failure from the worker service, mapped to HTTP by [`service_error_response`].
#[derive(Debug)]
pub enum ServiceError {
    Login(LoginError),
    Rejected {
        status: StatusCode,
        code: &'static str,
    },
    Unavailable,
}

pub type ServiceResult<T> = Result<T, ServiceError>;

/// Behaviour behind the internal routes. The HTTP layer only authenticates and maps shapes.
pub trait ConnectorService: Send + Sync + 'static {
    fn networks(
        &self,
        request: ConnectorWorkerEmptyRequest,
    ) -> impl Future<Output = ServiceResult<ConnectorWorkerNetworksResponse>> + Send;
    fn prepare(
        &self,
        request: ConnectorWorkerPrepareRequest,
    ) -> impl Future<Output = ServiceResult<ConnectorWorkerPrepareResponse>> + Send;
    fn activate(
        &self,
        request: ConnectorWorkerActivateRequest,
    ) -> impl Future<Output = ServiceResult<ConnectorWorkerActivateResponse>> + Send;
    fn complete(
        &self,
        request: ConnectorWorkerCompleteRequest,
    ) -> impl Future<Output = ServiceResult<ConnectorWorkerCompleteResponse>> + Send;
    fn cancel(
        &self,
        request: ConnectorWorkerCancelRequest,
    ) -> impl Future<Output = ServiceResult<()>> + Send;
    fn status(
        &self,
        request: ConnectorWorkerStatusRequest,
    ) -> impl Future<Output = ServiceResult<ConnectorWorkerStatusResponse>> + Send;
    fn revoke(
        &self,
        request: ConnectorWorkerRevokeRequest,
    ) -> impl Future<Output = ServiceResult<()>> + Send;
    fn login_start(
        &self,
        request: ConnectorWorkerLoginStartRequest,
    ) -> impl Future<Output = ServiceResult<ConnectorWorkerLoginStartResponse>> + Send;
    fn login_input(
        &self,
        request: ConnectorWorkerLoginInputRequest,
    ) -> impl Future<Output = ServiceResult<()>> + Send;
    fn login_cancel(
        &self,
        request: ConnectorWorkerLoginCancelRequest,
    ) -> impl Future<Output = ServiceResult<()>> + Send;
    /// `wait` is always [`STEPS_WAIT_MAX`] from the HTTP layer; the service long-polls up to it.
    fn login_steps(
        &self,
        request: ConnectorWorkerLoginStepsRequest,
        wait: Duration,
    ) -> impl Future<Output = ServiceResult<ConnectorWorkerLoginStepsResponse>> + Send;
    fn accounts(
        &self,
        request: ConnectorWorkerAccountsRequest,
    ) -> impl Future<Output = ServiceResult<ConnectorWorkerAccountsResponse>> + Send;
    fn logout(
        &self,
        request: ConnectorWorkerLogoutRequest,
    ) -> impl Future<Output = ServiceResult<()>> + Send;
}

/// The control bearer. Debug output never prints the secret.
#[derive(Clone)]
pub struct ControlToken(Arc<str>);

impl ControlToken {
    pub fn new(token: String) -> Self {
        Self(Arc::from(token.trim()))
    }
}

impl std::fmt::Debug for ControlToken {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ControlToken(<redacted>)")
    }
}

/// Reads the control token: no symlinks, owner-only regular file, bounded size, at least 32 bytes.
pub fn load_control_token(path: &Path) -> io::Result<ControlToken> {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    peppy_worker_custody::validate_private_file(&file)?;
    let mut bytes = Vec::new();
    (&mut file)
        .take(TOKEN_FILE_MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > TOKEN_FILE_MAX_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "control token too large",
        ));
    }
    let token = String::from_utf8(bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid control token"))?;
    if token.trim().len() < TOKEN_MIN_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid control token",
        ));
    }
    Ok(ControlToken::new(token))
}

struct AppState<S> {
    service: Arc<S>,
    token: ControlToken,
}

impl<S> Clone for AppState<S> {
    fn clone(&self) -> Self {
        Self {
            service: self.service.clone(),
            token: self.token.clone(),
        }
    }
}

/// Builds the internal router. Unknown paths fall through to 404.
pub fn router<S: ConnectorService>(service: S, token: ControlToken) -> Router {
    Router::new()
        .route("/healthz", axum::routing::get(|| async { "ok" }))
        .route("/internal/connector/networks", post(networks::<S>))
        .route("/internal/connector/prepare", post(prepare::<S>))
        .route("/internal/connector/activate", post(activate::<S>))
        .route("/internal/connector/complete", post(complete::<S>))
        .route("/internal/connector/cancel", post(cancel::<S>))
        .route("/internal/connector/status", post(status::<S>))
        .route("/internal/connector/revoke", post(revoke::<S>))
        .route("/internal/connector/login_start", post(login_start::<S>))
        .route("/internal/connector/login_input", post(login_input::<S>))
        .route("/internal/connector/login_cancel", post(login_cancel::<S>))
        .route("/internal/connector/login_steps", post(login_steps::<S>))
        .route("/internal/connector/accounts", post(accounts::<S>))
        .route("/internal/connector/logout", post(logout::<S>))
        .layer(DefaultBodyLimit::max(BODY_MAX_BYTES))
        .with_state(AppState {
            service: Arc::new(service),
            token,
        })
}

/// A refusal before the service runs: status plus the stable error code.
type Refusal = (StatusCode, &'static str);

fn authorized(headers: &HeaderMap, token: &ControlToken) -> Result<(), Refusal> {
    let supplied = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or((StatusCode::UNAUTHORIZED, "unauthorized"))?;
    if constant_time_eq(supplied.as_bytes(), token.0.as_bytes()) {
        Ok(())
    } else {
        Err((StatusCode::UNAUTHORIZED, "unauthorized"))
    }
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .fold(0_u8, |difference, (a, b)| difference | (a ^ b))
            == 0
}

fn parse<T: DeserializeOwned>(body: &[u8]) -> Result<T, Refusal> {
    serde_json::from_slice(body).map_err(|_| (StatusCode::BAD_REQUEST, "invalid_request"))
}

fn error_response(status: StatusCode, code: &'static str) -> Response {
    (status, Json(json!({ "code": code }))).into_response()
}

fn service_error_response(error: ServiceError) -> Response {
    match error {
        ServiceError::Login(LoginError::Busy) => {
            error_response(StatusCode::CONFLICT, "login_active")
        }
        ServiceError::Login(LoginError::NotFound) => {
            error_response(StatusCode::NOT_FOUND, "login_not_found")
        }
        ServiceError::Login(LoginError::Finished) => {
            error_response(StatusCode::CONFLICT, "login_finished")
        }
        ServiceError::Login(LoginError::Sequence) => {
            error_response(StatusCode::CONFLICT, "login_step_order")
        }
        ServiceError::Rejected { status, code } => error_response(status, code),
        ServiceError::Unavailable => error_response(StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
    }
}

fn json_response<T: Serialize>(value: T) -> Response {
    Json(value).into_response()
}

/// Shared pipeline: authorize, then parse strictly, then run the service call.
async fn dispatch<S, Req, Fut, Out>(
    state: &AppState<S>,
    headers: &HeaderMap,
    body: &[u8],
    run: impl FnOnce(Arc<S>, Req) -> Fut,
) -> Response
where
    S: ConnectorService,
    Req: DeserializeOwned,
    Fut: Future<Output = ServiceResult<Out>>,
    Out: IntoResponse,
{
    if let Err((status, code)) = authorized(headers, &state.token) {
        return error_response(status, code);
    }
    let request = match parse::<Req>(body) {
        Ok(request) => request,
        Err((status, code)) => return error_response(status, code),
    };
    match run(state.service.clone(), request).await {
        Ok(output) => output.into_response(),
        Err(error) => service_error_response(error),
    }
}

/// Maps a no-content service result to 204.
struct NoContent;

impl IntoResponse for NoContent {
    fn into_response(self) -> Response {
        StatusCode::NO_CONTENT.into_response()
    }
}

macro_rules! unit_route {
    ($name:ident, $request:ty, $method:ident) => {
        async fn $name<S: ConnectorService>(
            State(state): State<AppState<S>>,
            headers: HeaderMap,
            body: Bytes,
        ) -> Response {
            dispatch(
                &state,
                &headers,
                &body,
                |service, request: $request| async move {
                    service.$method(request).await.map(|()| NoContent)
                },
            )
            .await
        }
    };
}

macro_rules! json_route {
    ($name:ident, $request:ty, $method:ident) => {
        async fn $name<S: ConnectorService>(
            State(state): State<AppState<S>>,
            headers: HeaderMap,
            body: Bytes,
        ) -> Response {
            dispatch(
                &state,
                &headers,
                &body,
                |service, request: $request| async move {
                    service.$method(request).await.map(json_response)
                },
            )
            .await
        }
    };
}

json_route!(networks, ConnectorWorkerEmptyRequest, networks);
json_route!(prepare, ConnectorWorkerPrepareRequest, prepare);
json_route!(activate, ConnectorWorkerActivateRequest, activate);
json_route!(complete, ConnectorWorkerCompleteRequest, complete);
unit_route!(cancel, ConnectorWorkerCancelRequest, cancel);
json_route!(status, ConnectorWorkerStatusRequest, status);
unit_route!(revoke, ConnectorWorkerRevokeRequest, revoke);
json_route!(login_start, ConnectorWorkerLoginStartRequest, login_start);
unit_route!(login_input, ConnectorWorkerLoginInputRequest, login_input);
unit_route!(
    login_cancel,
    ConnectorWorkerLoginCancelRequest,
    login_cancel
);
json_route!(accounts, ConnectorWorkerAccountsRequest, accounts);
unit_route!(logout, ConnectorWorkerLogoutRequest, logout);

async fn login_steps<S: ConnectorService>(
    State(state): State<AppState<S>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    dispatch(
        &state,
        &headers,
        &body,
        |service, request: ConnectorWorkerLoginStepsRequest| async move {
            service
                .login_steps(request, STEPS_WAIT_MAX)
                .await
                .map(json_response)
        },
    )
    .await
}
