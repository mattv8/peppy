//! Attachment-retention negotiation with the hosted gateway. Shared by the MCP runtime and the
//! connector worker, which both run it at the start of each sync pass.
use std::time::{Duration, SystemTime};

use peppy_client_core::{
    AttachmentUseKind, AttachmentUseOperationKind, AttachmentUseResponse, AttachmentUseState,
    Client, PendingAttachmentUseOperation,
};
use peppy_domain::{AttachmentId, DeviceId};
use peppy_hosted_api::attachments::{
    ATTACHMENT_RETENTION_PROTOCOL_HEADER, ATTACHMENT_RETENTION_PROTOCOL_VERSION,
    AttachmentUseKind as HostedKind, AttachmentUseResponse as HostedResponse,
    AttachmentUseState as HostedState, RegisterAttachmentUseRequest, ReleaseAttachmentUseRequest,
    RetentionCapabilityRequest,
};
use serde::de::DeserializeOwned;
use thiserror::Error;

use crate::{HttpTransport, read_bounded_body};

const MAX_RETENTION_PREPARATION_PASSES: usize = 8;

/// How long a cached `Unsupported` verdict survives before the next pass re-probes the server.
/// Bounds a legacy verdict observed against a pre-retention server build (or during a rolling
/// deploy with mixed versions) so it cannot keep the retention protocol disabled for the process
/// lifetime once the server catches up.
const UNSUPPORTED_REPROBE_TTL: Duration = Duration::from_secs(60 * 60);

/// Why retention negotiation stopped. `Transport` covers network, status and decoding failures
/// that a later sync pass may retry; `Core` covers local client-core failures.
#[derive(Debug, Error)]
pub enum RetentionError {
    #[error("retention negotiation transport failed")]
    Transport,
    #[error("retention negotiation client-core operation failed")]
    Core,
}

/// Per-runtime attachment-retention negotiation state. Once the initial handshake completes,
/// steady-state passes skip the `cleanup_ready: false` PUT and only reconcile when core reports
/// pending retention preparation work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RetentionNegotiationState {
    #[default]
    Pending,
    Unsupported,
    Ready,
}

/// Cached per-runtime capability negotiation state across sync passes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorkerCapabilityState {
    pub retention: RetentionNegotiationState,
    /// The compaction probe completed; 403–405 also count, so this does not imply acceptance.
    pub compaction_declared: bool,
    /// When the `Unsupported` verdict was first observed; `None` in every other state. Bounds a
    /// cached legacy verdict so it cannot outlive the server build it was observed against: once
    /// it is older than `UNSUPPORTED_REPROBE_TTL` the next pass downgrades back to `Pending` and
    /// re-probes the endpoint, healing a transient 404/405 seen during a deploy window.
    pub unsupported_probed_at: Option<SystemTime>,
}

async fn blocking_core<T: Send + 'static>(
    client: &Client,
    f: impl FnOnce(Client) -> Result<T, peppy_client_core::Error> + Send + 'static,
) -> Result<T, RetentionError> {
    let client = client.clone();
    tokio::task::spawn_blocking(move || f(client))
        .await
        .map_err(|_| RetentionError::Core)?
        .map_err(|_| RetentionError::Core)
}

/// Negotiates attachment retention and compaction support with the gateway and returns whether
/// the retention protocol is enabled for this client.
pub async fn negotiate(
    transport: &HttpTransport,
    client: &Client,
    credential: &str,
) -> Result<bool, RetentionError> {
    let mut state = WorkerCapabilityState::default();
    negotiate_if_needed(transport, client, credential, &mut state).await
}

