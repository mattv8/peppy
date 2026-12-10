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
    pub send_supported: bool,
    #[serde(default)]
    pub login_flows: Vec<ConnectorLoginFlow>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConnectorLoginFlow {
    pub id: String,
    pub kind: ConnectorWorkerLoginFlowKind,
    pub label: String,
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
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LoginInputRequest {
    pub fields: BTreeMap<String, String>,
}

impl std::fmt::Debug for LoginInputRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoginInputRequest")
            .field("fields", &"[REDACTED]")
            .finish()
    }
}

#[cfg(test)]
#[test]
fn login_debug_redacts_secrets() {
    let input = LoginInputRequest {
        fields: [("password".into(), "secret-value".into())].into(),
    };
    assert!(!format!("{input:?}").contains("secret-value"));
    let step = LoginStep::DisplayQr {
        data: "secret-value".into(),
        expires_at: "tomorrow".into(),
    };
    assert!(!format!("{step:?}").contains("secret-value"));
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
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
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

impl std::fmt::Debug for LoginStep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DisplayQr { expires_at, .. } => f
                .debug_struct("DisplayQr")
                .field("data", &"[REDACTED]")
                .field("expires_at", expires_at)
                .finish(),
            Self::DisplayCode { expires_at, .. } => f
                .debug_struct("DisplayCode")
                .field("code", &"[REDACTED]")
                .field("expires_at", expires_at)
                .finish(),
            Self::UserInput { .. } => f
                .debug_struct("UserInput")
                .field("fields", &"[REDACTED]")
                .field("submit_label", &"[REDACTED]")
                .finish(),
            Self::Wait { message } => f.debug_struct("Wait").field("message", message).finish(),
            Self::Complete {
                account_id,
                display_name,
            } => f
                .debug_struct("Complete")
                .field("account_id", account_id)
                .field("display_name", display_name)
                .finish(),
            Self::Failed { code, message } => f
                .debug_struct("Failed")
                .field("code", code)
                .field("message", message)
                .finish(),
            Self::Cancelled {} => f.debug_struct("Cancelled").finish(),
        }
    }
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

