//! Phone admission and approval enrollment steps for the hosted client.

use super::*;

impl EnrollmentClient {
    /// Returns the active owner invitation id after the server has created it.
    pub fn owner_invitation_id(&self) -> Option<Uuid> {
        match self.phone.as_ref()? {
            PhoneFlow::OwnerInvitation { invitation_id, .. } => Some(*invitation_id),
            _ => None,
        }
    }

    /// Returns the active owner invitation method after the server has created it.
    pub fn owner_phone_method(&self) -> Option<EnrollmentMethod> {
        match self.phone.as_ref()? {
            PhoneFlow::OwnerInvitation { method, .. } => Some(*method),
            _ => None,
        }
    }

    /// Clears an owner invitation only after its id-addressed server cancellation succeeded.
    pub fn clear_cancelled_owner_invitation(
        &mut self,
        invitation_id: Uuid,
    ) -> Result<(), HostedClientError> {
        match self.phone.as_ref() {
            None => Ok(()),
            Some(PhoneFlow::OwnerInvitation {
                invitation_id: active_id,
                ..
            }) if *active_id == invitation_id => {
                self.phone = None;
                Ok(())
            }
            _ => Err(HostedClientError::InvalidRequest),
        }
    }

    /// Parses an owner invitation status. Claim-less terminal status is trusted only because the
    /// native host fetched it from the active invitation's id-addressed endpoint.
    pub fn owner_phone_view(
        &self,
        status_json: String,
    ) -> Result<OwnerPhoneView, HostedClientError> {
        let status: InvitationStatus = parse(&status_json)?;
        let invitation_id = self
            .owner_invitation_id()
            .ok_or(HostedClientError::InvalidRequest)?;
        let transcript_matches = || match status.transcript.as_ref() {
            Some(transcript) => transcript.enrollment_id == invitation_id,
            None => true,
        };

        let (sas, claim_digest) = match status.state {
            EnrollmentState::Waiting | EnrollmentState::Expired | EnrollmentState::Denied => {
                if !transcript_matches() {
                    return Err(HostedClientError::InvalidRequest);
                }
                (None, None)
            }
            EnrollmentState::Claimed => {
                let context = self.phone_context(&status)?;
                let digest = owner_phone_claim_digest(
                    &context,
                    status
                        .claim
                        .as_ref()
                        .ok_or(HostedClientError::InvalidRequest)?,
                )?;
                (
                    Some(context.sas().map_err(|_| HostedClientError::Crypto)?),
                    Some(digest),
                )
            }
            EnrollmentState::Approved => {
                let context = self.phone_context(&status)?;
                let claim = status
                    .claim
                    .as_ref()
                    .ok_or(HostedClientError::InvalidRequest)?;
                (None, Some(owner_phone_claim_digest(&context, claim)?))
            }
            EnrollmentState::Confirmed | EnrollmentState::Consumed => {
                self.phone_context(&status)?;
                (None, None)
            }
        };
        Ok(OwnerPhoneView {
            invitation_id,
            state: status.state,
            expires_in_seconds: status.expires_in_seconds,
            sas,
            claim_digest,
        })
    }

    /// Starts an owner invitation. The X25519 secret never leaves this opaque state.
    pub fn create_phone_invitation(
        &mut self,
        method: EnrollmentMethod,
    ) -> Result<String, HostedClientError> {
        if self.owner.is_none() || self.phone.is_some() {
            return Err(HostedClientError::InvalidRequest);
        }
        let transfer = TransferKeypair::generate().map_err(|_| HostedClientError::Crypto)?;
        let mut secret = [0; 32];
        libsodium_rs::random::fill_bytes(&mut secret);
        let request = CreateInvitationRequest {
            method,
            transfer_public_key: URL_SAFE_NO_PAD.encode(transfer.public_key()),
            invitation_token_digest: URL_SAFE_NO_PAD.encode(Sha256::digest(secret)),
        };
        self.phone = Some(PhoneFlow::OwnerDraft {
            method,
            transfer,
            invitation_secret: Zeroizing::new(secret),
        });
        serde_json::to_string(&request).map_err(|_| HostedClientError::InvalidRequest)
    }