/// Negotiates attachment retention and compaction support only as needed for the cached
/// `state`, avoiding redundant steady-state capability PUT/POST requests.
pub async fn negotiate_if_needed(
    transport: &HttpTransport,
    client: &Client,
    credential: &str,
    state: &mut WorkerCapabilityState,
) -> Result<bool, RetentionError> {
    match state.retention {
        RetentionNegotiationState::Pending => {
            let capability = RetentionCapabilityRequest {
                protocol_version: RetentionCapabilityRequest::VERSION,
                cleanup_ready: false,
            };
            let response = transport
                .client()
                .put(format!(
                    "{}/v1/devices/self/retention-capability",
                    transport.origin()
                ))
                .bearer_auth(credential)
                .json(&capability)
                .send()
                .await
                .map_err(|_| RetentionError::Transport)?;
            if matches!(
                response.status(),
                reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::METHOD_NOT_ALLOWED
            ) {
                blocking_core(client, |c| c.configure_attachment_retention_protocol(false)).await?;
                state.retention = RetentionNegotiationState::Unsupported;
                state.unsupported_probed_at = Some(SystemTime::now());
            } else if response.status().is_success() {
                blocking_core(client, |c| c.configure_attachment_retention_protocol(true)).await?;
                if !reconcile(transport, client, credential).await? {
                    return Ok(false);
                }
                state.retention = RetentionNegotiationState::Ready;
            } else if response.status().as_u16() != 403 {
                return Err(RetentionError::Transport);
            }
        }
        RetentionNegotiationState::Ready => {
            if blocking_core(client, |c| c.attachment_retention_preparation_pending()).await?
                && !reconcile(transport, client, credential).await?
            {
                state.retention = RetentionNegotiationState::Pending;
                return Ok(false);
            }
        }
        RetentionNegotiationState::Unsupported => {
            // A 404/405 means "old server build". That is correct for as long as the server stays
            // old, but a deploy/upgrade window can produce a transient 404 against a stale
            // instance while the rest of the fleet already supports the endpoint. Re-probe after
            // `UNSUPPORTED_REPROBE_TTL` so the cached verdict cannot outlive the server build it
            // was observed against. `elapsed()` returns `Err` only under a backward clock jump; in
            // that case keep the verdict rather than re-probing (a later forward jump ages it out).
            if state.unsupported_probed_at.is_some_and(|probed| {
                probed
                    .elapsed()
                    .is_ok_and(|elapsed| elapsed > UNSUPPORTED_REPROBE_TTL)
            }) {
                state.retention = RetentionNegotiationState::Pending;
                state.unsupported_probed_at = None;
            }
        }
    }

    if !state.compaction_declared {
        let compaction = transport
            .client()
            .post(format!("{}/v1/compaction/capability", transport.origin()))
            .bearer_auth(credential)
            .send()
            .await
            .map_err(|_| RetentionError::Transport)?;
        if compaction.status().as_u16() == 401 {
            return Err(RetentionError::Transport);
        }
        if !compaction.status().is_success() && !matches!(compaction.status().as_u16(), 403..=405) {
            return Err(RetentionError::Transport);
        }
        state.compaction_declared = true;
    }

    blocking_core(client, |c| c.attachment_retention_protocol_enabled()).await
}

async fn reconcile(
    transport: &HttpTransport,
    client: &Client,
    credential: &str,
) -> Result<bool, RetentionError> {
    for _ in 0..MAX_RETENTION_PREPARATION_PASSES {
        let operations =
            blocking_core(client, |c| c.prepare_attachment_retention_operations(256)).await?;
        for operation in operations {
            let Some(response) = send_operation(transport, credential, &operation).await? else {
                return Ok(false);
            };
            blocking_core(client, move |c| {
                c.apply_attachment_retention_response(&response)
            })
            .await?;
        }
        if !blocking_core(client, |c| c.attachment_retention_preparation_pending()).await? {
            let cleanup_ready = blocking_core(client, |c| {
                c.mark_attachment_retention_reconciled()?;
                c.attachment_retention_ready()
            })
            .await?;
            let request = RetentionCapabilityRequest {
                protocol_version: RetentionCapabilityRequest::VERSION,
                cleanup_ready,
            };
            let response = transport
                .client()
                .put(format!(
                    "{}/v1/devices/self/retention-capability",
                    transport.origin()
                ))
                .bearer_auth(credential)
                .json(&request)
                .send()
                .await
                .map_err(|_| RetentionError::Transport)?;
            if response.status().is_success() {
                return Ok(cleanup_ready);
            }
            if response.status().as_u16() == 403 {
                return Ok(false);
            }
            return Err(RetentionError::Transport);
        }
    }
    Err(RetentionError::Transport)
}

