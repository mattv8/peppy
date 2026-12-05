//! The worker's internal API behind `http::router`: enrollment, the single vault binding, device
//! matching, the login relay to the bridge, and revocation.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use axum::http::StatusCode;
use peppy_hosted_api::connectors::{
    ConnectorWorkerAccountsRequest, ConnectorWorkerAccountsResponse,
    ConnectorWorkerActivateRequest, ConnectorWorkerActivateResponse, ConnectorWorkerCancelRequest,
    ConnectorWorkerCompleteRequest, ConnectorWorkerCompleteResponse, ConnectorWorkerEmptyRequest,
    ConnectorWorkerLoginCancelRequest, ConnectorWorkerLoginInputRequest,
    ConnectorWorkerLoginStartRequest, ConnectorWorkerLoginStartResponse,
    ConnectorWorkerLoginStepsRequest, ConnectorWorkerLoginStepsResponse,
    ConnectorWorkerLogoutRequest, ConnectorWorkerNetworksResponse, ConnectorWorkerPrepareRequest,
    ConnectorWorkerPrepareResponse, ConnectorWorkerRevokeRequest, ConnectorWorkerStatusRequest,
    ConnectorWorkerStatusResponse, LoginStepEntry,
};
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::{
    bridge::{BridgeOpError, BridgeSupervisor},
    bridge_protocol::{LOGIN_FIELD_VALUE_MAX_CHARS, LOGIN_FIELDS_MAX},
    config::WorkerConfig,
    enrollment::{EnrollmentError, EnrollmentManager},
    http::{BODY_MAX_BYTES, ConnectorService, ServiceError, ServiceResult},
    registry::ConnectorRegistry,
    runtime::{RuntimeError, VaultRuntime, network_descriptor_view},
};

/// The worker service. One vault binding per worker; the bridge is worker-level.
pub struct ConnectorWorker {
    enrollments: Mutex<EnrollmentManager>,
    registry: Arc<ConnectorRegistry>,
    bridge: Arc<BridgeSupervisor>,
}

impl ConnectorWorker {
    pub fn new(
        config: WorkerConfig,
        bridge: Arc<BridgeSupervisor>,
        registry: Arc<ConnectorRegistry>,
    ) -> Self {
        Self {
            enrollments: Mutex::new(EnrollmentManager::new(config)),
            registry,
            bridge,
        }
    }

    /// The bound runtime, only when both the vault and the device match.
    async fn bound(&self, vault_id: Uuid, device_id: Uuid) -> ServiceResult<Arc<VaultRuntime>> {
        self.registry
            .get(vault_id, device_id)
            .await
            .ok_or_else(not_found)
    }

    /// Refuses enrollment of a vault while a different vault is bound.
    async fn refuse_other_vault(&self, vault_id: Uuid) -> ServiceResult<()> {
        match self.registry.bound().await {
            Some(bound) if bound.vault_id().0 != vault_id => Err(in_use()),
            _ => Ok(()),
        }
    }
}

fn not_found() -> ServiceError {
    ServiceError::Rejected {
        status: StatusCode::NOT_FOUND,
        code: "connector_not_found",
    }
}

fn in_use() -> ServiceError {
    ServiceError::Rejected {
        status: StatusCode::CONFLICT,
        code: "connector_in_use",
    }
}

fn invalid(code: &'static str) -> ServiceError {
    ServiceError::Rejected {
        status: StatusCode::BAD_REQUEST,
        code,
    }
}

fn bridge_error(error: BridgeOpError) -> ServiceError {
    match error {
        BridgeOpError::Login(error) => ServiceError::Login(error),
        BridgeOpError::Unavailable | BridgeOpError::Bridge(_) => ServiceError::Unavailable,
    }
}

fn runtime_error(error: RuntimeError) -> ServiceError {
    match error {
        RuntimeError::InUse => in_use(),
        RuntimeError::NotFound => not_found(),
        _ => ServiceError::Unavailable,
    }
}

fn enrollment_error(error: EnrollmentError) -> ServiceError {
    match error {
        EnrollmentError::Runtime(error) => runtime_error(error),
        EnrollmentError::Invalid | EnrollmentError::Enrollment(_) => invalid("enrollment_invalid"),
    }
}

/// Field count and value length bounds match the bridge protocol, so bad input never reaches Go.
fn login_input_valid(fields: &BTreeMap<String, String>) -> bool {
    fields.len() <= LOGIN_FIELDS_MAX
        && fields
            .values()
            .all(|value| value.chars().count() <= LOGIN_FIELD_VALUE_MAX_CHARS)
}

/// The longest prefix of `steps` whose serialized poll response fits the body limit. The next poll
/// resumes after the last returned `seq`, so nothing is skipped.
pub fn fit_login_steps(steps: Vec<LoginStepEntry>) -> Vec<LoginStepEntry> {
    const EMPTY_RESPONSE: usize = r#"{"steps":[]}"#.len();
    let mut total = EMPTY_RESPONSE;
    let mut fitted = 0;
    for step in &steps {
        let Ok(bytes) = serde_json::to_vec(step) else {
            break;
        };
        let separator = usize::from(fitted > 0);
        if total + separator + bytes.len() > BODY_MAX_BYTES {
            break;
        }
        total += separator + bytes.len();
        fitted += 1;
    }
    steps.into_iter().take(fitted).collect()
}

impl ConnectorService for ConnectorWorker {
    async fn networks(
        &self,
        _: ConnectorWorkerEmptyRequest,
    ) -> ServiceResult<ConnectorWorkerNetworksResponse> {
        let networks = self
            .bridge
            .networks()
            .await
            .into_iter()
            .map(network_descriptor_view)
            .collect();
        Ok(ConnectorWorkerNetworksResponse { networks })
    }

