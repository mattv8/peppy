//! Public DTO crate for hosted infra wire contracts.
//!
//! This crate defines serialization contracts for the hosted authentication,
//! billing, and provisioning APIs. All types are designed for clean JSON
//! roundtripping with explicit error handling for unknown enum variants.

pub mod connectors;
pub mod diagnostics;
pub mod mcp;

use serde::{Deserialize, Serialize};
use std::fmt;
use uuid::Uuid;

pub mod plugin_releases;
pub mod plugin_reviews;

/// Rolling inactivity lifetime for hosted account sessions.
pub const SESSION_LIFETIME_SECONDS: u32 = 2_592_000;

// ============================================================================
// Enums
// ============================================================================

/// Identity provider for authentication.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum IdentityProvider {
    Apple,
    Google,
}

impl fmt::Display for IdentityProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Apple => write!(f, "apple"),
            Self::Google => write!(f, "google"),
        }
    }
}

/// Account classification status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountClassification {
    New,
    Existing,
    Incomplete,
    Provisioning,
    Pending,
    Lapsed,
    Unavailable,
}

impl fmt::Display for AccountClassification {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::New => write!(f, "new"),
            Self::Existing => write!(f, "existing"),
            Self::Incomplete => write!(f, "incomplete"),
            Self::Provisioning => write!(f, "provisioning"),
            Self::Pending => write!(f, "pending"),
            Self::Lapsed => write!(f, "lapsed"),
            Self::Unavailable => write!(f, "unavailable"),
        }
    }
}

/// Entitlement state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntitlementState {
    None,
    Active,
    Grace,
    BillingRetry,
    Pending,
    Expired,
    Revoked,
}

impl fmt::Display for EntitlementState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => write!(f, "none"),
            Self::Active => write!(f, "active"),
            Self::Grace => write!(f, "grace"),
            Self::BillingRetry => write!(f, "billing_retry"),
            Self::Pending => write!(f, "pending"),
            Self::Expired => write!(f, "expired"),
            Self::Revoked => write!(f, "revoked"),
        }
    }
}

/// Access mode for vault operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessMode {
    ReadWrite,
    ReadOnly,
}

impl fmt::Display for AccessMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReadWrite => write!(f, "read_write"),
            Self::ReadOnly => write!(f, "read_only"),
        }
    }
}

/// Error code for API responses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    Unavailable,
    Unauthorized,
    Conflict,
    InvalidRequest,
    EntitlementRequired,
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => write!(f, "unavailable"),
            Self::Unauthorized => write!(f, "unauthorized"),
            Self::Conflict => write!(f, "conflict"),
            Self::InvalidRequest => write!(f, "invalid_request"),
            Self::EntitlementRequired => write!(f, "entitlement_required"),
        }
    }
}

/// Push delivery provider advertised to enrolled devices.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum PushProvider {
    Fcm,
    Apns,
}

/// APNs environment accepted by the configured relay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ApnsEnvironment {
    Production,
    Sandbox,
}

/// Versioned push capability response for enrolled devices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PushConfig {
    pub version: u8,
    pub available: bool,
    pub providers: Vec<PushProvider>,
    pub apns_environment: Option<ApnsEnvironment>,
}

impl PushConfig {
    pub fn validate(&self) -> bool {
        self.version == 1
            && validate_push_configuration(self.available, &self.providers, self.apns_environment)
    }
}

/// Operator-supplied push capability configuration. The response version is
/// injected by the server to keep the wire contract stable.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PushConfigAdvertisement {
    pub available: bool,
    pub providers: Vec<PushProvider>,
    pub apns_environment: Option<ApnsEnvironment>,
}

impl PushConfigAdvertisement {
    pub fn validate(&self) -> bool {
        validate_push_configuration(self.available, &self.providers, self.apns_environment)
    }

    pub fn response(&self) -> Option<PushConfig> {
        self.validate().then(|| PushConfig {
            version: 1,
            available: self.available,
            providers: self.providers.clone(),
            apns_environment: self.apns_environment,
        })
    }
}

fn validate_push_configuration(
    available: bool,
    providers: &[PushProvider],
    apns_environment: Option<ApnsEnvironment>,
) -> bool {
    let has_apns = providers.contains(&PushProvider::Apns);
    let no_duplicates = providers.len()
        == providers
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>()
            .len();
    no_duplicates
        && match (available, has_apns, apns_environment) {
            (false, false, None) => providers.is_empty(),
            (true, true, Some(_)) => !providers.is_empty(),
            (true, false, None) => !providers.is_empty(),
            _ => false,
        }
}