async fn send_operation(
    transport: &HttpTransport,
    credential: &str,
    operation: &PendingAttachmentUseOperation,
) -> Result<Option<AttachmentUseResponse>, RetentionError> {
    let kind = match operation.kind {
        AttachmentUseKind::MessageHistory => HostedKind::MessageHistory,
        AttachmentUseKind::PendingSend => HostedKind::PendingSend,
        AttachmentUseKind::ContactPhoto => HostedKind::ContactPhoto,
        AttachmentUseKind::RestoreCritical => HostedKind::RestoreCritical,
    };
    let base = format!(
        "{}/v1/attachments/{}/retention-uses",
        transport.origin(),
        operation.attachment_id
    );
    let response = match operation.operation {
        AttachmentUseOperationKind::Register => {
            transport
                .client()
                .post(base)
                .header(
                    ATTACHMENT_RETENTION_PROTOCOL_HEADER,
                    ATTACHMENT_RETENTION_PROTOCOL_VERSION,
                )
                .bearer_auth(credential)
                .json(&RegisterAttachmentUseRequest {
                    use_id: operation.use_id,
                    attachment_id: operation.attachment_id.0,
                    device_id: operation.device_id.0,
                    kind,
                })
                .send()
                .await
        }
        AttachmentUseOperationKind::Release => {
            transport
                .client()
                .post(format!("{base}/{}/release", operation.use_id))
                .header(
                    ATTACHMENT_RETENTION_PROTOCOL_HEADER,
                    ATTACHMENT_RETENTION_PROTOCOL_VERSION,
                )
                .bearer_auth(credential)
                .json(&ReleaseAttachmentUseRequest {
                    use_id: operation.use_id,
                    attachment_id: operation.attachment_id.0,
                    device_id: operation.device_id.0,
                })
                .send()
                .await
        }
    }
    .map_err(|_| RetentionError::Transport)?;
    if response.status().as_u16() == 403 {
        return Ok(None);
    }
    let hosted: HostedResponse = read_bounded_json(response).await?;
    Ok(Some(AttachmentUseResponse {
        use_id: hosted.use_id,
        attachment_id: AttachmentId(hosted.attachment_id),
        device_id: DeviceId(hosted.device_id),
        kind: operation.kind,
        state: match hosted.state {
            HostedState::Registered => AttachmentUseState::Registered,
            HostedState::Released => AttachmentUseState::Released,
        },
    }))
}