    /// Binds the server-created id and QR token to the key generated for this invitation.
    pub fn consume_created_invitation(
        &mut self,
        created_json: String,
    ) -> Result<(), HostedClientError> {
        let created: InvitationCreated = parse(&created_json)?;
        let flow = self.phone.take().ok_or(HostedClientError::InvalidRequest)?;
        let PhoneFlow::OwnerDraft {
            method,
            transfer,
            invitation_secret,
        } = flow
        else {
            return Err(HostedClientError::InvalidRequest);
        };
        if created.invitation_id.is_nil() || !(1..=300).contains(&created.expires_in_seconds) {
            return Err(HostedClientError::InvalidRequest);
        }
        self.phone = Some(PhoneFlow::OwnerInvitation {
            method,
            invitation_id: created.invitation_id,
            transfer,
            invitation_secret,
        });
        Ok(())
    }

    pub fn get_qr_payload(&self) -> Result<String, HostedClientError> {
        let PhoneFlow::OwnerInvitation {
            transfer,
            invitation_secret,
            ..
        } = self
            .phone
            .as_ref()
            .ok_or(HostedClientError::InvalidRequest)?
        else {
            return Err(HostedClientError::InvalidRequest);
        };
        serde_json::to_string(&PhonePairingQr {
            version: 1,
            purpose: "connect_phone".into(),
            origin: self.origin.clone(),
            invitation_token: URL_SAFE_NO_PAD.encode(**invitation_secret),
            transfer_public_key: URL_SAFE_NO_PAD.encode(transfer.public_key()),
        })
        .map_err(|_| HostedClientError::InvalidRequest)
    }

    /// Parses a QR locally and constructs the phone claim with this device's independent keys.
    pub fn claim_phone_invitation(&mut self, qr_json: String) -> Result<String, HostedClientError> {
        let qr_json = Zeroizing::new(qr_json);
        if self.phone.is_some() || self.manual.is_some() {
            return Err(HostedClientError::InvalidRequest);
        }
        let mut qr: PhonePairingQr = parse(&qr_json)?;
        let invitation_token = Zeroizing::new(std::mem::take(&mut qr.invitation_token));
        if qr.version != 1
            || qr.purpose != "connect_phone"
            || qr.origin != self.origin
            || decode_b64_32(&invitation_token).is_err()
            || decode_b64_32(&qr.transfer_public_key).is_err()
        {
            return Err(HostedClientError::InvalidRequest);
        }
        let transfer = TransferKeypair::generate().map_err(|_| HostedClientError::Crypto)?;
        let secret = Zeroizing::new(decode_b64_32(&invitation_token)?);
        let token_digest: [u8; 32] = Sha256::digest(secret.as_slice()).into();
        let owner_transfer_public_key = decode_b64_32(&qr.transfer_public_key)?;
        let recipient_transfer_public_key = transfer.public_key();
        let device = self.device()?;
        let digest = credential_digest(&self.credential);
        let credential_digest = decode_hex32(&digest)?;
        let authenticator = phone_claim_authenticator(
            &secret,
            &PhoneClaimMacInput {
                canonical_origin: &self.origin,
                invitation_token_digest: &token_digest,
                owner_transfer_public_key: &owner_transfer_public_key,
                recipient_transfer_public_key: &recipient_transfer_public_key,
                recipient_signing_public_key: &self.signing_public_key()?,
                device_id: self.device_id,
                credential_digest: &credential_digest,
                client_kind: client_kind_name(self.kind),
                device_name: &self.device_name,
            },
        )
        .map_err(|_| HostedClientError::Crypto)?;
        let request = ClaimInvitationRequest {
            invitation_token_digest: URL_SAFE_NO_PAD.encode(token_digest),
            claim_authenticator: URL_SAFE_NO_PAD.encode(authenticator),
            device,
            transfer_public_key: URL_SAFE_NO_PAD.encode(recipient_transfer_public_key),
            credential_digest: digest,
        };
        self.phone = Some(PhoneFlow::RecipientDraft {
            owner_transfer_public_key,
            invitation_digest: URL_SAFE_NO_PAD.encode(token_digest),
            transfer,
        });
        serde_json::to_string(&request).map_err(|_| HostedClientError::InvalidRequest)
    }

