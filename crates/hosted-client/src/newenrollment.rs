//! Opaque, transport-free enrollment request construction.

use crate::{HostedClientError, canonical_origin};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use peppy_crypto::enrollment::{
    EncryptedHandoff, EnrollmentContext, EnrollmentPurpose, EnrollmentRole as CryptoRole,
    HandoffRootPackage, PhoneClaimMacInput, TransferKeypair, VerifiedHandoff,
    derive_admission_keypair, open_handoff, phone_claim_authenticator, seal_handoff,
    sign_device_proof, verify_phone_claim_authenticator,
};
use peppy_crypto::{
    KeyProfile, RootKey, VaultCheckHeader, create_vault_check_header, derive_root_key,
    verify_vault_check_header,
};
pub use peppy_hosted_api::enrollment::ClientKind;
use peppy_hosted_api::enrollment::{
    AdmissionChallenge, AdmissionChallengeRequest, AdmissionComplete, ApproveInvitationRequest,
    ClaimInstanceRequest, ClaimInstanceResponse, ClaimInvitationRequest, CompleteAdmissionRequest,
    ConfirmInvitationRequest, CreateInvitationRequest, CreateVaultRequest, EnrollmentMethod,
    EnrollmentRole, EnrollmentState, EnrollmentTranscript, InvitationClaim, InvitationCreated,
    InvitationStatus, PhonePairingQr, ProposedDevice, SubmitVaultRequest, VaultMaterial,
    VaultRequestCreated, VaultRequestState, VaultRequestStatus,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cell::Cell;
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

mod computer;
mod manual;
mod owner;
mod phone;
mod promote;
use computer::ComputerFlow;
pub use computer::{ComputerApprovalError, ComputerClaimantView};
pub use promote::{OwnerPromotionError, promote_owner_request, verify_promote_owner_response};

const CHECKPOINT_VERSION: u8 = 3;

#[derive(Clone, Copy, PartialEq, Eq)]
enum EnrollmentMode {
    Fresh,
    ExistingOwner,
}

pub struct EnrollmentClient {
    origin: String,
    kind: ClientKind,
    device_name: String,
    device_id: Uuid,
    signing_seed: Zeroizing<[u8; 32]>,
    credential: Zeroizing<String>,
    owner: Option<OwnerMaterial>,
    computer_owner_device_id: Option<Uuid>,
    phone: Option<PhoneFlow>,
    computer: Option<ComputerFlow>,
    manual: Option<ManualAdmission>,
    vault_request: Option<VaultRequest>,
    mode: EnrollmentMode,
}

/// Locally validated owner-facing invitation status. This is intentionally a
/// presentation-neutral view: hosts never consume server-supplied SAS values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnerPhoneView {
    pub invitation_id: Uuid,
    pub state: EnrollmentState,
    pub expires_in_seconds: u32,
    pub sas: Option<String>,
    pub claim_digest: Option<String>,
}

#[derive(Clone)]
struct OwnerMaterial {
    operation_id: Uuid,
    profile: KeyProfile,
    header: VaultCheckHeader,
}

struct VaultRequest {
    request_id: Uuid,
    invite_token: Zeroizing<String>,
    display_name: String,
    secret: Zeroizing<String>,
    accepted: Cell<bool>,
}

/// Canonical invite facts that are safe to pass through host bridge arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VaultInvite {
    pub origin: String,
    pub invite_token: String,
}

/// A verified root handoff that can only be activated by native code.  It has no public root,
/// credential, or serialization accessor.
pub struct NativeIdentityActivation(VerifiedHandoff);

impl NativeIdentityActivation {
    pub fn activate(self, client: &peppy_client_core::Client) -> Result<(), HostedClientError> {
        client
            .import_verified_handoff(self.0)
            .map_err(|_| HostedClientError::Crypto)
    }

    fn prepare(&self, client: &peppy_client_core::Client) -> Result<(), HostedClientError> {
        client
            .import_verified_handoff_retryable(&self.0)
            .map_err(|_| HostedClientError::Crypto)
    }
}