// ============================================================================
// Auth DTOs
// ============================================================================

/// Request to initiate a login attempt.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoginAttemptRequest {
    pub provider: IdentityProvider,
}

/// Response containing login attempt details.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoginAttemptResponse {
    pub attempt_id: Uuid,
    pub nonce: String,
    pub expires_in_seconds: u32,
}

/// Providers that are currently available for native sign-in.
#[derive(Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NativeAuthConfigResponse {
    pub available_providers: Vec<IdentityProvider>,
}

// Intentionally no Debug for LoginAttemptResponse (sensitive)

/// Request to exchange an identity token for a session.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionExchangeRequest {
    pub attempt_id: Uuid,
    pub id_token: String,
}

// Intentionally no Debug for SessionExchangeRequest (sensitive)

/// Response containing the authenticated session token.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionResponse {
    pub session_token: String,
    pub expires_in_seconds: u32,
    pub account_id: Uuid,
}

// Intentionally no Debug for SessionResponse (sensitive)

/// Exchanges a single-use browser authorization code for a native account session.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeSessionExchangeRequest {
    pub code: String,
    pub verifier: String,
}

// Intentionally no Debug for NativeSessionExchangeRequest (sensitive)

/// Response confirming that an authenticated session remains active.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionRenewalResponse {
    pub account_id: Uuid,
    pub expires_in_seconds: u32,
}

// ============================================================================
// Account DTOs
// ============================================================================

/// Response with account details.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountResponse {
    pub account_id: Uuid,
    pub classification: AccountClassification,
    pub entitlement: EntitlementState,
    pub access: AccessMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vault_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<Uuid>,
}

/// Scheduled account deletion. `execute_after` is RFC 3339 UTC; `cancellable` is true
/// only while processing has not started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountDeletionStatus {
    pub execute_after: Option<String>,
    pub cancellable: bool,
}

// ============================================================================
// Billing DTOs
// ============================================================================

/// Request to initiate a billing session checkout.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BillingSessionRequest {
    pub operation_id: Uuid,
}

/// Response with billing session URL.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BillingSessionResponse {
    pub url: String,
}

// Intentionally no Debug for BillingSessionResponse (contains sensitive URL)

// ============================================================================
// Provisioning DTOs
// ============================================================================

/// Request to initiate device provisioning.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProvisioningRequest {
    pub operation_id: Uuid,
}

/// Response granting provisioning access.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProvisioningGrantResponse {
    pub grant: String,
    pub expires_in_seconds: u32,
}

// Intentionally no Debug for ProvisioningGrantResponse (sensitive)

/// Request to complete device provisioning.
#[derive(Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompleteProvisioningRequest {
    pub operation_id: Uuid,
    pub grant: String,
    pub device_id: Uuid,
    /// SHA256 of client-held 96-hex token (64 lowercase hex digits).
    pub credential_digest: String,
    pub public_key_profile: serde_json::Value,
    /// Base64-encoded encrypted vault check header.
    pub encrypted_vault_check_header: String,
    pub profile_fingerprint: String,
    pub key_epoch: u32,
    pub admission_public_key: String,
    pub signing_public_key: String,
    pub client_kind: enrollment::ClientKind,
    pub device_name: String,
}

// Intentionally no Debug for CompleteProvisioningRequest (sensitive)

/// Response confirming provisioning completion.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompleteProvisioningResponse {
    pub operation_id: Uuid,
    pub vault_id: Uuid,
    pub device_id: Uuid,
    pub already_provisioned: bool,
}

// ============================================================================
// Route Constants
// ============================================================================

pub mod routes {
    pub const AUTH_CONFIG: &str = "/hosted/v1/auth/config";
    pub const AUTH_ATTEMPTS: &str = "/hosted/v1/auth/attempts";
    pub const AUTH_SESSION: &str = "/hosted/v1/auth/session";
    pub const AUTH_NATIVE_SESSION: &str = "/hosted/v1/auth/native-session";
    pub const AUTH_SESSION_RENEW: &str = "/hosted/v1/auth/session/renew";
    pub const ACCOUNT: &str = "/hosted/v1/account";
    pub const ACCOUNT_DELETION: &str = "/hosted/v1/account/deletion";
    pub const ACCOUNT_DELETION_CANCEL: &str = "/hosted/v1/account/deletion/cancel";
    pub const BILLING_CHECKOUT: &str = "/hosted/v1/billing/checkout";
    pub const BILLING_PORTAL: &str = "/hosted/v1/billing/portal";
    pub const BILLING_WEBHOOK: &str = "/hosted/v1/billing/webhook";
    pub const PROVISIONING: &str = "/hosted/v1/provisioning";
    pub const PROVISIONING_COMPLETE: &str = "/hosted/v1/provisioning/complete";
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    // ========================================================================
    // Enum Tests
    // ========================================================================

