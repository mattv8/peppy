//! Rust-owned hosted enrollment contracts. Native wrappers around peppy_hosted_client.
//! Hosts own HTTP and encrypted secure storage.

use super::MobileBindingsError;
use peppy_hosted_client as hc;
use std::{fmt, sync::Mutex};
use zeroize::Zeroizing;

/// Convert HostedClientError to MobileBindingsError.
fn convert_error(e: hc::HostedClientError) -> MobileBindingsError {
    match e {
        hc::HostedClientError::InvalidRequest => MobileBindingsError::InvalidRequest,
        hc::HostedClientError::InvalidProfile => MobileBindingsError::InvalidProfile,
        hc::HostedClientError::KeysUnavailable => MobileBindingsError::Crypto,
        hc::HostedClientError::Crypto => MobileBindingsError::Crypto,
    }
}

// Re-export native-facing types with minimal wrappers.

#[derive(uniffi::Object)]
pub struct NativeHostedLoginAttempt {
    inner: hc::HostedLoginAttempt,
}

#[derive(uniffi::Object)]
pub struct NativeHostedSession {
    account_id: String,
    bearer_token: Zeroizing<String>,
    expires_in_seconds: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeHostedAccount {
    pub account_id: String,
    pub classification: String,
    pub entitlement: String,
    pub access: String,
    pub vault_id: Option<String>,
    pub operation_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativeHostedProvisioningView {
    pub origin: String,
    pub account_id: String,
    pub operation_id: String,
    pub vault_id: String,
    pub device_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativePushConfig {
    pub available: bool,
    pub providers: Vec<String>,
    pub apns_environment: Option<String>,
}

/// Provider currently associated with the hosted account. `Unknown` is
/// intentionally non-purchasable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeBillingProvider {
    None,
    Stripe,
    Play,
    Unknown,
}

/// Parsed, account-bound Play billing context. `available` means a new Play
/// purchase may begin, not merely that existing Play metadata can be restored.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NativePlayBillingContext {
    pub account_id: String,
    pub available: bool,
    pub product_id: Option<String>,
    pub base_plan_ids: Vec<String>,
    pub account_binding: Option<String>,
    pub current_provider: NativeBillingProvider,
}

/// Non-entitling result of an account-bound Play purchase link attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativePlayLinkOutcome {
    Linked,
    Pending,
    BoundToOtherAccount,
    NotEntitling,
    Unknown,
}

#[derive(uniffi::Object)]
pub struct NativeHostedProvisioning {
    inner: Mutex<hc::HostedProvisioning>,
}

impl fmt::Debug for NativeHostedProvisioning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeHostedProvisioning").finish()
    }
}

// Login and session request/parse functions

#[uniffi::export]
pub fn hosted_login_request(provider: String) -> Result<String, MobileBindingsError> {
    hc::hosted_login_request(provider).map_err(convert_error)
}

#[uniffi::export]
pub fn hosted_session_request(
    attempt_id: String,
    id_token: String,
) -> Result<String, MobileBindingsError> {
    hc::hosted_session_request(attempt_id, id_token).map_err(convert_error)
}

#[uniffi::export]
pub fn parse_hosted_login_attempt(
    json: String,
) -> Result<std::sync::Arc<NativeHostedLoginAttempt>, MobileBindingsError> {
    let attempt = hc::parse_hosted_login_attempt(json).map_err(convert_error)?;
    Ok(std::sync::Arc::new(NativeHostedLoginAttempt {
        inner: attempt,
    }))
}

#[uniffi::export]
pub fn parse_hosted_session(
    json: String,
) -> Result<std::sync::Arc<NativeHostedSession>, MobileBindingsError> {
    let session = hc::parse_hosted_session(json).map_err(convert_error)?;
    Ok(std::sync::Arc::new(NativeHostedSession {
        account_id: session.account_id(),
        bearer_token: Zeroizing::new(session.bearer_token()),
        expires_in_seconds: session.expires_in_seconds(),
    }))
}