async fn read_bounded_json<T: DeserializeOwned>(
    response: reqwest::Response,
) -> Result<T, RetentionError> {
    if !response.status().is_success() {
        return Err(RetentionError::Transport);
    }
    let bytes = read_bounded_body(response)
        .await
        .map_err(|_| RetentionError::Transport)?;
    serde_json::from_slice(&bytes).map_err(|_| RetentionError::Transport)
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        net::SocketAddr,
        sync::{Arc, Mutex},
    };

    use axum::{
        Json, Router,
        extract::State,
        http::StatusCode,
        response::{IntoResponse, Response},
        routing::{post, put},
    };
    use peppy_client_core::{ClientConfig, DatabaseKey, IncomingMms};
    use peppy_crypto::{create_vault_check_header, derive_root_key};
    use peppy_domain::VaultId;
    use tempfile::TempDir;

    use super::*;
    use crate::private_http_transport;

    struct FakeRetentionState {
        retention_status: StatusCode,
        second_retention_status: Option<StatusCode>,
        compaction_status: StatusCode,
        retention_readiness: Vec<bool>,
        compaction_calls: usize,
        use_registers: usize,
    }

    type SharedRetention = Arc<Mutex<FakeRetentionState>>;

    async fn put_retention(
        State(state): State<SharedRetention>,
        Json(request): Json<serde_json::Value>,
    ) -> StatusCode {
        let mut state = state.lock().unwrap();
        let ready = request["cleanup_ready"].as_bool().unwrap();
        state.retention_readiness.push(ready);
        if ready && let Some(status) = state.second_retention_status.take() {
            return status;
        }
        state.retention_status
    }

    async fn post_compaction(State(state): State<SharedRetention>) -> StatusCode {
        let mut state = state.lock().unwrap();
        state.compaction_calls += 1;
        state.compaction_status
    }

    async fn post_use(
        State(state): State<SharedRetention>,
        Json(body): Json<serde_json::Value>,
    ) -> Response {
        let mut state = state.lock().unwrap();
        state.use_registers += 1;
        Json(serde_json::json!({
            "use_id": body["use_id"],
            "attachment_id": body["attachment_id"],
            "device_id": body["device_id"],
            "kind": body["kind"],
            "state": "registered",
        }))
        .into_response()
    }

    async fn start_retention_server(state: SharedRetention) -> String {
        let router = Router::new()
            .route("/v1/devices/self/retention-capability", put(put_retention))
            .route("/v1/compaction/capability", post(post_compaction))
            .route("/v1/attachments/{id}/retention-uses", post(post_use))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        format!("http://{address}")
    }

    fn open_test_client(dir: &std::path::Path) -> Client {
        let vault_id = VaultId::new();
        let device_id = DeviceId::new();
        let client = Client::open(
            ClientConfig {
                database_path: dir.join("client.sqlite"),
                vault_id,
                device_id,
            },
            DatabaseKey::new(&[9; 32]).unwrap(),
        )
        .unwrap();
        let profile = peppy_crypto::KeyProfile::new(vault_id.0, 1).unwrap();
        let phrase = "correct horse battery staple";
        let root = derive_root_key(phrase, &profile).unwrap();
        let header = create_vault_check_header(&root, profile.clone()).unwrap();
        client.unlock(&profile, &header, phrase).unwrap();
        client
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn negotiate_if_needed_caches_ready_and_reconciles_without_clearing_readiness() {
        let fake = Arc::new(Mutex::new(FakeRetentionState {
            retention_status: StatusCode::NO_CONTENT,
            second_retention_status: None,
            compaction_status: StatusCode::NO_CONTENT,
            retention_readiness: Vec::new(),
            compaction_calls: 0,
            use_registers: 0,
        }));
        let origin = start_retention_server(fake.clone()).await;
        let transport = private_http_transport(&origin).unwrap();
        let temp = TempDir::new().unwrap();
        let client = open_test_client(temp.path());
        let mut cap = WorkerCapabilityState::default();

        assert!(
            negotiate_if_needed(&transport, &client, "token", &mut cap)
                .await
                .unwrap()
        );
        assert_eq!(cap.retention, RetentionNegotiationState::Ready);
        assert!(cap.compaction_declared);
        assert_eq!(fake.lock().unwrap().retention_readiness, vec![false, true]);
        assert_eq!(fake.lock().unwrap().compaction_calls, 1);

        // Steady-state pass performs 0 capability calls.
        assert!(
            negotiate_if_needed(&transport, &client, "token", &mut cap)
                .await
                .unwrap()
        );
        assert_eq!(fake.lock().unwrap().retention_readiness, vec![false, true]);
        assert_eq!(fake.lock().unwrap().compaction_calls, 1);

        // New attachment work triggers reconcile + cleanup_ready: true without toggling false.
        let source = temp.path().join("photo.png");
        fs::write(&source, b"fake image bytes").unwrap();
        let attachment = client
            .prepare_attachment(&source, "image/png", "photo.png")
            .unwrap();
        client
            .capture_incoming_mms(IncomingMms {
                conversation_id: None,
                sender_address: "+15555550100".into(),
                body: "mms".into(),
                recipients: Vec::new(),
                subject: None,
                provider_message_id: Some("ret-1".into()),
                imported: false,
                attachment_ids: vec![attachment.attachment_id],
            })
            .unwrap();
        assert!(client.attachment_retention_preparation_pending().unwrap());

        assert!(
            negotiate_if_needed(&transport, &client, "token", &mut cap)
                .await
                .unwrap()
        );
        assert_eq!(
            fake.lock().unwrap().retention_readiness,
            vec![false, true, true]
        );
        assert!(fake.lock().unwrap().use_registers >= 1);
        assert_eq!(fake.lock().unwrap().compaction_calls, 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn negotiate_if_needed_keeps_pending_on_reconcile_forbidden_and_caches_unsupported() {
        let fake = Arc::new(Mutex::new(FakeRetentionState {
            retention_status: StatusCode::NO_CONTENT,
            second_retention_status: Some(StatusCode::FORBIDDEN),
            compaction_status: StatusCode::NO_CONTENT,
            retention_readiness: Vec::new(),
            compaction_calls: 0,
            use_registers: 0,
        }));
        let origin = start_retention_server(fake.clone()).await;
        let transport = private_http_transport(&origin).unwrap();
        let temp = TempDir::new().unwrap();
        let client = open_test_client(temp.path());
        let mut cap = WorkerCapabilityState::default();

        // When reconcile returns Ok(false) (e.g. 403 account paused), retention stays Pending.
        assert!(
            !negotiate_if_needed(&transport, &client, "token", &mut cap)
                .await
                .unwrap()
        );
        assert_eq!(cap.retention, RetentionNegotiationState::Pending);
        assert!(!cap.compaction_declared);

        // Next call retries and transitions to Ready.
        assert!(
            negotiate_if_needed(&transport, &client, "token", &mut cap)
                .await
                .unwrap()
        );
        assert_eq!(cap.retention, RetentionNegotiationState::Ready);
        assert!(cap.compaction_declared);

        // Legacy 404/405 caches Unsupported and skips subsequent calls.
        let legacy_fake = Arc::new(Mutex::new(FakeRetentionState {
            retention_status: StatusCode::NOT_FOUND,
            second_retention_status: None,
            compaction_status: StatusCode::NOT_FOUND,
            retention_readiness: Vec::new(),
            compaction_calls: 0,
            use_registers: 0,
        }));
        let legacy_origin = start_retention_server(legacy_fake.clone()).await;
        let legacy_transport = private_http_transport(&legacy_origin).unwrap();
        let mut legacy_cap = WorkerCapabilityState::default();
        assert!(
            !negotiate_if_needed(&legacy_transport, &client, "token", &mut legacy_cap)
                .await
                .unwrap()
        );
        assert_eq!(legacy_cap.retention, RetentionNegotiationState::Unsupported);
        assert!(legacy_cap.compaction_declared);
        assert_eq!(legacy_fake.lock().unwrap().retention_readiness, vec![false]);
        assert_eq!(legacy_fake.lock().unwrap().compaction_calls, 1);

        assert!(
            !negotiate_if_needed(&legacy_transport, &client, "token", &mut legacy_cap)
                .await
                .unwrap()
        );
        assert_eq!(legacy_fake.lock().unwrap().retention_readiness, vec![false]);
        assert_eq!(legacy_fake.lock().unwrap().compaction_calls, 1);

        // A completed forbidden or unsupported compaction probe is cached too.
        for status in [StatusCode::FORBIDDEN, StatusCode::METHOD_NOT_ALLOWED] {
            {
                let mut fake = legacy_fake.lock().unwrap();
                fake.compaction_status = status;
                fake.compaction_calls = 0;
            }
            let mut cap = WorkerCapabilityState {
                retention: RetentionNegotiationState::Unsupported,
                compaction_declared: false,
                unsupported_probed_at: None,
            };
            for _ in 0..2 {
                assert!(
                    !negotiate_if_needed(&legacy_transport, &client, "token", &mut cap)
                        .await
                        .unwrap()
                );
                assert!(cap.compaction_declared, "status {status}");
                assert_eq!(
                    legacy_fake.lock().unwrap().compaction_calls,
                    1,
                    "status {status}"
                );
            }
        }

        // Authentication and transient errors leave the probe retryable.
        for status in [StatusCode::UNAUTHORIZED, StatusCode::INTERNAL_SERVER_ERROR] {
            {
                let mut fake = legacy_fake.lock().unwrap();
                fake.compaction_status = status;
                fake.compaction_calls = 0;
            }
            let mut cap = WorkerCapabilityState {
                retention: RetentionNegotiationState::Unsupported,
                compaction_declared: false,
                unsupported_probed_at: None,
            };
            assert!(matches!(
                negotiate_if_needed(&legacy_transport, &client, "token", &mut cap).await,
                Err(RetentionError::Transport)
            ));
            assert!(!cap.compaction_declared, "status {status}");
            assert_eq!(
                legacy_fake.lock().unwrap().compaction_calls,
                1,
                "status {status}"
            );

            legacy_fake.lock().unwrap().compaction_status = StatusCode::NO_CONTENT;
            assert!(
                !negotiate_if_needed(&legacy_transport, &client, "token", &mut cap)
                    .await
                    .unwrap()
            );
            assert!(cap.compaction_declared, "status {status}");
            assert_eq!(
                legacy_fake.lock().unwrap().compaction_calls,
                2,
                "status {status}"
            );
            assert!(
                !negotiate_if_needed(&legacy_transport, &client, "token", &mut cap)
                    .await
                    .unwrap()
            );
            assert_eq!(
                legacy_fake.lock().unwrap().compaction_calls,
                2,
                "status {status}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn negotiate_if_needed_reprobes_unsupported_after_ttl_once_server_upgrades() {
        // A 404/405 from a pre-retention server build (or a stale instance during a rolling
        // deploy) latches `Unsupported`. The cached verdict must self-heal once it outlives the
        // server build it was observed against, so the connector re-adopts the retention protocol
        // after the server upgrades instead of staying latched for the process lifetime.
        for legacy_status in [StatusCode::NOT_FOUND, StatusCode::METHOD_NOT_ALLOWED] {
            let fake = Arc::new(Mutex::new(FakeRetentionState {
                retention_status: legacy_status,
                second_retention_status: None,
                compaction_status: StatusCode::NO_CONTENT,
                retention_readiness: Vec::new(),
                compaction_calls: 0,
                use_registers: 0,
            }));
            let origin = start_retention_server(fake.clone()).await;
            let transport = private_http_transport(&origin).unwrap();
            let temp = TempDir::new().unwrap();
            let client = open_test_client(temp.path());
            let mut cap = WorkerCapabilityState::default();

            // 1. Probe against the old server: 404/405 latches `Unsupported` with a timestamp.
            assert!(
                !negotiate_if_needed(&transport, &client, "token", &mut cap)
                    .await
                    .unwrap()
            );
            assert_eq!(cap.retention, RetentionNegotiationState::Unsupported);
            let probed_at = cap
                .unsupported_probed_at
                .expect("latched verdict is timestamped");
            assert_eq!(fake.lock().unwrap().retention_readiness, vec![false]);
            assert_eq!(fake.lock().unwrap().compaction_calls, 1);

            // Server upgrades in place; subsequent capability PUTs now succeed.
            fake.lock().unwrap().retention_status = StatusCode::NO_CONTENT;

            // 2. Within the TTL the cached verdict still suppresses the probe (steady-state win).
            assert!(
                !negotiate_if_needed(&transport, &client, "token", &mut cap)
                    .await
                    .unwrap()
            );
            assert_eq!(cap.retention, RetentionNegotiationState::Unsupported);
            assert_eq!(fake.lock().unwrap().retention_readiness, vec![false]);
            assert_eq!(fake.lock().unwrap().compaction_calls, 1);

            // 3. Once the verdict is older than the TTL, the next pass downgrades back to `Pending`
            //    without re-probing yet (the re-probe happens on the following sync pass).
            cap.unsupported_probed_at = Some(
                probed_at
                    .checked_sub(UNSUPPORTED_REPROBE_TTL + Duration::from_secs(1))
                    .expect("probed_at is recent; subtracting ~1h is representable"),
            );
            assert!(
                !negotiate_if_needed(&transport, &client, "token", &mut cap)
                    .await
                    .unwrap()
            );
            assert_eq!(cap.retention, RetentionNegotiationState::Pending);
            assert!(cap.unsupported_probed_at.is_none());
            assert_eq!(fake.lock().unwrap().retention_readiness, vec![false]);
            assert_eq!(fake.lock().unwrap().compaction_calls, 1);

            // 4. Next pass re-probes the upgraded server and adopts the retention protocol.
            assert!(
                negotiate_if_needed(&transport, &client, "token", &mut cap)
                    .await
                    .unwrap()
            );
            assert_eq!(cap.retention, RetentionNegotiationState::Ready);
            assert!(cap.unsupported_probed_at.is_none());
            assert_eq!(
                fake.lock().unwrap().retention_readiness,
                vec![false, false, true]
            );
            assert_eq!(fake.lock().unwrap().compaction_calls, 1);

            // 5. Control: a fresh cache against the upgraded server adopts on the first pass,
            //    proving the stale cached verdict was the only thing blocking adoption.
            let mut fresh = WorkerCapabilityState::default();
            assert!(
                negotiate_if_needed(&transport, &client, "token", &mut fresh)
                    .await
                    .unwrap()
            );
            assert_eq!(fresh.retention, RetentionNegotiationState::Ready);
            assert!(fresh.compaction_declared);
        }
    }
}
