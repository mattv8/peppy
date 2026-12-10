//! Sanitized attachment-retention DTOs shared by desktop and browser worker hosts.

use peppy_client_core::{
    AttachmentId, AttachmentRetentionClass, AttachmentRetentionState, AttachmentUploadRetention,
    AttachmentUseKind, AttachmentUseOperationKind, AttachmentUseResponse, AttachmentUseState,
    DeviceId, PendingAttachmentUseOperation, RemoteAttachmentState,
};
use peppy_hosted_api::attachments::{
    AttachmentStorageStatusResponse, StorageCleanupState, StorageCleanupUnavailableReason,
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentUseKindDto {
    MessageHistory,
    PendingSend,
    ContactPhoto,
    RestoreCritical,
}

impl From<AttachmentUseKind> for AttachmentUseKindDto {
    fn from(value: AttachmentUseKind) -> Self {
        match value {
            AttachmentUseKind::MessageHistory => Self::MessageHistory,
            AttachmentUseKind::PendingSend => Self::PendingSend,
            AttachmentUseKind::ContactPhoto => Self::ContactPhoto,
            AttachmentUseKind::RestoreCritical => Self::RestoreCritical,
        }
    }
}

impl From<AttachmentUseKindDto> for AttachmentUseKind {
    fn from(value: AttachmentUseKindDto) -> Self {
        match value {
            AttachmentUseKindDto::MessageHistory => Self::MessageHistory,
            AttachmentUseKindDto::PendingSend => Self::PendingSend,
            AttachmentUseKindDto::ContactPhoto => Self::ContactPhoto,
            AttachmentUseKindDto::RestoreCritical => Self::RestoreCritical,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentUseOperationKindDto {
    Register,
    Release,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PendingAttachmentUseOperationDto {
    pub operation: AttachmentUseOperationKindDto,
    pub use_id: String,
    pub attachment_id: String,
    pub device_id: String,
    pub kind: AttachmentUseKindDto,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentUseStateDto {
    Registered,
    Released,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttachmentUseResponseDto {
    pub use_id: String,
    pub attachment_id: String,
    pub device_id: String,
    pub kind: AttachmentUseKindDto,
    pub state: AttachmentUseStateDto,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentRetentionProtocolHeaderDto {
    pub name: String,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentRetentionRequestDto {
    pub method: String,
    pub relative_path: String,
    pub json_body: Option<String>,
    pub protocol_header: Option<AttachmentRetentionProtocolHeaderDto>,
    pub expected_success_status: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttachmentRetentionProtocolConfigurationInput {
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttachmentRetentionCapabilityInput {
    pub cleanup_ready: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttachmentRetentionAttachmentInput {
    pub attachment_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttachmentRetentionBeginInput {
    pub attachment_id: String,
    pub kind: AttachmentUseKindDto,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttachmentRetentionPrepareInput {
    pub limit: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttachmentRetentionResponseBodyInput {
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttachmentRetentionReleaseInput {
    pub use_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentRetentionOperationsDto {
    pub operations: Vec<PendingAttachmentUseOperationDto>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentRetentionProtocolStatusDto {
    pub enabled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentRetentionReadyDto {
    pub ready: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentRetentionPreparationPendingDto {
    pub pending: bool,
}

pub fn attachment_retention_request_dto(
    value: peppy_hosted_client::attachment_retention::AttachmentRetentionRequest,
) -> AttachmentRetentionRequestDto {
    AttachmentRetentionRequestDto {
        method: value.method.into(),
        relative_path: value.relative_path,
        json_body: value.json_body,
        protocol_header: value
            .protocol_header
            .map(|header| AttachmentRetentionProtocolHeaderDto {
                name: header.name.into(),
                value: header.value.into(),
            }),
        expected_success_status: value.expected_success_status,
    }
}

pub fn attachment_use_response_dto(
    value: peppy_hosted_api::attachments::AttachmentUseResponse,
) -> AttachmentUseResponseDto {
    AttachmentUseResponseDto {
        use_id: value.use_id.to_string(),
        attachment_id: value.attachment_id.to_string(),
        device_id: value.device_id.to_string(),
        kind: value.kind.into(),
        state: value.state.into(),
    }
}

pub fn attachment_use_response(value: AttachmentUseResponseDto) -> Option<AttachmentUseResponse> {
    Some(AttachmentUseResponse {
        use_id: uuid::Uuid::parse_str(&value.use_id).ok()?,
        attachment_id: value.attachment_id.parse::<AttachmentId>().ok()?,
        device_id: DeviceId(uuid::Uuid::parse_str(&value.device_id).ok()?),
        kind: value.kind.into(),
        state: value.state.into(),
    })
}

pub fn pending_attachment_use_operation_dto(
    value: PendingAttachmentUseOperation,
) -> PendingAttachmentUseOperationDto {
    PendingAttachmentUseOperationDto {
        operation: value.operation.into(),
        use_id: value.use_id.to_string(),
        attachment_id: value.attachment_id.to_string(),
        device_id: value.device_id.to_string(),
        kind: value.kind.into(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentRetentionClassDto {
    Protected,
    MessageMedia,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentUploadRetentionDto {
    pub retention_class: AttachmentRetentionClassDto,
    pub reference_tracking: bool,
}

pub fn attachment_upload_retention_dto(
    value: AttachmentUploadRetention,
) -> AttachmentUploadRetentionDto {
    AttachmentUploadRetentionDto {
        retention_class: value.retention_class.into(),
        reference_tracking: value.reference_tracking,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum RemoteAttachmentStateDto {
    Available,
    RemovedByStoragePolicy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentRetentionStateDto {
    pub remote: RemoteAttachmentStateDto,
    pub local_available: bool,
}

pub fn attachment_retention_state_dto(
    value: AttachmentRetentionState,
) -> AttachmentRetentionStateDto {
    AttachmentRetentionStateDto {
        remote: value.remote.into(),
        local_available: value.local_available,
    }
}

/// Display-safe storage-policy status. Byte fields are bytes; timestamps are
/// Unix seconds. Hosts preserve these values and do not derive cleanup
/// readiness themselves.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentStorageStatusDto {
    #[ts(type = "number")]
    pub used_bytes: i64,
    #[ts(type = "number")]
    pub limit_bytes: i64,
    #[ts(type = "number")]
    pub base_bytes: i64,
    #[ts(type = "number")]
    pub pack_bytes: i64,
    #[ts(type = "number")]
    pub protected_bytes: i64,
    #[ts(type = "number")]
    pub removed_bytes: i64,
    pub cleanup_state: StorageCleanupStateDto,
    pub cleanup_unavailable_reason: Option<StorageCleanupUnavailableReasonDto>,
}

/// Host-local status binding and typed availability. `scope_id` is opaque
/// presentation state for the active vault/device/origin session and is never
/// sent to the server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(tag = "kind", rename_all = "snake_case")]
pub enum AttachmentRetentionStatusResult {
    Available {
        #[serde(rename = "scopeId")]
        #[ts(rename = "scopeId")]
        scope_id: String,
        status: AttachmentStorageStatusDto,
    },
    Unsupported,
    TemporarilyUnavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum StorageCleanupStateDto {
    Disabled,
    Blocked,
    Pending,
    Available,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum StorageCleanupUnavailableReasonDto {
    DeviceNotReady,
    ReadOnly,
    EntitlementUnavailable,
    ProviderReconciliationPending,
    BillingMutationPending,
    CleanupDisabled,
    Unknown,
}

pub fn attachment_storage_status_dto(
    value: AttachmentStorageStatusResponse,
) -> AttachmentStorageStatusDto {
    AttachmentStorageStatusDto {
        used_bytes: value.used_bytes,
        limit_bytes: value.limit_bytes,
        base_bytes: value.base_bytes,
        pack_bytes: value.pack_bytes,
        protected_bytes: value.protected_bytes,
        removed_bytes: value.removed_bytes,
        cleanup_state: value.cleanup_state.into(),
        cleanup_unavailable_reason: value.cleanup_unavailable_reason.map(Into::into),
    }
}

/// Every mapping from a domain enum to its wire DTO. Each is an exhaustive match, so a new
/// variant on either side is a compile error here rather than a silent wire-level gap.
impl From<peppy_hosted_api::attachments::AttachmentUseKind> for AttachmentUseKindDto {
    fn from(value: peppy_hosted_api::attachments::AttachmentUseKind) -> Self {
        use peppy_hosted_api::attachments::AttachmentUseKind as Kind;
        match value {
            Kind::MessageHistory => Self::MessageHistory,
            Kind::PendingSend => Self::PendingSend,
            Kind::ContactPhoto => Self::ContactPhoto,
            Kind::RestoreCritical => Self::RestoreCritical,
        }
    }
}

impl From<peppy_hosted_api::attachments::AttachmentUseState> for AttachmentUseStateDto {
    fn from(value: peppy_hosted_api::attachments::AttachmentUseState) -> Self {
        use peppy_hosted_api::attachments::AttachmentUseState as State;
        match value {
            State::Registered => Self::Registered,
            State::Released => Self::Released,
        }
    }
}

impl From<AttachmentUseStateDto> for AttachmentUseState {
    fn from(value: AttachmentUseStateDto) -> Self {
        match value {
            AttachmentUseStateDto::Registered => Self::Registered,
            AttachmentUseStateDto::Released => Self::Released,
        }
    }
}

impl From<AttachmentUseOperationKind> for AttachmentUseOperationKindDto {
    fn from(value: AttachmentUseOperationKind) -> Self {
        match value {
            AttachmentUseOperationKind::Register => Self::Register,
            AttachmentUseOperationKind::Release => Self::Release,
        }
    }
}

impl From<AttachmentRetentionClass> for AttachmentRetentionClassDto {
    fn from(value: AttachmentRetentionClass) -> Self {
        match value {
            AttachmentRetentionClass::Protected => Self::Protected,
            AttachmentRetentionClass::MessageMedia => Self::MessageMedia,
        }
    }
}

impl From<RemoteAttachmentState> for RemoteAttachmentStateDto {
    fn from(value: RemoteAttachmentState) -> Self {
        match value {
            RemoteAttachmentState::Available => Self::Available,
            RemoteAttachmentState::RemovedByStoragePolicy => Self::RemovedByStoragePolicy,
        }
    }
}

impl From<StorageCleanupState> for StorageCleanupStateDto {
    fn from(value: StorageCleanupState) -> Self {
        match value {
            StorageCleanupState::Disabled => Self::Disabled,
            StorageCleanupState::Blocked => Self::Blocked,
            StorageCleanupState::Pending => Self::Pending,
            StorageCleanupState::Available => Self::Available,
        }
    }
}

impl From<StorageCleanupUnavailableReason> for StorageCleanupUnavailableReasonDto {
    fn from(value: StorageCleanupUnavailableReason) -> Self {
        match value {
            StorageCleanupUnavailableReason::DeviceNotReady => Self::DeviceNotReady,
            StorageCleanupUnavailableReason::ReadOnly => Self::ReadOnly,
            StorageCleanupUnavailableReason::EntitlementUnavailable => Self::EntitlementUnavailable,
            StorageCleanupUnavailableReason::ProviderReconciliationPending => {
                Self::ProviderReconciliationPending
            }
            StorageCleanupUnavailableReason::BillingMutationPending => Self::BillingMutationPending,
            StorageCleanupUnavailableReason::CleanupDisabled => Self::CleanupDisabled,
            StorageCleanupUnavailableReason::Unknown => Self::Unknown,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peppy_client_core::{AttachmentId, DeviceId};

    #[test]
    fn strict_transport_inputs_reject_extra_fields_on_otherwise_valid_payloads() {
        let operation = serde_json::json!({
            "operation": "register",
            "useId": uuid::Uuid::new_v4(),
            "attachmentId": AttachmentId::new(),
            "deviceId": DeviceId::new(),
            "kind": "pending_send",
            "extra": true,
        });
        assert!(serde_json::from_value::<PendingAttachmentUseOperationDto>(operation).is_err());

        let response = serde_json::json!({
            "useId": uuid::Uuid::new_v4(),
            "attachmentId": AttachmentId::new(),
            "deviceId": DeviceId::new(),
            "kind": "pending_send",
            "state": "registered",
            "extra": true,
        });
        assert!(serde_json::from_value::<AttachmentUseResponseDto>(response).is_err());
    }

    #[test]
    fn pending_operation_dto_contains_only_canonical_transport_identity() {
        let dto = pending_attachment_use_operation_dto(PendingAttachmentUseOperation {
            operation: AttachmentUseOperationKind::Register,
            use_id: uuid::Uuid::new_v4(),
            attachment_id: AttachmentId::new(),
            device_id: DeviceId::new(),
            kind: AttachmentUseKind::PendingSend,
        });
        let value = serde_json::to_value(dto).unwrap();
        assert_eq!(value["operation"], "register");
        assert_eq!(value["kind"], "pending_send");
        assert_eq!(value.as_object().unwrap().len(), 5);

        let release = pending_attachment_use_operation_dto(PendingAttachmentUseOperation {
            operation: AttachmentUseOperationKind::Release,
            use_id: uuid::Uuid::new_v4(),
            attachment_id: AttachmentId::new(),
            device_id: DeviceId::new(),
            kind: AttachmentUseKind::ContactPhoto,
        });
        let release = serde_json::to_value(release).unwrap();
        assert_eq!(release["operation"], "release");
        assert_eq!(release["kind"], "contact_photo");
        assert_eq!(release.as_object().unwrap().len(), 5);
    }

    #[test]
    fn generated_worker_transport_dtos_have_one_canonical_json_shape() {
        let response = AttachmentUseResponseDto {
            use_id: uuid::Uuid::new_v4().to_string(),
            attachment_id: AttachmentId::new().to_string(),
            device_id: DeviceId::new().to_string(),
            kind: AttachmentUseKindDto::PendingSend,
            state: AttachmentUseStateDto::Registered,
        };
        assert_eq!(
            serde_json::to_value(response).unwrap()["state"],
            "registered"
        );
    }

    #[test]
    fn scoped_status_result_distinguishes_transport_availability() {
        let available = AttachmentRetentionStatusResult::Available {
            scope_id: "vault-device-origin-generation".into(),
            status: attachment_storage_status_dto(AttachmentStorageStatusResponse {
                used_bytes: 1,
                limit_bytes: 2,
                base_bytes: 2,
                pack_bytes: 0,
                protected_bytes: 1,
                removed_bytes: 0,
                cleanup_state: StorageCleanupState::Blocked,
                cleanup_unavailable_reason: Some(StorageCleanupUnavailableReason::DeviceNotReady),
            }),
        };
        let available = serde_json::to_value(available).unwrap();
        assert_eq!(available["kind"], "available");
        assert_eq!(available["scopeId"], "vault-device-origin-generation");
        assert!(available.get("scope_id").is_none());

        assert_eq!(
            serde_json::to_value(AttachmentRetentionStatusResult::Unsupported).unwrap(),
            serde_json::json!({"kind": "unsupported"})
        );
        assert_eq!(
            serde_json::to_value(AttachmentRetentionStatusResult::TemporarilyUnavailable).unwrap(),
            serde_json::json!({"kind": "temporarily_unavailable"})
        );
    }

    #[test]
    fn status_dto_serializes_storage_fields() {
        let status = AttachmentStorageStatusResponse {
            used_bytes: 12_345,
            limit_bytes: 23_456,
            base_bytes: 10_000,
            pack_bytes: 2_345,
            protected_bytes: 8_765,
            removed_bytes: 1_234,
            cleanup_state: StorageCleanupState::Blocked,
            cleanup_unavailable_reason: Some(StorageCleanupUnavailableReason::DeviceNotReady),
        };

        let dto = attachment_storage_status_dto(status);
        let serialized = serde_json::to_value(dto).unwrap();
        assert_eq!(serialized["usedBytes"], 12_345);
        assert_eq!(serialized["cleanupUnavailableReason"], "device_not_ready");
    }
}