#[uniffi::export]
pub fn parse_hosted_session_renewal(
    json: String,
    expected_account_id: String,
) -> Result<u32, MobileBindingsError> {
    hc::parse_hosted_session_renewal(json, expected_account_id).map_err(convert_error)
}

#[uniffi::export]
pub fn parse_hosted_account(
    json: String,
    expected_account_id: String,
) -> Result<NativeHostedAccount, MobileBindingsError> {
    let account = hc::parse_hosted_account(json, expected_account_id).map_err(convert_error)?;
    Ok(NativeHostedAccount {
        account_id: account.account_id,
        classification: account.classification,
        entitlement: account.entitlement,
        access: account.access,
        vault_id: account.vault_id,
        operation_id: account.operation_id,
    })
}

#[uniffi::export]
pub fn generate_hosted_passphrase() -> String {
    hc::generate_hosted_passphrase()
}

#[uniffi::export]
pub fn hosted_passphrase_acceptable(passphrase: String) -> bool {
    hc::hosted_passphrase_acceptable(passphrase)
}

#[uniffi::export]
pub fn vault_profile_fingerprint(profile_json: String) -> Result<String, MobileBindingsError> {
    hc::vault_profile_fingerprint(profile_json).map_err(convert_error)
}

#[uniffi::export]
pub fn hosted_wake_relay_url(origin: String) -> Option<String> {
    hc::hosted_wake_relay_url(origin)
}

#[uniffi::export]
pub fn parse_push_config(json: String) -> Result<NativePushConfig, MobileBindingsError> {
    let config = hc::parse_push_config(json).map_err(convert_error)?;
    Ok(NativePushConfig {
        available: config.available,
        providers: config
            .providers
            .into_iter()
            .map(|provider| match provider {
                peppy_hosted_api::PushProvider::Fcm => "fcm".into(),
                peppy_hosted_api::PushProvider::Apns => "apns".into(),
            })
            .collect(),
        apns_environment: config
            .apns_environment
            .map(|environment| match environment {
                peppy_hosted_api::ApnsEnvironment::Production => "production".into(),
                peppy_hosted_api::ApnsEnvironment::Sandbox => "sandbox".into(),
            }),
    })
}

#[uniffi::export]
pub fn play_billing_context_path() -> String {
    hc::play_billing::play_billing_context_path().into()
}

#[uniffi::export]
pub fn play_billing_link_path() -> String {
    hc::play_billing::play_billing_link_path().into()
}

/// Builds the account-session-authenticated link body. The purchase token is
/// not logged or retained here; server-side idempotency is bound to that token.
#[uniffi::export]
pub fn play_billing_link_request(
    operation_id: String,
    product_id: String,
    purchase_token: String,
) -> Result<String, MobileBindingsError> {
    let operation_id =
        uuid::Uuid::parse_str(&operation_id).map_err(|_| MobileBindingsError::InvalidRequest)?;
    hc::play_billing::build_play_billing_link_request(operation_id, &product_id, &purchase_token)
        .map_err(|_| MobileBindingsError::InvalidRequest)
}

#[uniffi::export]
pub fn parse_play_billing_context(
    json: String,
    expected_account_id: String,
) -> Result<NativePlayBillingContext, MobileBindingsError> {
    let expected_account_id = uuid::Uuid::parse_str(&expected_account_id)
        .map_err(|_| MobileBindingsError::InvalidRequest)?;
    let context = hc::play_billing::parse_play_billing_context(&json, expected_account_id)
        .map_err(|_| MobileBindingsError::InvalidRequest)?;
    Ok(NativePlayBillingContext {
        account_id: context.account_id.to_string(),
        available: context.availability
            == hc::play_billing::PlayBillingContextAvailability::Available,
        product_id: context.product_id,
        base_plan_ids: context.base_plan_ids,
        account_binding: context.account_binding,
        current_provider: native_billing_provider(context.current_provider),
    })
}