/// Trusted server-to-connector-worker control wire, mirroring `/internal/mcp/*`. It is
/// snake_case and must never reach renderers or public clients.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorWorkerEmptyRequest {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "lowercase")]
pub enum ConnectorWorkerLoginFlowKind {
    Qr,
    Code,
    Input,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorWorkerLoginFlow {
    pub id: String,
    pub label: String,
    pub kind: ConnectorWorkerLoginFlowKind,
}

/// The bridge `NetworkDescriptor`, as the worker reports it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorWorkerNetworkDescriptor {
    pub id: String,
    pub name: String,
    pub login_flows: Vec<ConnectorWorkerLoginFlow>,
    pub send_supported: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorWorkerNetworksResponse {
    pub networks: Vec<ConnectorWorkerNetworkDescriptor>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorWorkerPrepareRequest {
    pub vault_id: Uuid,
    pub owner_device_id: Uuid,
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectorWorkerPrepareResponse {
    pub operation_id: Uuid,
    pub pairing: ComputerPairingQr,
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectorWorkerActivateRequest {
    pub vault_id: Uuid,
    pub operation_id: Uuid,
    pub status: ComputerEnrollmentStatus,
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectorWorkerActivateResponse {
    pub confirm: ComputerEnrollmentConfirmRequest,
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectorWorkerCompleteRequest {
    pub vault_id: Uuid,
    pub operation_id: Uuid,
    pub admission: AdmissionComplete,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorWorkerCompleteResponse {
    pub device_id: Uuid,
    pub networks: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorWorkerCancelRequest {
    pub vault_id: Uuid,
    pub owner_device_id: Uuid,
    pub invitation_id: Uuid,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorWorkerStatusRequest {
    pub vault_id: Uuid,
    pub device_id: Uuid,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorWorkerStatusResponse {
    pub state: ConnectorStatusState,
    pub networks: Vec<ConnectorWorkerNetworkDescriptor>,
    pub waiting_devices: Vec<ConnectorWaitingDevice>,
    pub accounts: Vec<ConnectorAccount>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorWorkerRevokeRequest {
    pub vault_id: Uuid,
    pub device_id: Uuid,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorWorkerLoginStartRequest {
    pub vault_id: Uuid,
    pub device_id: Uuid,
    pub network: String,
    pub flow: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorWorkerLoginStartResponse {
    pub login_id: Uuid,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorWorkerLoginInputRequest {
    pub vault_id: Uuid,
    pub device_id: Uuid,
    pub login_id: Uuid,
    pub fields: BTreeMap<String, String>,
}

impl std::fmt::Debug for ConnectorWorkerLoginInputRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectorWorkerLoginInputRequest")
            .field("vault_id", &self.vault_id)
            .field("device_id", &self.device_id)
            .field("login_id", &self.login_id)
            .field("fields", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorWorkerLoginCancelRequest {
    pub vault_id: Uuid,
    pub device_id: Uuid,
    pub login_id: Uuid,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorWorkerLoginStepsRequest {
    pub vault_id: Uuid,
    pub device_id: Uuid,
    pub login_id: Uuid,
    pub after: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorWorkerLoginStepsResponse {
    pub steps: Vec<LoginStepEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorWorkerAccountsRequest {
    pub vault_id: Uuid,
    pub device_id: Uuid,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorWorkerAccountsResponse {
    pub accounts: Vec<ConnectorAccount>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorWorkerLogoutRequest {
    pub vault_id: Uuid,
    pub device_id: Uuid,
    pub network: String,
    pub account_id: String,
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

#[cfg(test)]
mod worker_wire_tests {
    use super::*;
    use serde_json::json;

    const VAULT: &str = "00000000-0000-0000-0000-000000000001";
    const DEVICE: &str = "00000000-0000-0000-0000-000000000002";

    fn round_trip<T>(value: &serde_json::Value) -> T
    where
        T: Serialize + serde::de::DeserializeOwned,
    {
        let parsed: T = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(&parsed).unwrap(), *value);
        parsed
    }

    #[test]
    fn worker_requests_reject_unknown_and_camel_case_fields() {
        let camel = json!({"vaultId": VAULT, "deviceId": DEVICE});
        assert!(serde_json::from_value::<ConnectorWorkerRevokeRequest>(camel).is_err());
        let extra = json!({"vault_id": VAULT, "device_id": DEVICE, "extra": true});
        assert!(serde_json::from_value::<ConnectorWorkerRevokeRequest>(extra).is_err());
        assert!(
            serde_json::from_value::<ConnectorWorkerEmptyRequest>(json!({"x": 1})).is_err(),
            "empty requests stay closed"
        );
    }

    #[test]
    fn public_network_accepts_flows_and_defaults_old_responses() {
        let old = json!({"id": "whatsapp", "name": "WhatsApp", "sendSupported": true});
        let parsed: ConnectorNetwork = serde_json::from_value(old).unwrap();
        assert!(parsed.login_flows.is_empty());
        let value = json!({"id": "whatsapp", "name": "WhatsApp", "sendSupported": true,
            "loginFlows": [{"id": "code", "kind": "code", "label": "Link with phone number"}]});
        let parsed: ConnectorNetwork = round_trip(&value);
        assert_eq!(parsed.login_flows[0].id, "code");
        let mut invalid = value;
        invalid["loginFlows"][0]["kind"] = json!("sms");
        assert!(serde_json::from_value::<ConnectorNetwork>(invalid).is_err());
    }

    #[test]
    fn networks_round_trip_with_snake_case_login_flows() {
        let value = json!({"networks": [{
            "id": "whatsapp",
            "name": "WhatsApp",
            "login_flows": [{"id": "qr", "label": "QR", "kind": "qr"}],
            "send_supported": true
        }]});
        let parsed: ConnectorWorkerNetworksResponse = round_trip(&value);
        assert_eq!(
            parsed.networks[0].login_flows[0].kind,
            ConnectorWorkerLoginFlowKind::Qr
        );
        assert!(serde_json::from_value::<ConnectorWorkerNetworksResponse>(json!({"networks": [{
            "id": "whatsapp", "name": "WhatsApp", "login_flows": [{"id": "x", "label": "X", "kind": "sms"}], "send_supported": true
        }]})).is_err());
        assert!(
            serde_json::from_value::<ConnectorWorkerNetworksResponse>(json!({"networks": [{
                "id": "whatsapp", "name": "WhatsApp", "login_flows": []
            }]}))
            .is_err(),
            "send_supported is required"
        );
    }

    #[test]
    fn enable_and_cancel_bodies_round_trip() {
        let invitation = "00000000-0000-0000-0000-000000000004";
        round_trip::<ConnectorWorkerPrepareRequest>(
            &json!({"vault_id": VAULT, "owner_device_id": DEVICE}),
        );
        round_trip::<ConnectorWorkerCancelRequest>(&json!({
            "vault_id": VAULT, "owner_device_id": DEVICE, "invitation_id": invitation
        }));
        round_trip::<ConnectorWorkerCompleteResponse>(&json!({
            "device_id": DEVICE, "networks": ["whatsapp"]
        }));
    }

    #[test]
    fn status_accounts_and_logout_round_trip() {
        round_trip::<ConnectorWorkerStatusRequest>(
            &json!({"vault_id": VAULT, "device_id": DEVICE}),
        );
        round_trip::<ConnectorWorkerStatusResponse>(&json!({
            "state": "waiting_for_devices",
            "networks": [],
            "waiting_devices": [{"id": DEVICE, "name": "Laptop"}],
            "accounts": [{"network": "whatsapp", "accountId": "a1", "displayName": "Ana", "state": "connected"}]
        }));
        round_trip::<ConnectorWorkerAccountsRequest>(
            &json!({"vault_id": VAULT, "device_id": DEVICE}),
        );
        round_trip::<ConnectorWorkerAccountsResponse>(&json!({"accounts": []}));
        round_trip::<ConnectorWorkerLogoutRequest>(&json!({
            "vault_id": VAULT, "device_id": DEVICE, "network": "whatsapp", "account_id": "a1"
        }));
        round_trip::<ConnectorWorkerRevokeRequest>(
            &json!({"vault_id": VAULT, "device_id": DEVICE}),
        );
    }

    #[test]
    fn login_bodies_round_trip() {
        let login = "00000000-0000-0000-0000-000000000005";
        round_trip::<ConnectorWorkerLoginStartRequest>(&json!({
            "vault_id": VAULT, "device_id": DEVICE, "network": "whatsapp", "flow": "qr"
        }));
        round_trip::<ConnectorWorkerLoginStartResponse>(&json!({"login_id": login}));
        round_trip::<ConnectorWorkerLoginInputRequest>(&json!({
            "vault_id": VAULT, "device_id": DEVICE, "login_id": login, "fields": {"phone": "+15550100"}
        }));
        round_trip::<ConnectorWorkerLoginCancelRequest>(&json!({
            "vault_id": VAULT, "device_id": DEVICE, "login_id": login
        }));
        round_trip::<ConnectorWorkerLoginStepsRequest>(&json!({
            "vault_id": VAULT, "device_id": DEVICE, "login_id": login, "after": 7
        }));
        round_trip::<ConnectorWorkerLoginStepsResponse>(&json!({"steps": [
            {"seq": 1, "step": {"type": "wait"}}
        ]}));
    }
}