    /// Pins the server claim response to the scanned QR and the locally generated recipient key.
    pub fn consume_claim_response(&mut self, claim_json: String) -> Result<(), HostedClientError> {
        let claim: InvitationClaim = parse(&claim_json)?;
        let flow = self.phone.take().ok_or(HostedClientError::InvalidRequest)?;
        let PhoneFlow::RecipientDraft {
            owner_transfer_public_key: pinned_owner_key,
            invitation_digest,
            transfer,
        } = flow
        else {
            return Err(HostedClientError::InvalidRequest);
        };
        if claim.origin != self.origin
            || claim.vault_id.is_nil()
            || claim.key_epoch == 0
            || decode_hex32(&claim.fingerprint).is_err()
            || decode_b64_32(&claim.claim_secret).is_err()
            || !(1..=300).contains(&claim.expires_in_seconds)
        {
            return Err(HostedClientError::InvalidRequest);
        }
        let owner_transfer_public_key = decode_b64_32(&claim.owner_transfer_public_key)?;
        if owner_transfer_public_key != pinned_owner_key {
            return Err(HostedClientError::InvalidRequest);
        }
        self.phone = Some(PhoneFlow::RecipientClaimed(RecipientClaim {
            invitation_digest,
            invitation_id: claim.invitation_id,
            claim_secret: Zeroizing::new(claim.claim_secret),
            method: claim.method,
            owner_transfer_public_key,
            transfer,
        }));
        Ok(())
    }

    /// Native/worker transport descriptor for claimant-authenticated invitation status polling.
    /// This intentionally contains the claim secret and must never be returned to a UI surface.
    pub fn phone_status_request(&self) -> Result<String, HostedClientError> {
        let claim = self
            .phone
            .as_ref()
            .and_then(PhoneFlow::recipient_claim)
            .ok_or(HostedClientError::InvalidRequest)?;
        serde_json::to_string(&serde_json::json!({
            "method": "GET",
            "path": format!("/v1/enrollment/invitations/{}", claim.invitation_id),
            "headers": { "Peppy-Claim-Secret": claim.claim_secret.to_string() },
        }))
        .map_err(|_| HostedClientError::InvalidRequest)
    }

    /// Claimants have no DELETE authority; this only abandons local protected flow state.
    pub fn cancel_phone_flow(&mut self) -> Result<(), HostedClientError> {
        if !matches!(
            self.phone.as_ref(),
            Some(PhoneFlow::RecipientDraft { .. } | PhoneFlow::RecipientClaimed(_))
        ) {
            return Err(HostedClientError::InvalidRequest);
        }
        self.phone = None;
        Ok(())
    }

    /// Computes the locally verified six-digit SAS. It never accepts a server-provided code.
    pub fn phone_sas(&self, status_json: String) -> Result<String, HostedClientError> {
        self.phone_context(&parse(&status_json)?)?
            .sas()
            .map_err(|_| HostedClientError::Crypto)
    }

    /// Produces the owner approval. A transfer approval contains an authenticated encrypted root;
    /// shared-secret approval deliberately contains no root material.
    pub fn approve_phone_invitation(
        &self,
        status_json: String,
        passphrase: String,
    ) -> Result<String, HostedClientError> {
        let passphrase = Zeroizing::new(passphrase);
        self.approve_phone_invitation_with_sealer(status_json, |transfer, context| {
            let owner = self
                .owner
                .as_ref()
                .ok_or(HostedClientError::InvalidRequest)?;
            let root = derive_root_key(&passphrase, &owner.profile)
                .map_err(|_| HostedClientError::Crypto)?;
            let package =
                HandoffRootPackage::new(root, owner.profile.clone(), owner.header.clone())
                    .map_err(|_| HostedClientError::Crypto)?;
            let encrypted = seal_handoff(
                transfer,
                &context.recipient_transfer_public_key,
                context,
                package,
            )
            .map_err(|_| HostedClientError::Crypto)?;
            Ok(encrypted)
        })
    }