#[uniffi::export]
pub fn parse_play_billing_link_response(
    json: String,
    expected_account_id: String,
) -> Result<NativePlayLinkOutcome, MobileBindingsError> {
    let expected_account_id = uuid::Uuid::parse_str(&expected_account_id)
        .map_err(|_| MobileBindingsError::InvalidRequest)?;
    let outcome = hc::play_billing::parse_play_billing_link_response(&json, expected_account_id)
        .map_err(|_| MobileBindingsError::InvalidRequest)?;
    Ok(match outcome {
        hc::play_billing::PlayBillingLinkResult::Linked => NativePlayLinkOutcome::Linked,
        hc::play_billing::PlayBillingLinkResult::Pending => NativePlayLinkOutcome::Pending,
        hc::play_billing::PlayBillingLinkResult::BoundToOtherAccount => {
            NativePlayLinkOutcome::BoundToOtherAccount
        }
        hc::play_billing::PlayBillingLinkResult::NotEntitling => {
            NativePlayLinkOutcome::NotEntitling
        }
        hc::play_billing::PlayBillingLinkResult::Unknown => NativePlayLinkOutcome::Unknown,
    })
}

fn native_billing_provider(
    provider: peppy_hosted_api::billing_play::PlayBillingProvider,
) -> NativeBillingProvider {
    match provider {
        peppy_hosted_api::billing_play::PlayBillingProvider::None => NativeBillingProvider::None,
        peppy_hosted_api::billing_play::PlayBillingProvider::Stripe => {
            NativeBillingProvider::Stripe
        }
        peppy_hosted_api::billing_play::PlayBillingProvider::Play => NativeBillingProvider::Play,
        peppy_hosted_api::billing_play::PlayBillingProvider::Unknown => {
            NativeBillingProvider::Unknown
        }
    }
}

// Provisioning functions

