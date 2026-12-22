use crate::{MobileBindingsError, NativeClient};
use peppy_crypto::{KeyProfile, VaultCheckHeader};
use peppy_hosted_client::newenrollment::{self, OwnerPromotionError};
use std::sync::Arc;
use zeroize::Zeroizing;

#[derive(uniffi::Record)]
pub struct NativeOwnerPromotionResult {
    pub role: String,
    pub already_owner: bool,
}

fn promotion_error(error: OwnerPromotionError) -> MobileBindingsError {
    match error {
        OwnerPromotionError::InvalidRequest => MobileBindingsError::InvalidRequest,
        OwnerPromotionError::InvalidProfile => MobileBindingsError::InvalidProfile,
        OwnerPromotionError::WrongPassphrase => MobileBindingsError::WrongPassphrase,
        OwnerPromotionError::Crypto => MobileBindingsError::Crypto,
    }
}

#[uniffi::export]
#[allow(clippy::too_many_arguments)] // The native ABI exposes these inputs individually.
pub fn prepare_owner_promotion_request(
    origin: String,
    vault_id: String,
    device_id: String,
    profile_json: String,
    header_json: String,
    device_token: String,
    vault_key_phrase: String,
    native_client: Arc<NativeClient>,
) -> Result<String, MobileBindingsError> {
    let vault_key_phrase = Zeroizing::new(vault_key_phrase);
    let device_token = Zeroizing::new(device_token);
    let vault_id =
        uuid::Uuid::parse_str(&vault_id).map_err(|_| MobileBindingsError::InvalidRequest)?;
    let device_id =
        uuid::Uuid::parse_str(&device_id).map_err(|_| MobileBindingsError::InvalidRequest)?;
    let profile: KeyProfile =
        serde_json::from_str(&profile_json).map_err(|_| MobileBindingsError::InvalidProfile)?;
    let header: VaultCheckHeader =
        serde_json::from_str(&header_json).map_err(|_| MobileBindingsError::InvalidProfile)?;
    if profile.vault_id != vault_id {
        return Err(MobileBindingsError::InvalidProfile);
    }
    crate::with_client(&native_client.client, |core| {
        core.unlock(&profile, &header, &vault_key_phrase)
            .map_err(|error| match error {
                peppy_client_core::Error::InvalidPassphrase => {
                    peppy_client_core::Error::WrongPassphrase
                }
                other => other,
            })
    })?;
    newenrollment::promote_owner_request(
        &origin,
        vault_id,
        device_id,
        &profile,
        &header,
        &device_token,
        &vault_key_phrase,
    )
    .map_err(promotion_error)
}