    /// Produces a phone approval from the native client's already verified root capability.
    /// Shared-secret admission intentionally remains root-free.
    pub fn approve_phone_invitation_with_client(
        &self,
        status_json: String,
        client: &peppy_client_core::Client,
    ) -> Result<String, HostedClientError> {
        self.approve_phone_invitation_with_sealer(status_json, |transfer, context| {
            client
                .seal_phone_handoff(transfer, context)
                .map_err(|error| match error {
                    peppy_client_core::Error::KeysUnavailable => HostedClientError::KeysUnavailable,
                    peppy_client_core::Error::InvalidProfile => HostedClientError::InvalidProfile,
                    _ => HostedClientError::Crypto,
                })
        })
    }

    pub(super) fn approve_phone_invitation_with_sealer<F>(
        &self,
        status_json: String,
        seal: F,
    ) -> Result<String, HostedClientError>
    where
        F: FnOnce(
            &TransferKeypair,
            &EnrollmentContext,
        ) -> Result<EncryptedHandoff, HostedClientError>,
    {
        let status: InvitationStatus = parse(&status_json)?;
        let context = self.phone_context(&status)?;
        let PhoneFlow::OwnerInvitation {
            method, transfer, ..
        } = self
            .phone
            .as_ref()
            .ok_or(HostedClientError::InvalidRequest)?
        else {
            return Err(HostedClientError::InvalidRequest);
        };
        if status.state != EnrollmentState::Claimed {
            return Err(HostedClientError::InvalidRequest);
        }
        let transcript_hash = URL_SAFE_NO_PAD.encode(Sha256::digest(
            context
                .canonical_bytes()
                .map_err(|_| HostedClientError::Crypto)?,
        ));
        let (encrypted_key_package, transfer_nonce) = match method {
            EnrollmentMethod::SharedSecret => (None, None),
            EnrollmentMethod::Transfer => {
                let encrypted = seal(transfer, &context)?;
                (
                    Some(URL_SAFE_NO_PAD.encode(encrypted.ciphertext)),
                    Some(URL_SAFE_NO_PAD.encode(encrypted.nonce)),
                )
            }
        };
        serde_json::to_string(&ApproveInvitationRequest {
            transcript_hash,
            encrypted_key_package,
            transfer_nonce,
        })
        .map_err(|_| HostedClientError::InvalidRequest)
    }

