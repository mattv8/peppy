//! Manual admission enrollment steps for the hosted client.

use super::*;

impl EnrollmentClient {
    pub fn manual_challenge_request(
        &self,
        vault_id: Option<String>,
        vault_owner: Option<String>,
    ) -> Result<String, HostedClientError> {
        if self.mode != EnrollmentMode::Fresh {
            return Err(HostedClientError::InvalidRequest);
        }
        let vault_id = vault_id
            .map(|value| Uuid::parse_str(&value).map_err(|_| HostedClientError::InvalidRequest))
            .transpose()?;
        serde_json::to_string(&AdmissionChallengeRequest {
            device: self.device()?,
            vault_id,
            vault_owner,
            credential_digest: credential_digest(&self.credential),
        })
        .map_err(|_| HostedClientError::InvalidRequest)
    }

    pub fn complete_manual_challenge_request(
        &mut self,
        challenge_json: String,
        passphrase: String,
    ) -> Result<String, HostedClientError> {
        let passphrase = Zeroizing::new(passphrase);
        if self.mode != EnrollmentMode::Fresh {
            return Err(HostedClientError::InvalidRequest);
        }
        let challenge: AdmissionChallenge =
            serde_json::from_str(&challenge_json).map_err(|_| HostedClientError::InvalidRequest)?;
        if challenge.device != self.device()?
            || challenge.credential_digest != credential_digest(&self.credential)
        {
            return Err(HostedClientError::InvalidRequest);
        }
        let profile: KeyProfile = serde_json::from_value(challenge.profile.clone())
            .map_err(|_| HostedClientError::InvalidProfile)?;
        if profile.vault_id != challenge.vault_id
            || profile.key_epoch != challenge.key_epoch
            || profile
                .fingerprint()
                .map_err(|_| HostedClientError::InvalidProfile)?
                != challenge.fingerprint
        {
            return Err(HostedClientError::InvalidProfile);
        }
        let root = derive_root_key(&passphrase, &profile).map_err(|_| HostedClientError::Crypto)?;
        let context = EnrollmentContext {
            purpose: EnrollmentPurpose::Manual,
            canonical_origin: self.origin.clone(),
            vault_id: challenge.vault_id,
            fingerprint: decode_hex32(&challenge.fingerprint)?,
            key_epoch: challenge.key_epoch,
            enrollment_id: challenge.enrollment_id,
            server_nonce: decode_b64_32(&challenge.nonce)?,
            owner_transfer_public_key: [0; 32],
            recipient_transfer_public_key: [0; 32],
            recipient_signing_public_key: self.signing_public_key()?,
            device_id: self.device_id,
            credential_digest: decode_hex32(&challenge.credential_digest)?,
            role: crypto_role(challenge.requested_role),
        };
        let admission_signature = URL_SAFE_NO_PAD.encode(
            derive_admission_keypair(&root)
                .map_err(|_| HostedClientError::Crypto)?
                .sign_context(&context)
                .map_err(|_| HostedClientError::Crypto)?,
        );
        let device_signature = URL_SAFE_NO_PAD.encode(
            sign_device_proof(&*self.device_secret_key()?, &context)
                .map_err(|_| HostedClientError::Crypto)?,
        );
        let request = serde_json::to_string(&CompleteAdmissionRequest {
            admission_signature,
            device_signature,
            credential_digest: credential_digest(&self.credential),
        })
        .map_err(|_| HostedClientError::InvalidRequest)?;
        self.manual = Some(ManualAdmission { context, profile });
        Ok(request)
    }

    /// Finalizes a manual admission only after validating the original signed challenge context.
    pub fn finish_manual_admission(
        &mut self,
        response_json: String,
        passphrase: String,
    ) -> Result<NativeEnrollmentIdentity, HostedClientError> {
        let passphrase = Zeroizing::new(passphrase);
        let complete: AdmissionComplete = parse(&response_json)?;
        if self.mode != EnrollmentMode::Fresh {
            return Err(HostedClientError::InvalidRequest);
        }
        let manual = self
            .manual
            .as_ref()
            .ok_or(HostedClientError::InvalidRequest)?;
        if complete.vault_id != manual.context.vault_id
            || complete.device_id != manual.context.device_id
            || complete.role != api_role(manual.context.role)
        {
            return Err(HostedClientError::InvalidRequest);
        }
        let (profile, header) = material_profile_header(&complete.material)?;
        if profile != manual.profile {
            return Err(HostedClientError::InvalidProfile);
        }
        let identity = self.identity_from_profile(
            complete.vault_id,
            complete.role,
            profile,
            header,
            &passphrase,
        )?;
        self.manual = None;
        Ok(identity)
    }
}
