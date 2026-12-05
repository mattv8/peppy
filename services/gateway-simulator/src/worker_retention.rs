//! Attachment-retention negotiation with the hosted gateway. Shared by the MCP runtime and the
//! connector worker, which both run it at the start of each sync pass.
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

use crate::HttpTransport;

const MAX_CONTROL_RESPONSE_BYTES: usize = 8 * 1024 * 1024 + 64 * 1024;
const MAX_RETENTION_PREPARATION_PASSES: usize = 8;

/// Why retention negotiation stopped. `Transport` covers network, status and decoding failures
/// that a later sync pass may retry; `Core` covers local client-core failures.
#[derive(Debug, Error)]
pub enum RetentionError {
    #[error("retention negotiation transport failed")]
    Transport,
    #[error("retention negotiation client-core operation failed")]
    Core,
}

/// Negotiates attachment retention and compaction support with the gateway and returns whether
/// the retention protocol is enabled for this client.
pub async fn negotiate(
    transport: &HttpTransport,
    client: &Client,
    credential: &str,
) -> Result<bool, RetentionError> {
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
        client
            .configure_attachment_retention_protocol(false)
            .map_err(|_| RetentionError::Core)?;
    } else if response.status().is_success() {
        client
            .configure_attachment_retention_protocol(true)
            .map_err(|_| RetentionError::Core)?;
        if !reconcile(transport, client, credential).await? {
            return Ok(false);
        }
    } else if response.status().as_u16() != 403 {
        return Err(RetentionError::Transport);
    }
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
    client
        .attachment_retention_protocol_enabled()
        .map_err(|_| RetentionError::Core)
}

async fn reconcile(
    transport: &HttpTransport,
    client: &Client,
    credential: &str,
) -> Result<bool, RetentionError> {
    for _ in 0..MAX_RETENTION_PREPARATION_PASSES {
        let operations = client
            .prepare_attachment_retention_operations(256)
            .map_err(|_| RetentionError::Core)?;
        for operation in operations {
            let Some(response) = send_operation(transport, credential, &operation).await? else {
                return Ok(false);
            };
            client
                .apply_attachment_retention_response(&response)
                .map_err(|_| RetentionError::Core)?;
        }
        if !client
            .attachment_retention_preparation_pending()
            .map_err(|_| RetentionError::Core)?
        {
            client
                .mark_attachment_retention_reconciled()
                .map_err(|_| RetentionError::Core)?;
            let cleanup_ready = client
                .attachment_retention_ready()
                .map_err(|_| RetentionError::Core)?;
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
    let mut bytes = Vec::new();
    let mut response = response;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| RetentionError::Transport)?
    {
        let next = bytes
            .len()
            .checked_add(chunk.len())
            .ok_or(RetentionError::Transport)?;
        if next > MAX_CONTROL_RESPONSE_BYTES {
            return Err(RetentionError::Transport);
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| RetentionError::Transport)
}
