//! Wire DTOs for the network connector routes (`/v1/connectors/*`, ADR network records §10).
//!
//! Public DTOs derive ts-rs and are exported by `generate-connector-contracts`. The enable
//! preparation, activation and completion bodies carry pairing and enrollment material. They
//! follow the MCP device precedent: private host transport, serde and JsonSchema only, never
//! shared renderer contracts.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

use crate::{
    computer_enrollment::{
        ComputerEnrollmentConfirmRequest, ComputerEnrollmentStatus, ComputerPairingQr,
    },
    enrollment::AdmissionComplete,
};

/// Body limit for every connector route, in bytes.
pub const CONNECTOR_BODY_MAX_BYTES: u32 = 16 * 1024;

/// Longest server hold of a `GET /v1/connectors/login/{loginId}/steps` long poll, in milliseconds.
pub const CONNECTOR_LOGIN_STEPS_POLL_MS: u32 = 25_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorStatusState {
    Ready,
    WaitingForDevices,
    Paused,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConnectorNetwork {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConnectorWaitingDevice {
    pub id: Uuid,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConnectorStatus {
    pub available: bool,
    pub worker_reachable: bool,
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub device_id: Option<Uuid>,
    pub networks: Vec<ConnectorNetwork>,
    pub status: ConnectorStatusState,
    pub waiting_devices: Vec<ConnectorWaitingDevice>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LoginStartRequest {
    pub network: String,
    pub flow: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LoginStartResponse {
    pub login_id: Uuid,
}

/// Values for the fields of a `user_input` step, keyed by field id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LoginInputRequest {
    pub fields: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "snake_case")]
pub enum LoginFieldKind {
    Text,
    Phone,
    Code,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LoginField {
    pub id: String,
    pub label: String,
    pub kind: LoginFieldKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub placeholder: Option<String>,
    pub max_length: u16,
    pub secret: bool,
}

/// One sign-in step. Codes and QR data are secrets: never log them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
#[ts(tag = "type", rename_all = "snake_case")]
pub enum LoginStep {
    #[serde(rename_all = "camelCase")]
    #[ts(rename_all = "camelCase")]
    DisplayQr { data: String, expires_at: String },
    #[serde(rename_all = "camelCase")]
    #[ts(rename_all = "camelCase")]
    DisplayCode {
        code: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        expires_at: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    #[ts(rename_all = "camelCase")]
    UserInput {
        fields: Vec<LoginField>,
        submit_label: String,
    },
    Wait {
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        message: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    #[ts(rename_all = "camelCase")]
    Complete {
        account_id: String,
        display_name: String,
    },
    Failed {
        code: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        message: Option<String>,
    },
    /// Empty on purpose: any other key, such as `message`, is refused.
    Cancelled {},
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LoginStepEntry {
    pub seq: u32,
    pub step: LoginStep,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LoginSteps {
    pub steps: Vec<LoginStepEntry>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorAccountState {
    Connected,
    Connecting,
    LoggedOut,
    BadCredentials,
    Paused,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConnectorAccount {
    pub network: String,
    pub account_id: String,
    pub display_name: String,
    pub state: ConnectorAccountState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConnectorAccountList {
    pub accounts: Vec<ConnectorAccount>,
}

/// Private host transport only. Never serialize this through shared renderer contracts.
#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectorEnablePreparation {
    pub operation_id: Uuid,
    pub pairing: ComputerPairingQr,
}

/// Private host transport only. Never serialize this through shared renderer contracts.
#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectorActivationRequest {
    pub operation_id: Uuid,
    pub status: ComputerEnrollmentStatus,
}

/// Private host transport only. Never serialize this through shared renderer contracts.
#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectorActivationResponse {
    pub confirm: ComputerEnrollmentConfirmRequest,
}

/// Private host transport only. Never serialize this through shared renderer contracts.
#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectorCompletionRequest {
    pub operation_id: Uuid,
    pub admission: AdmissionComplete,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn connector_status_omits_absent_device_and_uses_camel_case() {
        let status = ConnectorStatus {
            available: true,
            worker_reachable: false,
            enabled: false,
            device_id: None,
            networks: vec![],
            status: ConnectorStatusState::WaitingForDevices,
            waiting_devices: vec![],
        };
        assert_eq!(
            serde_json::to_value(&status).unwrap(),
            json!({
                "available": true,
                "workerReachable": false,
                "enabled": false,
                "networks": [],
                "status": "waiting_for_devices",
                "waitingDevices": []
            })
        );
    }

    #[test]
    fn login_steps_use_tagged_camel_case_shapes() {
        let steps = LoginSteps {
            steps: vec![
                LoginStepEntry {
                    seq: 1,
                    step: LoginStep::DisplayQr {
                        data: "qr".into(),
                        expires_at: "2026-12-04T00:00:00Z".into(),
                    },
                },
                LoginStepEntry {
                    seq: 2,
                    step: LoginStep::DisplayCode {
                        code: "ABCD-EFGH".into(),
                        expires_at: None,
                    },
                },
                LoginStepEntry {
                    seq: 3,
                    step: LoginStep::Complete {
                        account_id: "acc".into(),
                        display_name: "Name".into(),
                    },
                },
                LoginStepEntry {
                    seq: 4,
                    step: LoginStep::Cancelled {},
                },
            ],
        };
        assert_eq!(
            serde_json::to_value(&steps).unwrap(),
            json!({"steps": [
                {"seq": 1, "step": {"type": "display_qr", "data": "qr", "expiresAt": "2026-12-04T00:00:00Z"}},
                {"seq": 2, "step": {"type": "display_code", "code": "ABCD-EFGH"}},
                {"seq": 3, "step": {"type": "complete", "accountId": "acc", "displayName": "Name"}},
                {"seq": 4, "step": {"type": "cancelled"}}
            ]})
        );
    }

    #[test]
    fn user_input_step_round_trips_with_field_shape() {
        let value = json!({
            "type": "user_input",
            "fields": [{
                "id": "phone",
                "label": "Phone number",
                "kind": "phone",
                "placeholder": "+1 555 0100",
                "maxLength": 32,
                "secret": false
            }],
            "submitLabel": "Continue"
        });
        let step: LoginStep = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(&step).unwrap(), value);
    }

    #[test]
    fn login_step_rejects_unknown_fields_and_types() {
        assert!(
            serde_json::from_value::<LoginStep>(json!({
                "type": "wait", "message": "x", "extra": 1
            }))
            .is_err()
        );
        assert!(serde_json::from_value::<LoginStep>(json!({"type": "bogus"})).is_err());
    }

    #[test]
    fn cancelled_step_is_type_only() {
        assert_eq!(
            serde_json::from_value::<LoginStep>(json!({"type": "cancelled"})).unwrap(),
            LoginStep::Cancelled {}
        );
        assert!(
            serde_json::from_value::<LoginStep>(json!({"type": "cancelled", "message": "x"}))
                .is_err()
        );
    }

    #[test]
    fn login_input_and_start_reject_unknown_fields() {
        assert!(
            serde_json::from_value::<LoginInputRequest>(json!({
                "fields": {"phone": "+1"}, "extra": true
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<LoginStartRequest>(json!({
                "network": "whatsapp", "flow": "qr", "extra": true
            }))
            .is_err()
        );
    }

    #[test]
    fn account_list_uses_snake_case_states() {
        let list = ConnectorAccountList {
            accounts: vec![ConnectorAccount {
                network: "whatsapp".into(),
                account_id: "acc".into(),
                display_name: "Name".into(),
                state: ConnectorAccountState::BadCredentials,
            }],
        };
        assert_eq!(
            serde_json::to_value(&list).unwrap(),
            json!({"accounts": [{
                "network": "whatsapp",
                "accountId": "acc",
                "displayName": "Name",
                "state": "bad_credentials"
            }]})
        );
    }
}
