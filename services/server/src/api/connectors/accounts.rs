//! Connector account routes: owner-only proxies to the connector worker's `accounts` and `logout`.

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode},
    middleware,
    routing::{get, post},
};
use peppy_hosted_api::connectors::{
    CONNECTOR_BODY_MAX_BYTES, ConnectorAccountList, ConnectorWorkerAccountsRequest,
    ConnectorWorkerAccountsResponse, ConnectorWorkerLogoutRequest,
};

use super::{
    login::{connector_context, observe},
    worker::{WorkerPath, map_worker_error},
};
use crate::api::{ApiResult, ApiState, Operation};

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/v1/connectors/accounts", get(accounts))
        .route(
            "/v1/connectors/accounts/{network}/{account_id}/logout",
            post(logout).layer(DefaultBodyLimit::max(CONNECTOR_BODY_MAX_BYTES as usize)),
        )
        .layer(middleware::from_fn(observe))
}

async fn accounts(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> ApiResult<Json<ConnectorAccountList>> {
    let context = connector_context(&state, &headers, Operation::Read).await?;
    let response: ConnectorWorkerAccountsResponse = context
        .worker
        .post(
            WorkerPath::Accounts,
            &ConnectorWorkerAccountsRequest {
                vault_id: context.vault,
                device_id: context.device,
            },
        )
        .await
        .map_err(map_worker_error)?;
    Ok(Json(ConnectorAccountList {
        accounts: response.accounts,
    }))
}

async fn logout(
    State(state): State<ApiState>,
    headers: HeaderMap,
    Path((network, account_id)): Path<(String, String)>,
    _body: Bytes,
) -> ApiResult<StatusCode> {
    let context = connector_context(&state, &headers, Operation::Revoke).await?;
    context
        .worker
        .post_no_content(
            WorkerPath::Logout,
            &ConnectorWorkerLogoutRequest {
                vault_id: context.vault,
                device_id: context.device,
                network,
                account_id,
            },
        )
        .await
        .map_err(map_worker_error)?;
    Ok(StatusCode::NO_CONTENT)
}