    /// Locally opens/derives the admission root and signs both mandatory enrollment proofs.
    /// Passing no shared secret replays the exact pending request after an ambiguous transport
    /// outcome. A shared-secret caller that receives a definitive proof rejection can pass a
    /// corrected phrase to replace its pending proof; transfer confirmations always replay.
    pub fn confirm_phone_invitation(
        &mut self,
        status_json: String,
        shared_secret: Option<String>,
    ) -> Result<String, HostedClientError> {
        let status: InvitationStatus = parse(&status_json)?;
        if status.state != EnrollmentState::Approved {
            return Err(HostedClientError::InvalidRequest);
        }
        let context = self.phone_context(&status)?;
        match self.phone.as_ref() {
            Some(PhoneFlow::PendingAdmission { request, .. }) if shared_secret.is_none() => {
                return Ok(request.to_string());
            }
            Some(PhoneFlow::PendingTransferAdmission { request, .. }) => {
                return Ok(request.to_string());
            }
            Some(PhoneFlow::RecipientClaimed(_) | PhoneFlow::PendingAdmission { .. }) => {}
            _ => return Err(HostedClientError::InvalidRequest),
        }
        let Some(claim) = self.phone.as_ref().and_then(PhoneFlow::recipient_claim) else {
            return Err(HostedClientError::InvalidRequest);
        };
        let (admission_signature, root, handoff) = match claim.method {
            EnrollmentMethod::Transfer => {
                let ciphertext = status
                    .encrypted_key_package
                    .as_deref()
                    .ok_or(HostedClientError::InvalidRequest)
                    .and_then(decode_b64)?;
                let nonce = status
                    .transfer_nonce
                    .as_deref()
                    .ok_or(HostedClientError::InvalidRequest)
                    .and_then(decode_b64_24)?;
                let handoff = open_handoff(
                    &claim.transfer,
                    &claim.owner_transfer_public_key,
                    &context,
                    &EncryptedHandoff { nonce, ciphertext },
                )
                .map_err(|_| HostedClientError::Crypto)?;
                let signature = handoff
                    .sign_admission_context(&context)
                    .map_err(|_| HostedClientError::Crypto)?;
                (signature, None, Some(Box::new(handoff)))
            }
            EnrollmentMethod::SharedSecret => {
                if status.encrypted_key_package.is_some() || status.transfer_nonce.is_some() {
                    return Err(HostedClientError::InvalidRequest);
                }
                let profile = status
                    .profile
                    .ok_or(HostedClientError::InvalidRequest)
                    .and_then(profile_from_value)?;
                validate_profile_for_context(&profile, &context)?;
                let root = derive_root_key(
                    &shared_secret.ok_or(HostedClientError::InvalidRequest)?,
                    &profile,
                )
                .map_err(|_| HostedClientError::Crypto)?;
                let signature = derive_admission_keypair(&root)
                    .map_err(|_| HostedClientError::Crypto)?
                    .sign_context(&context)
                    .map_err(|_| HostedClientError::Crypto)?;
                (signature, Some(root), None)
            }
        };
        let transcript_hash = URL_SAFE_NO_PAD.encode(Sha256::digest(
            context
                .canonical_bytes()
                .map_err(|_| HostedClientError::Crypto)?,
        ));
        let admission_signature = URL_SAFE_NO_PAD.encode(admission_signature);
        let device_signature = URL_SAFE_NO_PAD.encode(
            sign_device_proof(&*self.device_secret_key()?, &context)
                .map_err(|_| HostedClientError::Crypto)?,
        );
        let mut request = ConfirmInvitationRequest {
            claim_secret: claim.claim_secret.to_string(),
            transcript_hash,
            device_signature,
            admission_signature,
        };
        let serialized = serde_json::to_string(&request);
        request.claim_secret.zeroize();
        let request = serialized.map_err(|_| HostedClientError::InvalidRequest)?;
        let flow = self.phone.take().ok_or(HostedClientError::InvalidRequest)?;
        let claim = match flow {
            PhoneFlow::RecipientClaimed(claim) | PhoneFlow::PendingAdmission { claim, .. } => claim,
            _ => return Err(HostedClientError::InvalidRequest),
        };
        self.phone = Some(match handoff {
            Some(handoff) => PhoneFlow::PendingTransferAdmission {
                claim,
                context,
                handoff,
                request: Zeroizing::new(request.clone()),
            },
            None => PhoneFlow::PendingAdmission {
                claim,
                context,
                root: root.ok_or(HostedClientError::InvalidRequest)?,
                request: Zeroizing::new(request.clone()),
            },
        });
        Ok(request)
    }