    #[test]
    fn test_identity_provider_snake_case() {
        let provider = IdentityProvider::Apple;
        let json = serde_json::to_string(&provider).unwrap();
        assert_eq!(json, "\"apple\"");

        let provider = IdentityProvider::Google;
        let json = serde_json::to_string(&provider).unwrap();
        assert_eq!(json, "\"google\"");
    }

    #[test]
    fn test_identity_provider_unknown_rejects() {
        let json = json!("unknown_provider");
        let result: Result<IdentityProvider, _> = serde_json::from_value(json);
        assert!(result.is_err());
    }

    #[test]
    fn test_account_classification_snake_case() {
        assert_eq!(
            serde_json::to_string(&AccountClassification::New).unwrap(),
            "\"new\""
        );
        assert_eq!(
            serde_json::to_string(&AccountClassification::Existing).unwrap(),
            "\"existing\""
        );
        assert_eq!(
            serde_json::to_string(&AccountClassification::Incomplete).unwrap(),
            "\"incomplete\""
        );
        assert_eq!(
            serde_json::to_string(&AccountClassification::Provisioning).unwrap(),
            "\"provisioning\""
        );
        assert_eq!(
            serde_json::to_string(&AccountClassification::Pending).unwrap(),
            "\"pending\""
        );
        assert_eq!(
            serde_json::to_string(&AccountClassification::Lapsed).unwrap(),
            "\"lapsed\""
        );
        assert_eq!(
            serde_json::to_string(&AccountClassification::Unavailable).unwrap(),
            "\"unavailable\""
        );
    }

    #[test]
    fn test_account_classification_unknown_rejects() {
        let json = json!("unknown_classification");
        let result: Result<AccountClassification, _> = serde_json::from_value(json);
        assert!(result.is_err());
    }

    #[test]
    fn test_entitlement_state_snake_case() {
        assert_eq!(
            serde_json::to_string(&EntitlementState::None).unwrap(),
            "\"none\""
        );
        assert_eq!(
            serde_json::to_string(&EntitlementState::Active).unwrap(),
            "\"active\""
        );
        assert_eq!(
            serde_json::to_string(&EntitlementState::Grace).unwrap(),
            "\"grace\""
        );
        assert_eq!(
            serde_json::to_string(&EntitlementState::BillingRetry).unwrap(),
            "\"billing_retry\""
        );
        assert_eq!(
            serde_json::to_string(&EntitlementState::Pending).unwrap(),
            "\"pending\""
        );
        assert_eq!(
            serde_json::to_string(&EntitlementState::Expired).unwrap(),
            "\"expired\""
        );
        assert_eq!(
            serde_json::to_string(&EntitlementState::Revoked).unwrap(),
            "\"revoked\""
        );
    }

    #[test]
    fn test_entitlement_state_unknown_rejects() {
        let json = json!("unknown_state");
        let result: Result<EntitlementState, _> = serde_json::from_value(json);
        assert!(result.is_err());
    }

    #[test]
    fn test_access_mode_snake_case() {
        assert_eq!(
            serde_json::to_string(&AccessMode::ReadWrite).unwrap(),
            "\"read_write\""
        );
        assert_eq!(
            serde_json::to_string(&AccessMode::ReadOnly).unwrap(),
            "\"read_only\""
        );
    }

    #[test]
    fn test_access_mode_unknown_rejects() {
        let json = json!("unknown_mode");
        let result: Result<AccessMode, _> = serde_json::from_value(json);
        assert!(result.is_err());
    }

    #[test]
    fn test_error_code_snake_case() {
        assert_eq!(
            serde_json::to_string(&ErrorCode::Unavailable).unwrap(),
            "\"unavailable\""
        );
        assert_eq!(
            serde_json::to_string(&ErrorCode::Unauthorized).unwrap(),
            "\"unauthorized\""
        );
        assert_eq!(
            serde_json::to_string(&ErrorCode::Conflict).unwrap(),
            "\"conflict\""
        );
        assert_eq!(
            serde_json::to_string(&ErrorCode::InvalidRequest).unwrap(),
            "\"invalid_request\""
        );
        assert_eq!(
            serde_json::to_string(&ErrorCode::EntitlementRequired).unwrap(),
            "\"entitlement_required\""
        );
    }