#[uniffi::export]
pub fn verify_owner_promotion_response(
    response_json: String,
    vault_id: String,
    device_id: String,
) -> Result<NativeOwnerPromotionResult, MobileBindingsError> {
    let vault_id =
        uuid::Uuid::parse_str(&vault_id).map_err(|_| MobileBindingsError::InvalidRequest)?;
    let device_id =
        uuid::Uuid::parse_str(&device_id).map_err(|_| MobileBindingsError::InvalidRequest)?;
    let response =
        newenrollment::verify_promote_owner_response(&response_json, vault_id, device_id)
            .map_err(promotion_error)?;
    Ok(NativeOwnerPromotionResult {
        role: "owner".into(),
        already_owner: response.already_owner,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NativeOpenConfig, create_vault_material, open_native_client};

    const PHRASE: &str = "alpha bravo charlie delta echo foxtrot";

    #[test]
    fn promotion_reopens_cache_and_verifies_phrase_and_profile() {
        let vault = uuid::Uuid::new_v4();
        let device = uuid::Uuid::new_v4();
        let material = create_vault_material(vault.to_string(), PHRASE.into()).unwrap();
        let path = std::env::temp_dir().join(format!("promotion-{}.db", uuid::Uuid::new_v4()));
        let open = || {
            open_native_client(NativeOpenConfig {
                database_path: path.to_string_lossy().into_owned(),
                vault_id: vault.to_string(),
                device_id: device.to_string(),
                database_key: vec![31; 32],
            })
            .unwrap()
        };
        let native = open();
        native
            .unlock(
                material.profile_json.clone(),
                material.header_json.clone(),
                PHRASE.into(),
            )
            .unwrap();
        let cache = native
            .export_native_key_cache_for_native_storage(1)
            .unwrap();
        native.dispose().unwrap();
        let native = open();
        native
            .import_native_key_cache_from_native_storage(cache)
            .unwrap();
        let profile: KeyProfile = serde_json::from_str(&material.profile_json).unwrap();
        let sender = peppy_crypto::enrollment::TransferKeypair::generate().unwrap();
        let recipient = peppy_crypto::enrollment::TransferKeypair::generate().unwrap();
        let context = peppy_crypto::enrollment::EnrollmentContext {
            purpose: peppy_crypto::enrollment::EnrollmentPurpose::Computer,
            canonical_origin: "https://enroll.example".into(),
            vault_id: vault,
            fingerprint: peppy_crypto::profile_fingerprint_bytes(&profile).unwrap(),
            key_epoch: profile.key_epoch,
            enrollment_id: uuid::Uuid::new_v4(),
            server_nonce: [2; 32],
            owner_transfer_public_key: sender.public_key(),
            recipient_transfer_public_key: recipient.public_key(),
            recipient_signing_public_key: [3; 32],
            device_id: device,
            credential_digest: [4; 32],
            role: peppy_crypto::enrollment::EnrollmentRole::Device,
        };
        assert!(matches!(
            crate::with_client(&native.client, |core| core
                .seal_computer_handoff(&sender, &context)),
            Err(MobileBindingsError::KeysUnavailable)
        ));
        let prepare = |vault_id: String, phrase: &str| {
            prepare_owner_promotion_request(
                "https://enroll.example".into(),
                vault_id,
                device.to_string(),
                material.profile_json.clone(),
                material.header_json.clone(),
                "a".repeat(96),
                phrase.into(),
                native.clone(),
            )
        };
        assert!(matches!(
            prepare(vault.to_string(), "wrong"),
            Err(MobileBindingsError::WrongPassphrase)
        ));
        assert!(matches!(
            prepare(vault.to_string(), &format!(" {PHRASE} ")),
            Err(MobileBindingsError::WrongPassphrase)
        ));
        assert!(matches!(
            prepare(uuid::Uuid::new_v4().to_string(), PHRASE),
            Err(MobileBindingsError::InvalidProfile)
        ));
        let conflicting = KeyProfile::new(vault, profile.key_epoch).unwrap();
        let conflicting_root = peppy_crypto::derive_root_key(PHRASE, &conflicting).unwrap();
        let conflicting_header =
            peppy_crypto::create_vault_check_header(&conflicting_root, conflicting.clone())
                .unwrap();
        assert!(matches!(
            prepare_owner_promotion_request(
                "https://enroll.example".into(),
                vault.to_string(),
                device.to_string(),
                serde_json::to_string(&conflicting).unwrap(),
                serde_json::to_string(&conflicting_header).unwrap(),
                "a".repeat(96),
                PHRASE.into(),
                native.clone()
            ),
            Err(MobileBindingsError::InvalidProfile)
        ));
        let request = prepare(vault.to_string(), PHRASE).unwrap();
        assert!(
            crate::with_client(&native.client, |core| core
                .seal_computer_handoff(&sender, &context))
            .is_ok()
        );
        let _: peppy_hosted_api::enrollment::PromoteOwnerRequest =
            serde_json::from_str(&request).unwrap();
        native.dispose().unwrap();
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn promotion_response_checks_identity_role_and_idempotence() {
        let vault = uuid::Uuid::new_v4();
        let device = uuid::Uuid::new_v4();
        for already_owner in [false, true] {
            let response = serde_json::json!({"vault_id": vault, "device_id": device, "role": "owner", "already_owner": already_owner});
            let verify = |value: serde_json::Value| {
                verify_owner_promotion_response(
                    value.to_string(),
                    vault.to_string(),
                    device.to_string(),
                )
            };
            let result = verify(response.clone()).unwrap();
            assert_eq!(result.role, "owner");
            assert_eq!(result.already_owner, already_owner);
            for (field, value) in [
                ("vault_id", uuid::Uuid::new_v4().to_string()),
                ("device_id", uuid::Uuid::new_v4().to_string()),
                ("role", "device".into()),
            ] {
                let mut invalid = response.clone();
                invalid[field] = value.into();
                assert!(matches!(
                    verify(invalid),
                    Err(MobileBindingsError::InvalidRequest)
                ));
            }
        }
    }
}