    async fn prepare(
        &self,
        request: ConnectorWorkerPrepareRequest,
    ) -> ServiceResult<ConnectorWorkerPrepareResponse> {
        self.refuse_other_vault(request.vault_id).await?;
        self.enrollments
            .lock()
            .await
            .prepare(request)
            .map_err(enrollment_error)
    }

    async fn activate(
        &self,
        request: ConnectorWorkerActivateRequest,
    ) -> ServiceResult<ConnectorWorkerActivateResponse> {
        self.enrollments
            .lock()
            .await
            .activate(request)
            .map_err(enrollment_error)
    }

    async fn complete(
        &self,
        request: ConnectorWorkerCompleteRequest,
    ) -> ServiceResult<ConnectorWorkerCompleteResponse> {
        // Eligibility and installation run under the enrollment lock and the registry lock.
        let runtime = {
            let mut enrollments = self.enrollments.lock().await;
            self.registry
                .complete(&mut enrollments, request)
                .await
                .map_err(enrollment_error)?
        };
        let networks = self
            .bridge
            .networks()
            .await
            .into_iter()
            .map(|network| network.id)
            .collect();
        Ok(ConnectorWorkerCompleteResponse {
            device_id: runtime.device_id().0,
            networks,
        })
    }

    async fn cancel(&self, request: ConnectorWorkerCancelRequest) -> ServiceResult<()> {
        self.enrollments.lock().await.cancel(request);
        Ok(())
    }

    async fn status(
        &self,
        request: ConnectorWorkerStatusRequest,
    ) -> ServiceResult<ConnectorWorkerStatusResponse> {
        let runtime = self.bound(request.vault_id, request.device_id).await?;
        Ok(runtime.status(&self.bridge).await)
    }

    /// An unbound pair is cleaned and fenced rather than refused, so a stale revoke still lands.
    async fn revoke(&self, request: ConnectorWorkerRevokeRequest) -> ServiceResult<()> {
        let mut enrollments = self.enrollments.lock().await;
        self.registry
            .revoke(&mut enrollments, request.vault_id, request.device_id)
            .await
            .map_err(runtime_error)
    }

    async fn login_start(
        &self,
        request: ConnectorWorkerLoginStartRequest,
    ) -> ServiceResult<ConnectorWorkerLoginStartResponse> {
        let login_id = self
            .registry
            .admit_login(request.vault_id, request.device_id, |runtime| async move {
                runtime
                    .admit_registered_login(
                        &request.network,
                        self.bridge.login_start(&request.network, &request.flow),
                    )
                    .await
                    .ok_or(ServiceError::Unavailable)?
                    .map_err(bridge_error)
            })
            .await
            .ok_or_else(not_found)??;
        Ok(ConnectorWorkerLoginStartResponse { login_id })
    }

    async fn login_input(&self, request: ConnectorWorkerLoginInputRequest) -> ServiceResult<()> {
        self.registry
            .admit_login(request.vault_id, request.device_id, |runtime| async move {
                if !login_input_valid(&request.fields) {
                    return Err(invalid("login_input_invalid"));
                }
                let network = self
                    .bridge
                    .login_network(request.login_id)
                    .map_err(ServiceError::Login)?;
                runtime
                    .admit_registered_login(
                        &network,
                        self.bridge.login_input(request.login_id, request.fields),
                    )
                    .await
                    .ok_or(ServiceError::Unavailable)?
                    .map_err(bridge_error)
            })
            .await
            .ok_or_else(not_found)?
    }

    async fn login_cancel(&self, request: ConnectorWorkerLoginCancelRequest) -> ServiceResult<()> {
        self.bound(request.vault_id, request.device_id).await?;
        self.bridge
            .login_cancel(request.login_id)
            .await
            .map_err(bridge_error)
    }

    async fn login_steps(
        &self,
        request: ConnectorWorkerLoginStepsRequest,
        wait: Duration,
    ) -> ServiceResult<ConnectorWorkerLoginStepsResponse> {
        self.bound(request.vault_id, request.device_id).await?;
        let after = u32::try_from(request.after).map_err(|_| invalid("invalid_request"))?;
        let frames = self
            .bridge
            .login_steps(request.login_id, after, wait)
            .await
            .map_err(bridge_error)?;
        let entries: Vec<LoginStepEntry> = frames
            .into_iter()
            .map(|frame| LoginStepEntry {
                seq: frame.step_seq,
                step: frame.step,
            })
            .collect();
        let available = entries.len();
        let steps = fit_login_steps(entries);
        if steps.is_empty() && available > 0 {
            // The first step alone exceeds the body limit, so no poll can make progress.
            tracing::warn!(category = "login", "login step exceeds the response limit");
            return Err(ServiceError::Unavailable);
        }
        Ok(ConnectorWorkerLoginStepsResponse { steps })
    }

    async fn accounts(
        &self,
        request: ConnectorWorkerAccountsRequest,
    ) -> ServiceResult<ConnectorWorkerAccountsResponse> {
        let runtime = self.bound(request.vault_id, request.device_id).await?;
        Ok(ConnectorWorkerAccountsResponse {
            accounts: runtime.accounts().await,
        })
    }

    async fn logout(&self, request: ConnectorWorkerLogoutRequest) -> ServiceResult<()> {
        self.bound(request.vault_id, request.device_id).await?;
        self.bridge
            .logout(&request.network, &request.account_id)
            .await
            .map_err(bridge_error)
    }
}