    #[test]
    fn test_error_code_unknown_rejects() {
        let json = json!("unknown_error");
        let result: Result<ErrorCode, _> = serde_json::from_value(json);
        assert!(result.is_err());
    }

    // ========================================================================
    // Auth DTO Tests
    // ========================================================================

    #[test]
    fn test_login_attempt_request_unknown_fields_rejected() {
        let json_str = r#"{"provider":"google","extra":"field"}"#;
        let result: Result<LoginAttemptRequest, _> = serde_json::from_str(json_str);
        assert!(result.is_err());
    }

    #[test]
    fn test_session_exchange_request_unknown_fields_rejected() {
        let json_str = r#"{"attempt_id":"00000000-0000-0000-0000-000000000000","id_token":"token","extra":"field"}"#;
        let result: Result<SessionExchangeRequest, _> = serde_json::from_str(json_str);
        assert!(result.is_err());
    }

    #[test]
    fn session_renewal_response_roundtrips_without_a_credential() {
        let account_id = Uuid::new_v4();
        let response = SessionRenewalResponse {
            account_id,
            expires_in_seconds: SESSION_LIFETIME_SECONDS,
        };

        let json = serde_json::to_value(&response).unwrap();
        assert_eq!(json["account_id"], account_id.to_string());
        assert_eq!(json["expires_in_seconds"], 2_592_000);
        assert!(json.get("session_token").is_none());
        assert_eq!(
            serde_json::from_value::<SessionRenewalResponse>(json)
                .unwrap()
                .account_id,
            account_id
        );
    }

    // ========================================================================
    // Account DTO Tests
    // ========================================================================

