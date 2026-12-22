use super::*;
use peppy_crypto::CryptoError;
use peppy_hosted_api::enrollment::{PromoteOwnerRequest, PromoteOwnerResponse};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnerPromotionError {
    InvalidRequest,
    InvalidProfile,
    WrongPassphrase,
    Crypto,
}

pub fn promote_owner_request(
    origin: &str,
    vault_id: Uuid,
    device_id: Uuid,
    profile: &KeyProfile,
    header: &VaultCheckHeader,
    device_token: &str,
    passphrase: &str,
) -> Result<String, OwnerPromotionError> {
    let canonical_origin =
        canonical_origin(origin).map_err(|_| OwnerPromotionError::InvalidRequest)?;
    if vault_id.is_nil()
        || device_id.is_nil()
        || device_token.len() != 96
        || !device_token.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(OwnerPromotionError::InvalidRequest);
    }
    profile
        .validate()
        .map_err(|_| OwnerPromotionError::InvalidProfile)?;
    if profile.vault_id != vault_id || header.profile != *profile {
        return Err(OwnerPromotionError::InvalidProfile);
    }
    let fingerprint = profile
        .fingerprint()
        .map_err(|_| OwnerPromotionError::InvalidProfile)?;
    let fingerprint_bytes =
        decode_hex32(&fingerprint).map_err(|_| OwnerPromotionError::InvalidProfile)?;
    let passphrase = Zeroizing::new(passphrase.to_owned());
    let root = derive_root_key(&passphrase, profile).map_err(|error| match error {
        CryptoError::SurroundingWhitespace => OwnerPromotionError::WrongPassphrase,
        CryptoError::UnsupportedSuite | CryptoError::InvalidProfile => {
            OwnerPromotionError::InvalidProfile
        }
        _ => OwnerPromotionError::Crypto,
    })?;
    verify_vault_check_header(&root, profile, header).map_err(|error| match error {
        CryptoError::AuthenticationFailed => OwnerPromotionError::WrongPassphrase,
        CryptoError::InvalidProfile => OwnerPromotionError::InvalidProfile,
        _ => OwnerPromotionError::Crypto,
    })?;
    let digest = Zeroizing::new(<[u8; 32]>::from(Sha256::digest(device_token.as_bytes())));
    let context = EnrollmentContext {
        purpose: EnrollmentPurpose::OwnerPromotion,
        canonical_origin,
        vault_id,
        fingerprint: fingerprint_bytes,
        key_epoch: profile.key_epoch,
        enrollment_id: Uuid::nil(),
        server_nonce: [0; 32],
        owner_transfer_public_key: [0; 32],
        recipient_transfer_public_key: [0; 32],
        recipient_signing_public_key: [0; 32],
        device_id,
        credential_digest: *digest,
        role: CryptoRole::Owner,
    };
    let signature = derive_admission_keypair(&root)
        .and_then(|key| key.sign_context(&context))
        .map_err(|_| OwnerPromotionError::Crypto)?;
    serde_json::to_string(&PromoteOwnerRequest {
        key_epoch: profile.key_epoch,
        profile_fingerprint: fingerprint,
        admission_signature: URL_SAFE_NO_PAD.encode(signature),
    })
    .map_err(|_| OwnerPromotionError::Crypto)
}

pub fn verify_promote_owner_response(
    response_json: &str,
    expected_vault_id: Uuid,
    expected_device_id: Uuid,
) -> Result<PromoteOwnerResponse, OwnerPromotionError> {
    let response: PromoteOwnerResponse =
        serde_json::from_str(response_json).map_err(|_| OwnerPromotionError::InvalidRequest)?;
    if response.vault_id != expected_vault_id
        || response.device_id != expected_device_id
        || response.role != EnrollmentRole::Owner
    {
        return Err(OwnerPromotionError::InvalidRequest);
    }
    Ok(response)
}