    /// Accepts the server's enrolled metadata only when it matches the signed transcript, then
    /// returns an opaque activation object for native core initialization.
    pub fn finish_phone_admission(
        &mut self,
        complete_json: String,
    ) -> Result<NativeEnrollmentIdentity, HostedClientError> {
        let complete: AdmissionComplete = parse(&complete_json)?;
        let flow = self
            .phone
            .as_ref()
            .ok_or(HostedClientError::InvalidRequest)?;
        let context = match flow {
            PhoneFlow::PendingAdmission { context, .. }
            | PhoneFlow::PendingTransferAdmission { context, .. } => context,
            _ => return Err(HostedClientError::InvalidRequest),
        };
        if complete.vault_id != context.vault_id
            || complete.device_id != context.device_id
            || complete.role != api_role(context.role)
        {
            return Err(HostedClientError::InvalidRequest);
        }
        let (profile, header) = material_profile_header(&complete.material)?;
        match flow {
            PhoneFlow::PendingAdmission { root, .. } => {
                validate_profile_for_context(&profile, context)?;
                verify_vault_check_header(root, &profile, &header)
                    .map_err(|_| HostedClientError::Crypto)?;
            }
            PhoneFlow::PendingTransferAdmission { handoff, .. } => {
                validate_verified_handoff_material(handoff, &profile, &header, context)?
            }
            _ => return Err(HostedClientError::InvalidRequest),
        }

        let flow = self.phone.take().ok_or(HostedClientError::InvalidRequest)?;
        let (context, handoff) = match flow {
            PhoneFlow::PendingAdmission { context, .. } => (context, None),
            PhoneFlow::PendingTransferAdmission {
                context, handoff, ..
            } => (context, Some(*handoff)),
            _ => return Err(HostedClientError::InvalidRequest),
        };
        Ok(self.native_identity(
            context.vault_id,
            context.device_id,
            api_role(context.role),
            profile,
            header,
            handoff.map(NativeIdentityActivation),
        ))
    }

    pub(super) fn phone_context(
        &self,
        status: &InvitationStatus,
    ) -> Result<EnrollmentContext, HostedClientError> {
        let transcript = status
            .transcript
            .as_ref()
            .ok_or(HostedClientError::InvalidRequest)?;
        transcript
            .validate_phone_fields()
            .map_err(|_| HostedClientError::InvalidRequest)?;
        if transcript.origin != self.origin {
            return Err(HostedClientError::InvalidRequest);
        }
        match self
            .phone
            .as_ref()
            .ok_or(HostedClientError::InvalidRequest)?
        {
            PhoneFlow::OwnerInvitation {
                method,
                invitation_id,
                transfer,
                invitation_secret,
            } => {
                if transcript.enrollment_id != *invitation_id
                    || transcript.owner_transfer_public_key
                        != URL_SAFE_NO_PAD.encode(transfer.public_key())
                    || status.claim.is_none()
                {
                    return Err(HostedClientError::InvalidRequest);
                }
                if status.claim.as_ref().is_some_and(|claim| {
                    claim.device.device_id != transcript.device_id
                        || claim.device.signing_public_key != transcript.signing_public_key
                        || claim.transfer_public_key != transcript.recipient_transfer_public_key
                        || claim.credential_digest != transcript.credential_digest
                }) {
                    return Err(HostedClientError::InvalidRequest);
                }
                let claim = status
                    .claim
                    .as_ref()
                    .ok_or(HostedClientError::InvalidRequest)?;
                let verified = claim_authenticator_valid(
                    invitation_secret,
                    &self.origin,
                    &transcript.nonce,
                    &transfer.public_key(),
                    claim,
                )?;
                if !verified {
                    return Err(HostedClientError::InvalidRequest);
                }
                let _ = method;
            }
            PhoneFlow::RecipientClaimed(claim)
            | PhoneFlow::PendingAdmission { claim, .. }
            | PhoneFlow::PendingTransferAdmission { claim, .. } => {
                if transcript.enrollment_id != claim.invitation_id
                    || transcript.device_id != self.device_id
                    || transcript.role != EnrollmentRole::Gateway
                    || transcript.signing_public_key
                        != URL_SAFE_NO_PAD.encode(self.signing_public_key()?)
                    || transcript.credential_digest != credential_digest(&self.credential)
                    || transcript.owner_transfer_public_key
                        != URL_SAFE_NO_PAD.encode(claim.owner_transfer_public_key)
                    || transcript.recipient_transfer_public_key
                        != URL_SAFE_NO_PAD.encode(claim.transfer.public_key())
                    || transcript.nonce != claim.invitation_digest
                {
                    return Err(HostedClientError::InvalidRequest);
                }
            }
            _ => return Err(HostedClientError::InvalidRequest),
        }
        context_from_transcript(transcript)
    }
}