    #[test]
    fn test_account_response_minimal() {
        let account_id = Uuid::new_v4();
        let response = AccountResponse {
            account_id,
            classification: AccountClassification::New,
            entitlement: EntitlementState::None,
            access: AccessMode::ReadOnly,
            vault_id: None,
            operation_id: None,
        };

        let json = serde_json::to_string(&response).unwrap();

        // Verify optional fields are omitted
        assert!(!json.contains("vault_id"));
        assert!(!json.contains("operation_id"));

        let deserialized: AccountResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.vault_id, None);
        assert_eq!(deserialized.operation_id, None);
    }

    #[test]
    fn test_account_response_unknown_classification_rejects() {
        let json_str = r#"{"account_id":"00000000-0000-0000-0000-000000000000","classification":"unknown","entitlement":"active","access":"read_write"}"#;
        let result: Result<AccountResponse, _> = serde_json::from_str(json_str);
        assert!(result.is_err());
    }

    #[test]
    fn test_account_response_unknown_entitlement_rejects() {
        let json_str = r#"{"account_id":"00000000-0000-0000-0000-000000000000","classification":"new","entitlement":"unknown","access":"read_write"}"#;
        let result: Result<AccountResponse, _> = serde_json::from_str(json_str);
        assert!(result.is_err());
    }

    #[test]
    fn test_account_response_unknown_access_rejects() {
        let json_str = r#"{"account_id":"00000000-0000-0000-0000-000000000000","classification":"new","entitlement":"active","access":"unknown"}"#;
        let result: Result<AccountResponse, _> = serde_json::from_str(json_str);
        assert!(result.is_err());
    }

    #[test]
    fn test_account_response_extra_fields_rejects() {
        let json_str = r#"{"account_id":"00000000-0000-0000-0000-000000000000","classification":"new","entitlement":"active","access":"read_write","extra_field":"should_fail"}"#;
        let result: Result<AccountResponse, _> = serde_json::from_str(json_str);
        assert!(result.is_err());
    }

    // ========================================================================
    // Billing DTO Tests
    // ========================================================================

    #[test]
    fn test_billing_session_request_unknown_fields_rejected() {
        let json_str = r#"{"operation_id":"00000000-0000-0000-0000-000000000000","extra":"field"}"#;
        let result: Result<BillingSessionRequest, _> = serde_json::from_str(json_str);
        assert!(result.is_err());
    }

    // ========================================================================
    // Provisioning DTO Tests
    // ========================================================================

    #[test]
    fn test_provisioning_request_unknown_fields_rejected() {
        let json_str = r#"{"operation_id":"00000000-0000-0000-0000-000000000000","extra":"field"}"#;
        let result: Result<ProvisioningRequest, _> = serde_json::from_str(json_str);
        assert!(result.is_err());
    }

    #[test]
    fn test_complete_provisioning_request_unknown_fields_rejected() {
        let operation_id = Uuid::new_v4();
        let device_id = Uuid::new_v4();
        let request = CompleteProvisioningRequest {
            operation_id,
            grant: "grant_xyz".to_string(),
            device_id,
            credential_digest: "a".repeat(64),
            public_key_profile: json!({"curve": "Ed25519"}),
            encrypted_vault_check_header: "aGVsbG8gd29ybGQ=".to_string(),
            profile_fingerprint: "fp".to_string(),
            key_epoch: 1,
            admission_public_key: "a".repeat(43),
            signing_public_key: "b".repeat(43),
            client_kind: enrollment::ClientKind::Desktop,
            device_name: "Desktop".into(),
        };
        let mut json_obj = serde_json::to_value(&request)
            .unwrap()
            .as_object()
            .unwrap()
            .clone();
        json_obj.insert("extra".to_string(), json!("field"));
        let result: Result<CompleteProvisioningRequest, _> =
            serde_json::from_value(serde_json::Value::Object(json_obj));
        assert!(result.is_err());
    }

    // ========================================================================
    // Display and serialization parity
    // ========================================================================

    #[test]
    fn display_matches_serialized_wire_values() {
        fn check<T: fmt::Display + Serialize>(values: &[T]) {
            for value in values {
                assert_eq!(serde_json::to_value(value).unwrap(), value.to_string());
            }
        }
        check(&[IdentityProvider::Apple, IdentityProvider::Google]);
        check(&[
            AccountClassification::New,
            AccountClassification::Existing,
            AccountClassification::Incomplete,
            AccountClassification::Provisioning,
            AccountClassification::Pending,
            AccountClassification::Lapsed,
            AccountClassification::Unavailable,
        ]);
        check(&[
            EntitlementState::None,
            EntitlementState::Active,
            EntitlementState::Grace,
            EntitlementState::BillingRetry,
            EntitlementState::Pending,
            EntitlementState::Expired,
            EntitlementState::Revoked,
        ]);
        check(&[AccessMode::ReadWrite, AccessMode::ReadOnly]);
        check(&[
            ErrorCode::Unavailable,
            ErrorCode::Unauthorized,
            ErrorCode::Conflict,
            ErrorCode::InvalidRequest,
            ErrorCode::EntitlementRequired,
        ]);
    }

    #[test]
    fn account_deletion_status_round_trips_shared_fixtures() {
        let scheduled = r#"{"execute_after":"2026-11-26T18:00:00Z","cancellable":true}"#;
        let idle = r#"{"execute_after":null,"cancellable":false}"#;

        let status: AccountDeletionStatus = serde_json::from_str(scheduled).unwrap();
        assert_eq!(
            status.execute_after.as_deref(),
            Some("2026-11-26T18:00:00Z")
        );
        assert!(status.cancellable);
        assert_eq!(serde_json::to_string(&status).unwrap(), scheduled);

        let status: AccountDeletionStatus = serde_json::from_str(idle).unwrap();
        assert_eq!(status.execute_after, None);
        assert!(!status.cancellable);
        assert_eq!(serde_json::to_string(&status).unwrap(), idle);
    }

    #[test]
    fn account_deletion_status_rejects_unknown_fields() {
        assert!(
            serde_json::from_str::<AccountDeletionStatus>(
                r#"{"execute_after":null,"cancellable":false,"unexpected":true}"#
            )
            .is_err()
        );
    }

    #[test]
    fn device_roster_roundtrips_nullable_legacy_fields_and_unknown_kind() {
        let device_id = Uuid::new_v4();
        let roster: DeviceRosterResponse = serde_json::from_value(json!({
            "devices": [{
                "device_id": device_id,
                "name": null,
                "kind": "future_client",
                "role": "device",
                "revoked": false,
                "profile_fingerprint": "fingerprint",
                "key_epoch": 1
            }]
        }))
        .unwrap();

        assert_eq!(roster.devices[0].device_id, device_id);
        assert_eq!(roster.devices[0].name, None);
        assert_eq!(roster.devices[0].kind.as_deref(), Some("future_client"));
        assert_eq!(
            serde_json::to_value(roster).unwrap()["devices"][0]["name"],
            Value::Null
        );
    }
}
pub mod account_access;
pub mod attachments;
pub mod auth_web;
pub mod beta_seats;
pub mod billing_apple;
pub mod billing_play;
pub mod billing_web;
pub mod computer_enrollment;
pub mod devices;
pub mod drafts;
pub mod enrollment;
pub mod presence;
pub mod tester_admin;
pub mod tester_admin_v2;

pub use devices::{DeviceRenameRequest, DeviceRosterDevice, DeviceRosterResponse};
pub use presence::{DevicePresence, PresenceState};
