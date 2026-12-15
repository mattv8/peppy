//! Device-authenticated diagnostic grant delegation.

use axum::{
    Json,
    body::Bytes,
    extract::{FromRequest, Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use peppy_hosted_api::diagnostics::{DiagnosticsGrantRequest, GRANT_ROUTE, error_codes};

use super::{ApiError, ApiState, DeviceDiagnosticsGrantError, access_principal, auth_with_mode};

pub(super) async fn device_diagnostics_grant(
    State(state): State<ApiState>,
    request: Request,
) -> Response {
    let principal = match auth_with_mode(&state, request.headers()).await {
        Ok(principal) => principal,
        Err(error) => return error.into_response(),
    };
    // Extract only after authentication; the route-local limit still applies.
    let body = match Bytes::from_request(request, &state).await {
        Ok(body) => body,
        Err(error) => return error.into_response(),
    };
    let request: DiagnosticsGrantRequest = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(_) => {
            return ApiError(StatusCode::BAD_REQUEST, error_codes::INVALID_REQUEST).into_response();
        }
    };
    match state
        .policy
        .device_diagnostics_grant(access_principal(&principal), request)
        .await
    {
        Ok(grant) => ([(header::CACHE_CONTROL, "no-store")], Json(grant)).into_response(),
        Err(DeviceDiagnosticsGrantError::RateLimited { retry_after_secs }) => (
            [(header::RETRY_AFTER, retry_after_secs.to_string())],
            ApiError(StatusCode::TOO_MANY_REQUESTS, error_codes::RATE_LIMITED),
        )
            .into_response(),
        Err(DeviceDiagnosticsGrantError::Unsupported) => {
            ApiError(StatusCode::NOT_IMPLEMENTED, error_codes::UNSUPPORTED).into_response()
        }
        Err(DeviceDiagnosticsGrantError::InvalidRequest) => {
            ApiError(StatusCode::BAD_REQUEST, error_codes::INVALID_REQUEST).into_response()
        }
        Err(DeviceDiagnosticsGrantError::Forbidden) => {
            ApiError(StatusCode::FORBIDDEN, error_codes::FORBIDDEN).into_response()
        }
        Err(DeviceDiagnosticsGrantError::Unavailable) => {
            tracing::warn!(
                route = GRANT_ROUTE,
                error_class = "device_diagnostics_grant_callback_unavailable",
                "device diagnostics grant callback failed"
            );
            ApiError(StatusCode::SERVICE_UNAVAILABLE, error_codes::UNAVAILABLE).into_response()
        }
    }
}