#[uniffi::export]
pub fn prepare_hosted_provisioning(
    origin: String,
    account_id: String,
    passphrase: String,
    client_kind: NativeHostedClientKind,
    device_name: String,
) -> Result<std::sync::Arc<NativeHostedProvisioning>, MobileBindingsError> {
    let passphrase = Zeroizing::new(passphrase);
    let provisioning = hc::prepare(
        &origin,
        &account_id,
        &passphrase,
        client_kind.into(),
        &device_name,
    )
    .map_err(convert_error)?;
    Ok(std::sync::Arc::new(NativeHostedProvisioning {
        inner: Mutex::new(provisioning),
    }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NativeHostedClientKind {
    Browser,
    Desktop,
    Android,
    Ios,
}

impl From<NativeHostedClientKind> for peppy_hosted_api::enrollment::ClientKind {
    fn from(value: NativeHostedClientKind) -> Self {
        match value {
            NativeHostedClientKind::Browser => Self::Browser,
            NativeHostedClientKind::Desktop => Self::Desktop,
            NativeHostedClientKind::Android => Self::Android,
            NativeHostedClientKind::Ios => Self::Ios,
        }
    }
}

#[uniffi::export]
pub fn restore_hosted_provisioning(
    checkpoint_bytes: Vec<u8>,
    expected_origin: String,
    expected_account_id: String,
) -> Result<std::sync::Arc<NativeHostedProvisioning>, MobileBindingsError> {
    let provisioning = hc::restore(checkpoint_bytes, &expected_origin, &expected_account_id)
        .map_err(convert_error)?;
    Ok(std::sync::Arc::new(NativeHostedProvisioning {
        inner: Mutex::new(provisioning),
    }))
}

/// Restores a protected local hosted checkpoint for an exact canonical identity.
/// This is structural validation only; hosts must keep checkpoint bytes in protected
/// local storage and verify recovered secrets against the current vault header.
#[uniffi::export]
pub fn restore_hosted_provisioning_for_identity(
    checkpoint_bytes: Vec<u8>,
    expected_origin: String,
    expected_vault_id: String,
    expected_device_id: String,
) -> Result<std::sync::Arc<NativeHostedProvisioning>, MobileBindingsError> {
    let provisioning = hc::restore_for_identity(
        checkpoint_bytes,
        &expected_origin,
        &expected_vault_id,
        &expected_device_id,
    )
    .map_err(convert_error)?;
    Ok(std::sync::Arc::new(NativeHostedProvisioning {
        inner: Mutex::new(provisioning),
    }))
}

// Method implementations

#[uniffi::export]
impl NativeHostedLoginAttempt {
    pub fn attempt_id(&self) -> String {
        self.inner.attempt_id()
    }
    pub fn nonce(&self) -> String {
        self.inner.nonce()
    }
    pub fn expires_in_seconds(&self) -> u32 {
        self.inner.expires_in_seconds()
    }
}

#[uniffi::export]
impl NativeHostedSession {
    pub fn account_id(&self) -> String {
        self.account_id.clone()
    }
    pub fn bearer_token(&self) -> String {
        self.bearer_token.to_string()
    }
    pub fn expires_in_seconds(&self) -> u32 {
        self.expires_in_seconds
    }
}

#[uniffi::export]
impl NativeHostedProvisioning {
    pub fn view(&self) -> Result<NativeHostedProvisioningView, MobileBindingsError> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| MobileBindingsError::LockPoisoned)?;
        let v = inner.view();
        Ok(NativeHostedProvisioningView {
            origin: v.origin,
            account_id: v.account_id,
            operation_id: v.operation_id,
            vault_id: v.vault_id,
            device_id: v.device_id,
        })
    }

    pub fn checkpoint(&self) -> Result<Vec<u8>, MobileBindingsError> {
        let inner = self.inner.lock().map_err(|_| MobileBindingsError::Crypto)?;
        inner.checkpoint().map_err(convert_error)
    }

    pub fn grant_request(&self) -> Result<String, MobileBindingsError> {
        let inner = self.inner.lock().map_err(|_| MobileBindingsError::Crypto)?;
        inner.grant_request().map_err(convert_error)
    }

    pub fn accept_grant(&self, response_json: String) -> Result<(), MobileBindingsError> {
        let inner = self.inner.lock().map_err(|_| MobileBindingsError::Crypto)?;
        inner.accept_grant(response_json).map_err(convert_error)
    }

    pub fn has_grant(&self) -> bool {
        self.inner.lock().is_ok_and(|inner| inner.has_grant())
    }

    pub fn complete_request(&self) -> Result<String, MobileBindingsError> {
        let inner = self.inner.lock().map_err(|_| MobileBindingsError::Crypto)?;
        inner.complete_request().map_err(convert_error)
    }

    pub fn credential_json(
        &self,
        complete_response_json: String,
    ) -> Result<String, MobileBindingsError> {
        let inner = self.inner.lock().map_err(|_| MobileBindingsError::Crypto)?;
        inner
            .credential_json(complete_response_json)
            .map_err(convert_error)
    }

    pub fn passphrase_matches(&self, passphrase: String) -> Result<bool, MobileBindingsError> {
        let passphrase = Zeroizing::new(passphrase);
        let inner = self.inner.lock().map_err(|_| MobileBindingsError::Crypto)?;
        inner.passphrase_matches(&passphrase).map_err(convert_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASSPHRASE: &str = "alpha bravo charlie delta echo foxtrot";
    const ORIGIN: &str = "https://peppy.example";

    #[test]
    fn provisioning_material_unlocks_serializes_and_restores_without_plaintext() {
        let account = uuid::Uuid::new_v4().to_string();
        let prepared = prepare_hosted_provisioning(
            ORIGIN.into(),
            account.clone(),
            PASSPHRASE.into(),
            NativeHostedClientKind::Android,
            "test device".into(),
        )
        .expect("valid local preparation");
        assert!(prepared.passphrase_matches(PASSPHRASE.into()).unwrap());
        assert!(
            !prepared
                .passphrase_matches("wrong phrase with sufficient length here".into())
                .unwrap()
        );
        let grant = format!("pgr_{}", "a".repeat(64));
        prepared
            .accept_grant(serde_json::json!({"grant": grant, "expires_in_seconds": 60}).to_string())
            .unwrap();
        let complete = prepared.complete_request().unwrap();
        assert!(!complete.contains(PASSPHRASE));
        assert!(!complete.contains("pst_"));
        let checkpoint = prepared.checkpoint().unwrap();
        let restored = restore_hosted_provisioning(checkpoint, ORIGIN.into(), account).unwrap();
        assert_eq!(complete, restored.complete_request().unwrap());
        assert!(
            restore_hosted_provisioning(
                vec![b'{'; 64 * 1024 + 1],
                ORIGIN.into(),
                uuid::Uuid::new_v4().to_string()
            )
            .is_err()
        );
    }

    #[test]
    fn poisoned_provisioning_view_lock_returns_a_typed_error() {
        let prepared = prepare_hosted_provisioning(
            ORIGIN.into(),
            uuid::Uuid::new_v4().to_string(),
            PASSPHRASE.into(),
            NativeHostedClientKind::Android,
            "test device".into(),
        )
        .expect("valid local preparation");
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = prepared.inner.lock().expect("lock is initially available");
            panic!("poison provisioning view lock");
        }));

        assert!(matches!(
            prepared.view(),
            Err(MobileBindingsError::LockPoisoned)
        ));
    }

    #[test]
    fn session_and_account_contracts_fail_closed() {
        let account = uuid::Uuid::new_v4();
        assert!(parse_hosted_session(
            serde_json::json!({"account_id": account, "session_token": "missing", "expires_in_seconds": 60}).to_string()
        ).is_err());
        assert!(parse_hosted_account(
            serde_json::json!({"account_id": account, "classification": "new", "entitlement": "none", "access": "read_write"}).to_string(),
            uuid::Uuid::new_v4().to_string()
        ).is_err());
    }

    #[test]
    fn play_billing_wrappers_are_account_bound_and_fail_closed() {
        let account_id = uuid::Uuid::new_v4();
        let context = serde_json::json!({
            "account_id": account_id,
            "available": true,
            "product_id": "peppy_pro",
            "base_plan_ids": ["monthly"],
            "account_binding": "stable_opaque_binding",
            "current_provider": "none"
        });
        assert!(
            parse_play_billing_context(context.to_string(), account_id.to_string())
                .unwrap()
                .available
        );
        assert!(
            parse_play_billing_context(context.to_string(), uuid::Uuid::new_v4().to_string())
                .is_err()
        );

        let link = serde_json::json!({"account_id": account_id, "outcome": "future"});
        assert_eq!(
            parse_play_billing_link_response(link.to_string(), account_id.to_string()).unwrap(),
            NativePlayLinkOutcome::Unknown
        );

        assert!(
            play_billing_link_request(
                "not-a-uuid".into(),
                "peppy_pro".into(),
                "purchase-token".into()
            )
            .is_err()
        );
        assert!(parse_play_billing_context(context.to_string(), "not-a-uuid".into()).is_err());
        assert!(parse_play_billing_link_response(link.to_string(), "not-a-uuid".into()).is_err());
        assert!(
            parse_play_billing_link_response(link.to_string(), uuid::Uuid::new_v4().to_string())
                .is_err()
        );
    }

    #[test]
    fn session_renewal_wrapper_validates_account_and_lifetime() {
        let account = uuid::Uuid::new_v4();
        let renewal = serde_json::json!({
            "account_id": account,
            "expires_in_seconds": 2_592_000,
        });
        assert_eq!(
            parse_hosted_session_renewal(renewal.to_string(), account.to_string()).unwrap(),
            2_592_000
        );
        assert!(
            parse_hosted_session_renewal(renewal.to_string(), uuid::Uuid::new_v4().to_string())
                .is_err()
        );
    }

    #[test]
    fn vault_profile_fingerprint_validates_and_matches_crypto_vector() {
        let profile = peppy_client_core::KeyProfile {
            crypto_suite: peppy_crypto::CRYPTO_SUITE_1,
            salt: [7; 16],
            vault_id: uuid::Uuid::nil(),
            key_epoch: 9,
        };
        let json = serde_json::to_string(&profile).unwrap();
        assert_eq!(
            vault_profile_fingerprint(json).unwrap(),
            "5ce360c831ed3dc1c6616e8da679df33bebfa29f98227adf707b2f2fa2abf134"
        );
        assert!(vault_profile_fingerprint("not json".into()).is_err());
        assert!(vault_profile_fingerprint("{}".into()).is_err());
    }

    #[test]
    fn rejects_complete_response_with_wrong_operation_vault_device() {
        let account = uuid::Uuid::new_v4().to_string();
        let prepared = prepare_hosted_provisioning(
            ORIGIN.into(),
            account.clone(),
            PASSPHRASE.into(),
            NativeHostedClientKind::Android,
            "test device".into(),
        )
        .expect("valid local preparation");
        let grant = format!("pgr_{}", "a".repeat(64));
        prepared
            .accept_grant(serde_json::json!({"grant": grant, "expires_in_seconds": 60}).to_string())
            .unwrap();
        let complete = prepared.complete_request().unwrap();

        let view = prepared.view().unwrap();

        // Test wrong operation_id
        let wrong_op = serde_json::json!({
            "operation_id": uuid::Uuid::new_v4().to_string(),
            "vault_id": view.vault_id,
            "device_id": view.device_id,
        });
        assert!(prepared.credential_json(wrong_op.to_string()).is_err());

        // Test wrong vault_id
        let wrong_vault = serde_json::json!({
            "operation_id": view.operation_id,
            "vault_id": uuid::Uuid::new_v4().to_string(),
            "device_id": view.device_id,
        });
        assert!(prepared.credential_json(wrong_vault.to_string()).is_err());

        // Test wrong device_id
        let wrong_device = serde_json::json!({
            "operation_id": view.operation_id,
            "vault_id": view.vault_id,
            "device_id": uuid::Uuid::new_v4().to_string(),
        });
        assert!(prepared.credential_json(wrong_device.to_string()).is_err());

        // Verify material still intact after failures
        assert_eq!(complete, prepared.complete_request().unwrap());
    }

    #[test]
    fn rejects_checkpoint_origin_and_account_mismatch() {
        let account = uuid::Uuid::new_v4().to_string();
        let prepared = prepare_hosted_provisioning(
            ORIGIN.into(),
            account.clone(),
            PASSPHRASE.into(),
            NativeHostedClientKind::Android,
            "test device".into(),
        )
        .expect("valid local preparation");
        let checkpoint = prepared.checkpoint().unwrap();

        // Wrong origin
        assert!(
            restore_hosted_provisioning(
                checkpoint.clone(),
                "https://wrong.example".into(),
                account.clone()
            )
            .is_err()
        );

        // Wrong account
        assert!(
            restore_hosted_provisioning(
                checkpoint,
                ORIGIN.into(),
                uuid::Uuid::new_v4().to_string()
            )
            .is_err()
        );
    }

    #[test]
    fn identity_restore_wraps_the_native_structural_checkpoint_helper() {
        let prepared = prepare_hosted_provisioning(
            ORIGIN.into(),
            uuid::Uuid::new_v4().to_string(),
            PASSPHRASE.into(),
            NativeHostedClientKind::Android,
            "test device".into(),
        )
        .expect("valid local preparation");
        let view = prepared.view().unwrap();
        let checkpoint = prepared.checkpoint().unwrap();

        let restored = restore_hosted_provisioning_for_identity(
            checkpoint.clone(),
            ORIGIN.into(),
            view.vault_id.clone(),
            view.device_id.clone(),
        )
        .expect("exact identity restores without an account session");
        assert_eq!(restored.view().unwrap(), view);
        assert!(
            restore_hosted_provisioning_for_identity(
                checkpoint,
                ORIGIN.into(),
                uuid::Uuid::new_v4().to_string(),
                view.device_id,
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_noncanonical_device_operation_vault_uuids() {
        let account = uuid::Uuid::new_v4().to_string();
        let prepared = prepare_hosted_provisioning(
            ORIGIN.into(),
            account.clone(),
            PASSPHRASE.into(),
            NativeHostedClientKind::Android,
            "test device".into(),
        )
        .expect("valid local preparation");
        let checkpoint = prepared.checkpoint().unwrap();

        #[derive(serde::Deserialize, serde::Serialize)]
        #[serde(deny_unknown_fields)]
        struct Checkpoint {
            version: u8,
            origin: String,
            account_id: String,
            operation_id: String,
            vault_id: String,
            device_id: String,
            token: String,
            profile: peppy_client_core::KeyProfile,
            header: peppy_crypto::VaultCheckHeader,
            profile_fingerprint: String,
            grant: Option<String>,
            client_kind: peppy_hosted_api::enrollment::ClientKind,
            device_name: String,
            signing_seed: Vec<u8>,
            admission_public_key: String,
        }

        let mut value: Checkpoint = serde_json::from_slice(&checkpoint).unwrap();
        let original_op = value.operation_id.clone();

        // Non-canonical operation UUID (uppercase)
        value.operation_id = original_op.to_uppercase();
        let tampered_json = serde_json::to_vec(&value).unwrap();
        assert!(
            restore_hosted_provisioning(tampered_json, ORIGIN.into(), account.clone()).is_err(),
            "non-canonical operation UUID should be rejected"
        );

        // Restore original for next test
        value.operation_id = original_op.clone();

        // Nil UUID in vault field
        value.vault_id = "00000000-0000-0000-0000-000000000000".to_string();
        let nil_json = serde_json::to_vec(&value).unwrap();
        assert!(
            restore_hosted_provisioning(nil_json, ORIGIN.into(), account.clone()).is_err(),
            "nil vault UUID should be rejected"
        );
    }

    #[test]
    fn rejects_tampered_profile_and_header() {
        let account = uuid::Uuid::new_v4().to_string();
        let prepared = prepare_hosted_provisioning(
            ORIGIN.into(),
            account.clone(),
            PASSPHRASE.into(),
            NativeHostedClientKind::Android,
            "test device".into(),
        )
        .expect("valid local preparation");
        let checkpoint = prepared.checkpoint().unwrap();

        #[derive(serde::Deserialize, serde::Serialize)]
        #[serde(deny_unknown_fields)]
        struct Checkpoint {
            version: u8,
            origin: String,
            account_id: String,
            operation_id: String,
            vault_id: String,
            device_id: String,
            token: String,
            profile: peppy_client_core::KeyProfile,
            header: peppy_crypto::VaultCheckHeader,
            profile_fingerprint: String,
            grant: Option<String>,
            client_kind: peppy_hosted_api::enrollment::ClientKind,
            device_name: String,
            signing_seed: Vec<u8>,
            admission_public_key: String,
        }

        let mut value: Checkpoint = serde_json::from_slice(&checkpoint).unwrap();
        let original_profile = value.profile.clone();

        // Tamper with profile key_epoch
        value.profile.key_epoch = 2;
        let tampered_json = serde_json::to_vec(&value).unwrap();
        assert!(
            restore_hosted_provisioning(tampered_json, ORIGIN.into(), account.clone()).is_err(),
            "tampered key_epoch should be rejected"
        );

        // Restore original and test header mismatch
        value.profile = original_profile.clone();
        value.header.profile =
            peppy_client_core::KeyProfile::new(uuid::Uuid::new_v4(), 1).expect("valid profile");
        let header_mismatch = serde_json::to_vec(&value).unwrap();
        assert!(
            restore_hosted_provisioning(header_mismatch, ORIGIN.into(), account.clone()).is_err(),
            "mismatched header profile should be rejected"
        );
    }
}