/// Public, non-secret enrollment identity facts needed to configure a native client.
#[derive(Clone)]
pub struct NativeEnrollmentMetadata {
    pub vault_id: Uuid,
    pub device_id: Uuid,
    pub role: EnrollmentRole,
    pub profile: KeyProfile,
    /// Authenticated encrypted vault-check material for protected native identity storage.
    pub header: VaultCheckHeader,
}

/// Opaque enrollment result for a native host. The device credential may only be copied into
/// the host's secure store; it is never serializable or suitable for a UI/worker response.
pub struct NativeEnrollmentIdentity {
    origin: String,
    metadata: NativeEnrollmentMetadata,
    credential: Zeroizing<String>,
    activation: Option<NativeIdentityActivation>,
}

impl NativeEnrollmentIdentity {
    pub fn metadata(&self) -> &NativeEnrollmentMetadata {
        &self.metadata
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    pub fn device_credential_for_native_secure_store(&self) -> String {
        self.credential.to_string()
    }

    pub fn has_activation(&self) -> bool {
        self.activation.is_some()
    }

    pub fn into_activation(self) -> Option<NativeIdentityActivation> {
        self.activation
    }

    /// Imports the opaque verified handoff only after the native host has durably installed this
    /// identity. A failed import retains the capability for retry; success consumes it.
    pub fn activate_verified_handoff(
        &mut self,
        client: &peppy_client_core::Client,
    ) -> Result<bool, HostedClientError> {
        if !self.prepare_verified_handoff_activation(client)? {
            return Ok(false);
        }
        self.commit_verified_handoff_activation();
        Ok(true)
    }

    /// Installs a duplicate import attempt while retaining the opaque capability until the host's
    /// surrounding identity transaction (for example browser LocalWrap sealing) succeeds.
    pub fn prepare_verified_handoff_activation(
        &self,
        client: &peppy_client_core::Client,
    ) -> Result<bool, HostedClientError> {
        let Some(activation) = self.activation.as_ref() else {
            return Ok(false);
        };
        activation.prepare(client)?;
        Ok(true)
    }

    /// Commits a successful surrounding install transaction by dropping the retained capability.
    pub fn commit_verified_handoff_activation(&mut self) -> bool {
        self.activation.take().is_some()
    }
}

struct ManualAdmission {
    context: EnrollmentContext,
    profile: KeyProfile,
}

enum PhoneFlow {
    OwnerDraft {
        method: EnrollmentMethod,
        transfer: TransferKeypair,
        invitation_secret: Zeroizing<[u8; 32]>,
    },
    OwnerInvitation {
        method: EnrollmentMethod,
        invitation_id: Uuid,
        transfer: TransferKeypair,
        invitation_secret: Zeroizing<[u8; 32]>,
    },
    RecipientDraft {
        owner_transfer_public_key: [u8; 32],
        invitation_digest: String,
        transfer: TransferKeypair,
    },
    RecipientClaimed(RecipientClaim),
    PendingAdmission {
        claim: RecipientClaim,
        context: EnrollmentContext,
        root: RootKey,
        request: Zeroizing<String>,
    },
    PendingTransferAdmission {
        claim: RecipientClaim,
        context: EnrollmentContext,
        handoff: Box<VerifiedHandoff>,
        request: Zeroizing<String>,
    },
}

/// Private claimant authority retained until phone admission completes. It is never checkpointed
/// or returned through a host-facing DTO.
struct RecipientClaim {
    invitation_digest: String,
    invitation_id: Uuid,
    claim_secret: Zeroizing<String>,
    method: EnrollmentMethod,
    owner_transfer_public_key: [u8; 32],
    transfer: TransferKeypair,
}

impl PhoneFlow {
    fn recipient_claim(&self) -> Option<&RecipientClaim> {
        match self {
            Self::RecipientClaimed(claim)
            | Self::PendingAdmission { claim, .. }
            | Self::PendingTransferAdmission { claim, .. } => Some(claim),
            _ => None,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    version: u8,
    origin: String,
    kind: ClientKind,
    device_name: String,
    device_id: Uuid,
    #[serde(with = "zeroizing_serde")]
    signing_seed: Zeroizing<Vec<u8>>,
    #[serde(with = "zeroizing_serde")]
    credential: Zeroizing<String>,
    owner: Option<OwnerCheckpoint>,
    vault_request: Option<VaultRequestCheckpoint>,
    existing_owner: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckpointV2 {
    #[serde(rename = "version")]
    _version: u8,
    origin: String,
    kind: ClientKind,
    device_name: String,
    device_id: Uuid,
    #[serde(with = "zeroizing_serde")]
    signing_seed: Zeroizing<Vec<u8>>,
    #[serde(with = "zeroizing_serde")]
    credential: Zeroizing<String>,
    owner: Option<OwnerCheckpoint>,
    existing_owner: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerCheckpoint {
    operation_id: Uuid,
    profile: KeyProfile,
    header: VaultCheckHeader,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct VaultRequestCheckpoint {
    request_id: Uuid,
    #[serde(with = "zeroizing_serde")]
    invite_token: Zeroizing<String>,
    display_name: String,
    #[serde(with = "zeroizing_serde")]
    secret: Zeroizing<String>,
    #[serde(default)]
    accepted: bool,
}

mod zeroizing_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use zeroize::{Zeroize, Zeroizing};

    pub fn serialize<T: Zeroize + Serialize, S: Serializer>(
        value: &Zeroizing<T>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        T::serialize(value, serializer)
    }

    pub fn deserialize<'de, T: Zeroize + Deserialize<'de>, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Zeroizing<T>, D::Error> {
        T::deserialize(deserializer).map(Zeroizing::new)
    }
}

impl EnrollmentClient {
    pub fn new(
        origin: String,
        kind: ClientKind,
        device_name: String,
    ) -> Result<Self, HostedClientError> {
        let origin = canonical_origin(&origin)?;
        if device_name.is_empty()
            || device_name.len() > 128
            || device_name.chars().any(char::is_control)
        {
            return Err(HostedClientError::InvalidRequest);
        }
        libsodium_rs::ensure_init().map_err(|_| HostedClientError::Crypto)?;
        let mut signing_seed = [0_u8; 32];
        let mut credential_bytes = [0_u8; 48];
        libsodium_rs::random::fill_bytes(&mut signing_seed);
        libsodium_rs::random::fill_bytes(&mut credential_bytes);
        let credential = lowercase_hex(&credential_bytes);
        credential_bytes.zeroize();
        Ok(Self {
            origin,
            kind,
            device_name,
            device_id: Uuid::new_v4(),
            signing_seed: Zeroizing::new(signing_seed),
            credential: Zeroizing::new(credential),
            owner: None,
            computer_owner_device_id: None,
            phone: None,
            computer: None,
            manual: None,
            vault_request: None,
            mode: EnrollmentMode::Fresh,
        })
    }

    /// Prepares invitation-only owner state from protected, already-authenticated identity
    /// material. It does not import, replace, or expose the existing device credential.
    pub fn for_existing_owner(
        origin: String,
        kind: ClientKind,
        device_name: String,
        profile: KeyProfile,
        header: VaultCheckHeader,
    ) -> Result<Self, HostedClientError> {
        profile
            .validate()
            .map_err(|_| HostedClientError::InvalidProfile)?;
        profile
            .fingerprint()
            .map_err(|_| HostedClientError::InvalidProfile)?;
        if profile.vault_id.is_nil() || header.profile != profile {
            return Err(HostedClientError::InvalidProfile);
        }
        let mut client = Self::new(origin, kind, device_name)?;
        client.owner = Some(OwnerMaterial {
            operation_id: Uuid::new_v4(),
            profile,
            header,
        });
        client.mode = EnrollmentMode::ExistingOwner;
        Ok(client)
    }

    /// Binds computer approval to the actual enrolled owner device id read from protected
    /// credentials. Mobile hosts must call this after `for_existing_owner` using their protected
    /// device credential's id; a generated enrollment-client id is never used for this purpose.
    pub fn configure_computer_owner_device(
        &mut self,
        owner_device_id: Uuid,
    ) -> Result<(), HostedClientError> {
        if self.mode != EnrollmentMode::ExistingOwner || owner_device_id.is_nil() {
            return Err(HostedClientError::InvalidRequest);
        }
        self.computer_owner_device_id = Some(owner_device_id);
        Ok(())
    }

    fn identity_from_profile(
        &self,
        vault_id: Uuid,
        role: EnrollmentRole,
        profile: KeyProfile,
        header: VaultCheckHeader,
        passphrase: &str,
    ) -> Result<NativeEnrollmentIdentity, HostedClientError> {
        if vault_id != profile.vault_id || self.device_id.is_nil() {
            return Err(HostedClientError::InvalidRequest);
        }
        let root = derive_root_key(passphrase, &profile).map_err(|_| HostedClientError::Crypto)?;
        let _package = HandoffRootPackage::new(root, profile.clone(), header.clone())
            .map_err(|_| HostedClientError::Crypto)?;
        Ok(self.native_identity(vault_id, self.device_id, role, profile, header, None))
    }

    fn native_identity(
        &self,
        vault_id: Uuid,
        device_id: Uuid,
        role: EnrollmentRole,
        profile: KeyProfile,
        header: VaultCheckHeader,
        activation: Option<NativeIdentityActivation>,
    ) -> NativeEnrollmentIdentity {
        NativeEnrollmentIdentity {
            origin: self.origin.clone(),
            metadata: NativeEnrollmentMetadata {
                vault_id,
                device_id,
                role,
                profile,
                header,
            },
            credential: Zeroizing::new(self.credential.to_string()),
            activation,
        }
    }

    pub fn checkpoint(&self) -> Result<Vec<u8>, HostedClientError> {
        // `TransferKeypair` intentionally has no secret export API. Refusing to serialize an
        // active phone flow is safer than silently replacing its key after a restart.
        if self.phone.is_some() || self.computer.is_some() {
            return Err(HostedClientError::InvalidRequest);
        }
        serde_json::to_vec(&Checkpoint {
            version: CHECKPOINT_VERSION,
            origin: self.origin.clone(),
            kind: self.kind,
            device_name: self.device_name.clone(),
            device_id: self.device_id,
            signing_seed: Zeroizing::new(self.signing_seed.to_vec()),
            credential: Zeroizing::new(self.credential.to_string()),
            owner: self.owner.as_ref().map(|owner| OwnerCheckpoint {
                operation_id: owner.operation_id,
                profile: owner.profile.clone(),
                header: owner.header.clone(),
            }),
            vault_request: self
                .vault_request
                .as_ref()
                .map(|request| VaultRequestCheckpoint {
                    request_id: request.request_id,
                    invite_token: request.invite_token.clone(),
                    display_name: request.display_name.clone(),
                    secret: Zeroizing::new(request.secret.to_string()),
                    accepted: request.accepted.get(),
                }),
            existing_owner: self.mode == EnrollmentMode::ExistingOwner,
        })
        .map_err(|_| HostedClientError::Crypto)
    }

    pub fn restore(checkpoint: Vec<u8>) -> Result<Self, HostedClientError> {
        #[derive(Deserialize)]
        struct Version {
            version: u8,
        }
        let checkpoint = Zeroizing::new(checkpoint);
        let version = serde_json::from_slice::<Version>(&checkpoint)
            .map_err(|_| HostedClientError::InvalidRequest)?
            .version;
        let mut checkpoint = match version {
            3 => serde_json::from_slice::<Checkpoint>(&checkpoint)
                .map_err(|_| HostedClientError::InvalidRequest)?,
            2 => {
                let checkpoint: CheckpointV2 = serde_json::from_slice(&checkpoint)
                    .map_err(|_| HostedClientError::InvalidRequest)?;
                Checkpoint {
                    version: CHECKPOINT_VERSION,
                    origin: checkpoint.origin,
                    kind: checkpoint.kind,
                    device_name: checkpoint.device_name,
                    device_id: checkpoint.device_id,
                    signing_seed: checkpoint.signing_seed,
                    credential: checkpoint.credential,
                    owner: checkpoint.owner,
                    vault_request: None,
                    existing_owner: checkpoint.existing_owner,
                }
            }
            _ => return Err(HostedClientError::InvalidRequest),
        };
        if checkpoint.version != CHECKPOINT_VERSION
            || canonical_origin(&checkpoint.origin)? != checkpoint.origin
            || checkpoint.device_name.is_empty()
            || checkpoint.device_name.len() > 128
            || checkpoint.credential.len() != 96
            || !checkpoint
                .credential
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return Err(HostedClientError::InvalidRequest);
        }
        let seed: [u8; 32] = checkpoint
            .signing_seed
            .as_slice()
            .try_into()
            .map_err(|_| HostedClientError::InvalidRequest)?;
        let owner = checkpoint
            .owner
            .take()
            .map(|owner| {
                if owner.profile.vault_id.is_nil() || owner.header.profile != owner.profile {
                    return Err(HostedClientError::InvalidRequest);
                }
                Ok(OwnerMaterial {
                    operation_id: owner.operation_id,
                    profile: owner.profile,
                    header: owner.header,
                })
            })
            .transpose()?;
        if checkpoint.existing_owner && owner.is_none() {
            return Err(HostedClientError::InvalidRequest);
        }
        let vault_request = checkpoint
            .vault_request
            .take()
            .map(|request| {
                if request.display_name.is_empty()
                    || request.display_name.len() > 64
                    || request.display_name.chars().any(char::is_control)
                    || decode_b64_32(&request.invite_token).is_err()
                    || decode_b64_32(&request.secret).is_err()
                {
                    return Err(HostedClientError::InvalidRequest);
                }
                Ok(VaultRequest {
                    request_id: request.request_id,
                    invite_token: request.invite_token,
                    display_name: request.display_name,
                    secret: request.secret,
                    accepted: Cell::new(request.accepted),
                })
            })
            .transpose()?;
        Ok(Self {
            origin: std::mem::take(&mut checkpoint.origin),
            kind: checkpoint.kind,
            device_name: std::mem::take(&mut checkpoint.device_name),
            device_id: checkpoint.device_id,
            signing_seed: Zeroizing::new(seed),
            credential: checkpoint.credential,
            owner,
            computer_owner_device_id: None,
            phone: None,
            computer: None,
            manual: None,
            vault_request,
            mode: if checkpoint.existing_owner {
                EnrollmentMode::ExistingOwner
            } else {
                EnrollmentMode::Fresh
            },
        })
    }

    fn device(&self) -> Result<ProposedDevice, HostedClientError> {
        Ok(ProposedDevice {
            device_id: self.device_id,
            kind: self.kind,
            name: self.device_name.clone(),
            signing_public_key: URL_SAFE_NO_PAD.encode(self.signing_public_key()?),
        })
    }

    fn signing_public_key(&self) -> Result<[u8; 32], HostedClientError> {
        Ok(
            *libsodium_rs::crypto_sign::KeyPair::from_seed(&self.signing_seed[..])
                .map_err(|_| HostedClientError::Crypto)?
                .public_key
                .as_bytes(),
        )
    }

    fn device_secret_key(&self) -> Result<Zeroizing<[u8; 64]>, HostedClientError> {
        Ok(Zeroizing::new(
            *libsodium_rs::crypto_sign::KeyPair::from_seed(&self.signing_seed[..])
                .map_err(|_| HostedClientError::Crypto)?
                .secret_key
                .as_bytes(),
        ))
    }
}

fn parse<T: for<'de> Deserialize<'de>>(json: &str) -> Result<T, HostedClientError> {
    if json.is_empty() || json.len() > 16 * 1024 {
        return Err(HostedClientError::InvalidRequest);
    }
    serde_json::from_str(json).map_err(|_| HostedClientError::InvalidRequest)
}
fn context_from_transcript(
    value: &EnrollmentTranscript,
) -> Result<EnrollmentContext, HostedClientError> {
    Ok(EnrollmentContext {
        purpose: EnrollmentPurpose::Phone,
        canonical_origin: value.origin.clone(),
        vault_id: value.vault_id,
        fingerprint: decode_hex32(&value.fingerprint)?,
        key_epoch: value.key_epoch,
        enrollment_id: value.enrollment_id,
        server_nonce: decode_b64_32(&value.nonce)?,
        owner_transfer_public_key: decode_b64_32(&value.owner_transfer_public_key)?,
        recipient_transfer_public_key: decode_b64_32(&value.recipient_transfer_public_key)?,
        recipient_signing_public_key: decode_b64_32(&value.signing_public_key)?,
        device_id: value.device_id,
        credential_digest: decode_hex32(&value.credential_digest)?,
        role: crypto_role(value.role),
    })
}
fn decode_b64(value: &str) -> Result<Vec<u8>, HostedClientError> {
    URL_SAFE_NO_PAD
        .decode(value)
        .map_err(|_| HostedClientError::InvalidRequest)
}
fn decode_b64_24(value: &str) -> Result<[u8; 24], HostedClientError> {
    decode_b64(value)?
        .try_into()
        .map_err(|_| HostedClientError::InvalidRequest)
}
fn profile_from_value(value: serde_json::Value) -> Result<KeyProfile, HostedClientError> {
    serde_json::from_value(value).map_err(|_| HostedClientError::InvalidProfile)
}
fn validate_profile_for_context(
    profile: &KeyProfile,
    context: &EnrollmentContext,
) -> Result<(), HostedClientError> {
    if profile.vault_id != context.vault_id
        || profile.key_epoch != context.key_epoch
        || profile
            .fingerprint()
            .map_err(|_| HostedClientError::InvalidProfile)?
            != lowercase_hex(&context.fingerprint)
    {
        return Err(HostedClientError::InvalidProfile);
    }
    Ok(())
}
fn validate_verified_handoff_material(
    handoff: &VerifiedHandoff,
    profile: &KeyProfile,
    header: &VaultCheckHeader,
    context: &EnrollmentContext,
) -> Result<(), HostedClientError> {
    validate_profile_for_context(profile, context)?;
    if handoff.verified_header() != header {
        return Err(HostedClientError::InvalidProfile);
    }
    Ok(())
}

fn material_profile_header(
    material: &VaultMaterial,
) -> Result<(KeyProfile, VaultCheckHeader), HostedClientError> {
    let profile = profile_from_value(material.profile.clone())?;
    let header: VaultCheckHeader = serde_json::from_slice(&decode_b64(&material.check_header)?)
        .map_err(|_| HostedClientError::InvalidProfile)?;
    if header.profile != profile
        || material.key_epoch != profile.key_epoch
        || material.fingerprint
            != profile
                .fingerprint()
                .map_err(|_| HostedClientError::InvalidProfile)?
    {
        return Err(HostedClientError::InvalidProfile);
    }
    Ok((profile, header))
}
fn api_role(role: CryptoRole) -> EnrollmentRole {
    match role {
        CryptoRole::Owner => EnrollmentRole::Owner,
        CryptoRole::Device => EnrollmentRole::Device,
        CryptoRole::Gateway => EnrollmentRole::Gateway,
    }
}
fn client_kind_name(kind: ClientKind) -> &'static str {
    match kind {
        ClientKind::Browser => "browser",
        ClientKind::Desktop => "desktop",
        ClientKind::Android => "android",
        ClientKind::Ios => "ios",
    }
}
fn claim_authenticator_valid(
    secret: &[u8; 32],
    origin: &str,
    nonce: &str,
    owner: &[u8; 32],
    claim: &peppy_hosted_api::enrollment::InvitationPublicClaim,
) -> Result<bool, HostedClientError> {
    let token_digest = decode_b64_32(nonce)?;
    let recipient_transfer = decode_b64_32(&claim.transfer_public_key)?;
    let signing = decode_b64_32(&claim.device.signing_public_key)?;
    let digest = decode_hex32(&claim.credential_digest)?;
    let authenticator = decode_b64_32(&claim.claim_authenticator)?;
    verify_phone_claim_authenticator(
        secret,
        &PhoneClaimMacInput {
            canonical_origin: origin,
            invitation_token_digest: &token_digest,
            owner_transfer_public_key: owner,
            recipient_transfer_public_key: &recipient_transfer,
            recipient_signing_public_key: &signing,
            device_id: claim.device.device_id,
            credential_digest: &digest,
            client_kind: client_kind_name(claim.device.kind),
            device_name: &claim.device.name,
        },
        &authenticator,
    )
    .map_err(|_| HostedClientError::Crypto)
}

fn vault_material(
    profile: &KeyProfile,
    header: &VaultCheckHeader,
    admission_public_key: [u8; 32],
) -> Result<VaultMaterial, HostedClientError> {
    Ok(VaultMaterial {
        profile: serde_json::to_value(profile).map_err(|_| HostedClientError::Crypto)?,
        check_header: URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(header).map_err(|_| HostedClientError::Crypto)?),
        fingerprint: profile
            .fingerprint()
            .map_err(|_| HostedClientError::Crypto)?,
        key_epoch: profile.key_epoch,
        admission_public_key: URL_SAFE_NO_PAD.encode(admission_public_key),
    })
}
fn credential_digest(credential: &str) -> String {
    lowercase_hex(&Sha256::digest(credential.as_bytes()))
}
fn owner_phone_claim_digest(
    context: &EnrollmentContext,
    claim: &peppy_hosted_api::enrollment::InvitationPublicClaim,
) -> Result<String, HostedClientError> {
    let context = context
        .canonical_bytes()
        .map_err(|_| HostedClientError::Crypto)?;
    let claim = serde_json::to_vec(claim).map_err(|_| HostedClientError::InvalidRequest)?;
    let mut input = b"peppy-owner-phone-digest-v1\0".to_vec();
    for value in [&context, &claim] {
        input.extend_from_slice(&(value.len() as u64).to_be_bytes());
        input.extend_from_slice(value);
    }
    Ok(URL_SAFE_NO_PAD.encode(Sha256::digest(input)))
}
fn decode_hex32(value: &str) -> Result<[u8; 32], HostedClientError> {
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(HostedClientError::InvalidRequest);
    }
    let mut bytes = [0_u8; 32];
    for (index, chunk) in value.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        bytes[index] = (hex_nibble(chunk[0])? << 4) | hex_nibble(chunk[1])?;
    }
    Ok(bytes)
}
fn decode_b64_32(value: &str) -> Result<[u8; 32], HostedClientError> {
    URL_SAFE_NO_PAD
        .decode(value)
        .ok()
        .and_then(|bytes| Zeroizing::new(bytes).as_slice().try_into().ok())
        .ok_or(HostedClientError::InvalidRequest)
}
fn crypto_role(role: EnrollmentRole) -> CryptoRole {
    match role {
        EnrollmentRole::Owner => CryptoRole::Owner,
        EnrollmentRole::Device => CryptoRole::Device,
        EnrollmentRole::Gateway => CryptoRole::Gateway,
    }
}
fn hex_nibble(byte: u8) -> Result<u8, HostedClientError> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(HostedClientError::InvalidRequest),
    }
}
fn lowercase_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn normalize_username(raw: &str) -> Result<String, HostedClientError> {
    let username = raw.trim().to_ascii_lowercase();
    let valid = (1..=32).contains(&username.len())
        && username.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || (index > 0 && matches!(byte, b'.' | b'_' | b'-'))
        });
    valid
        .then_some(username)
        .ok_or(HostedClientError::InvalidRequest)
}

#[cfg(test)]
mod tests;
